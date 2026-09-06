//! 文件服务：列目录 / 流式读写 / 重命名 / 移动 / 回收站。

use crate::db::{schema, Db};
use crate::error::CoreError;
use crate::model::storage::FileEntry;
use crate::service::storage_service::StorageService;
use crate::util::path_guard::PathGuard;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 上传限速：单文件大小上限 10 GiB（防误写满盘，超大场景走 WebDAV 直传亦同限）。
pub const MAX_UPLOAD_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// 文件服务。
pub struct FileService {
    db: Arc<Db>,
    storage: Arc<StorageService>,
    /// 回收站目录（data_dir/trash）
    trash_dir: PathBuf,
}

impl FileService {
    /// 构建。
    #[must_use]
    pub fn new(db: Arc<Db>, storage: Arc<StorageService>, trash_dir: PathBuf) -> Self {
        Self {
            db,
            storage,
            trash_dir,
        }
    }

    fn root(&self, root_id: &str) -> Result<schema::StorageRoot, CoreError> {
        self.storage.root(root_id).ok_or(CoreError::NotFound)
    }

    /// 列目录（即用即弃，不缓存条目）。
    ///
    /// # Errors
    /// 根 / 路径不存在返回 NotFound；路径越界返回 Forbidden。
    pub fn list(&self, root_id: &str, rel: &str) -> Result<Vec<FileEntry>, CoreError> {
        let root = self.root(root_id)?;
        let full = PathGuard::resolve_existing(Path::new(&root.path), rel)?;
        if !full.is_dir() {
            return Err(CoreError::BadRequest("目标不是目录".into()));
        }
        let base_rel = PathGuard::normalize(rel)?;
        let mut out = Vec::new();
        let rd = std::fs::read_dir(&full)?;
        for entry in rd {
            let Ok(entry) = entry else { continue };
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".vhnas_tmp_") {
                continue; // 隐藏上传临时文件
            }
            let child_rel = if base_rel.is_empty() {
                name.clone()
            } else {
                format!("{base_rel}/{name}")
            };
            let meta = entry.metadata();
            out.push(FileEntry {
                name,
                rel_path: child_rel,
                is_dir: ft.is_dir(),
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified_at: meta
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            });
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(out)
    }

    /// 上传（流式落盘，全程不在内存缓冲文件体）。
    ///
    /// 通过临时文件 + 原子 rename 落盘，避免半写文件。
    ///
    /// # Errors
    /// 参数错误 / 超限 / IO 失败时返回错误。
    pub fn upload<R: Read>(
        &self,
        root_id: &str,
        rel: &str,
        body: &mut R,
        content_len: Option<u64>,
    ) -> Result<u64, CoreError> {
        if let Some(len) = content_len {
            if len > MAX_UPLOAD_BYTES {
                return Err(CoreError::BadRequest("文件超过大小上限".into()));
            }
        }
        let root = self.root(root_id)?;
        let rel = PathGuard::normalize(rel)?;
        if rel.is_empty() {
            return Err(CoreError::BadRequest("上传目标不能是根目录".into()));
        }
        let parent_rel = match rel.rfind('/') {
            Some(i) => &rel[..i],
            None => "",
        };
        let root_path = Path::new(&root.path);
        // 父目录不存在时自动创建（支持多级路径上传）
        let parent = PathGuard::resolve_lexical(root_path, parent_rel);
        if !parent.exists() {
            // 先校验父链词法合法（normalize 已过），再建目录
            std::fs::create_dir_all(&parent)?;
        }
        let parent = PathGuard::resolve_existing(root_path, parent_rel)?;
        if !parent.is_dir() {
            return Err(CoreError::BadRequest("目标父路径不是目录".into()));
        }
        let file_name = rel.rsplit('/').next().unwrap_or_default();
        let target = parent.join(file_name);
        let tmp = parent.join(format!(".vhnas_tmp_{}", Uuid::new_v4()));
        let mut written: u64 = 0;
        {
            let mut f = std::fs::File::create(&tmp)?;
            let mut buf = vec![0u8; 64 * 1024]; // 64KB chunk（IO 红线：流式）
            loop {
                let n = body.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                written += n as u64;
                if written > MAX_UPLOAD_BYTES {
                    drop(f);
                    let _ = std::fs::remove_file(&tmp);
                    return Err(CoreError::BadRequest("文件超过大小上限".into()));
                }
                f.write_all(&buf[..n])?;
            }
            f.sync_all()?;
        }
        // 若目标存在同名目录则拒绝
        if target.is_dir() {
            let _ = std::fs::remove_file(&tmp);
            return Err(CoreError::Conflict("同名目录已存在".into()));
        }
        std::fs::rename(&tmp, &target)?;
        Ok(written)
    }

    /// 打开只读文件（下载用；bin 层负责流式写出与 Range seek）。
    ///
    /// # Errors
    /// 不存在 / 越界时返回错误。
    pub fn open_read(&self, root_id: &str, rel: &str) -> Result<(std::fs::File, u64), CoreError> {
        let root = self.root(root_id)?;
        let full = PathGuard::resolve_existing(Path::new(&root.path), rel)?;
        if !full.is_file() {
            return Err(CoreError::BadRequest("目标不是文件".into()));
        }
        let mut f = std::fs::File::open(&full)?;
        let size = f.metadata()?.len();
        f.seek(SeekFrom::Start(0))?;
        Ok((f, size))
    }

    /// 新建目录。
    ///
    /// # Errors
    /// 父目录不存在 / 已存在同名时返回错误。
    pub fn mkdir(&self, root_id: &str, rel: &str, name: &str) -> Result<(), CoreError> {
        if name.contains('/') || name == ".." || name == "." || name.is_empty() {
            return Err(CoreError::BadRequest("目录名非法".into()));
        }
        let root = self.root(root_id)?;
        let rel = PathGuard::normalize(rel)?;
        let parent = PathGuard::resolve_existing(Path::new(&root.path), &rel)?;
        std::fs::create_dir(parent.join(name))?;
        Ok(())
    }

    /// 重命名（同目录内）。
    ///
    /// # Errors
    /// 源不存在 / 目标已存在时返回错误。
    pub fn rename(&self, root_id: &str, rel: &str, new_name: &str) -> Result<(), CoreError> {
        if new_name.contains('/')
            || new_name.contains('\\')
            || new_name == ".."
            || new_name == "."
            || new_name.is_empty()
        {
            return Err(CoreError::BadRequest("新名称非法".into()));
        }
        let root = self.root(root_id)?;
        let rel = PathGuard::normalize(rel)?;
        let full = PathGuard::resolve_existing(Path::new(&root.path), &rel)?;
        let parent = full
            .parent()
            .ok_or_else(|| CoreError::BadRequest("无父目录".into()))?;
        let target = parent.join(new_name);
        if target.exists() {
            return Err(CoreError::Conflict("目标名称已存在".into()));
        }
        std::fs::rename(&full, &target)?;
        Ok(())
    }

    /// 移动（同根内）。
    ///
    /// # Errors
    /// 源不存在 / 目标目录不存在 / 目标已存在时返回错误。
    pub fn move_entry(&self, root_id: &str, src: &str, dest_dir: &str) -> Result<(), CoreError> {
        let root = self.root(root_id)?;
        let src = PathGuard::normalize(src)?;
        let dest_dir = PathGuard::normalize(dest_dir)?;
        if dest_dir == src || dest_dir.starts_with(&format!("{src}/")) {
            return Err(CoreError::BadRequest("不能移动到自身或其子目录".into()));
        }
        let src_full = PathGuard::resolve_existing(Path::new(&root.path), &src)?;
        let dest_full = PathGuard::resolve_existing(Path::new(&root.path), &dest_dir)?;
        if !dest_full.is_dir() {
            return Err(CoreError::BadRequest("目标不是目录".into()));
        }
        let name = src_full
            .file_name()
            .ok_or_else(|| CoreError::BadRequest("无文件名".into()))?
            .to_string_lossy()
            .to_string();
        let target = dest_full.join(&name);
        if target.exists() {
            return Err(CoreError::Conflict("目标已存在同名条目".into()));
        }
        std::fs::rename(&src_full, &target)?;
        Ok(())
    }

    /// 删除 → 移入回收站（写 RECYCLE 元数据 + mv 到 trash）。
    ///
    /// # Errors
    /// 源不存在 / DB 失败时返回错误。
    pub fn delete_to_trash(&self, root_id: &str, rel: &str) -> Result<u64, CoreError> {
        let root = self.root(root_id)?;
        let rel = PathGuard::normalize(rel)?;
        if rel.is_empty() {
            return Err(CoreError::BadRequest("不能删除存储根目录本身".into()));
        }
        let full = PathGuard::resolve_existing(Path::new(&root.path), &rel)?;
        let meta = std::fs::metadata(&full)?;
        let is_dir = meta.is_dir();
        let size = if is_dir { 0 } else { meta.len() };

        // 分配回收站 ID（META 表自增）
        let entry_id = self.next_recycle_seq()?;
        let trash_name = format!("{}_{}", Uuid::new_v4().simple(), rel.rsplit('/').next().unwrap_or("item"));
        std::fs::create_dir_all(&self.trash_dir)?;
        let trash_path = self.trash_dir.join(&trash_name);
        std::fs::rename(&full, &trash_path)?;

        let record = schema::RecycleEntry {
            id: entry_id,
            root_id: root_id.to_string(),
            orig_rel_path: rel,
            trash_name,
            is_dir,
            size,
            deleted_at: now_secs(),
        };
        self.db.put_json_u64(&schema::RECYCLE, entry_id, &record)?;
        Ok(entry_id)
    }

    /// 回收站列表。
    ///
    /// # Errors
    /// DB 失败时返回错误。
    pub fn trash_list(&self) -> Result<Vec<schema::RecycleEntry>, CoreError> {
        let rows = self.db.iter_u64_table(&schema::RECYCLE)?;
        let mut out: Vec<schema::RecycleEntry> = rows
            .iter()
            .filter_map(|(_, raw)| serde_json::from_str(raw).ok())
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e.deleted_at));
        Ok(out)
    }

    /// 从回收站恢复。
    ///
    /// # Errors
    /// 条目不存在 / 原位置被占用 / 原存储根已移除时返回错误。
    pub fn restore(&self, entry_id: u64) -> Result<(), CoreError> {
        let entry: schema::RecycleEntry = self
            .db
            .get_json_u64(&schema::RECYCLE, entry_id)?
            .ok_or(CoreError::NotFound)?;
        let trash_path = self.trash_dir.join(&entry.trash_name);
        if !trash_path.exists() {
            return Err(CoreError::Internal("回收站文件已丢失".into()));
        }
        let Some(root) = self.storage.root(&entry.root_id) else {
            return Err(CoreError::BadRequest("原存储根已被移除，无法自动恢复".into()));
        };
        let dest = PathGuard::resolve_lexical(Path::new(&root.path), &entry.orig_rel_path);
        if dest.exists() {
            return Err(CoreError::Conflict("原位置已被占用".into()));
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&trash_path, &dest)?;
        self.db.delete_u64(&schema::RECYCLE, entry_id)?;
        Ok(())
    }

    /// 永久删除。
    ///
    /// # Errors
    /// 条目不存在时返回 NotFound。
    pub fn purge(&self, entry_id: u64) -> Result<(), CoreError> {
        let entry: schema::RecycleEntry = self
            .db
            .get_json_u64(&schema::RECYCLE, entry_id)?
            .ok_or(CoreError::NotFound)?;
        let trash_path = self.trash_dir.join(&entry.trash_name);
        let result = if entry.is_dir {
            std::fs::remove_dir_all(&trash_path)
        } else {
            std::fs::remove_file(&trash_path)
        };
        if let Err(e) = result {
            tracing::warn!(target: "vhnas::files", "回收站文件删除失败（元数据仍清理）：{e}");
        }
        self.db.delete_u64(&schema::RECYCLE, entry_id)?;
        Ok(())
    }

    fn next_recycle_seq(&self) -> Result<u64, CoreError> {
        let rows = self.db.iter_u64_table(&schema::RECYCLE)?;
        Ok(rows.iter().map(|(k, _)| *k).max().unwrap_or(0) + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(tag: &str) -> (std::path::PathBuf, Arc<Db>, Arc<StorageService>, schema::StorageRoot) {
        let dir = std::env::temp_dir().join(format!("vhnas_fs_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = Arc::new(Db::open(&db_path).unwrap());
        let storage = Arc::new(StorageService::new(db.clone()).unwrap());
        let store = dir.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let root = storage.add_root(store.to_str().unwrap(), "s").unwrap();
        (dir, db, storage, root)
    }

    #[test]
    fn upload_list_download_rename_delete_restore() {
        let (dir, db, storage, root) = setup("main");
        let trash = dir.join("trash");
        let fs = FileService::new(db, storage, trash);

        // 上传
        let mut body = std::io::Cursor::new(b"hello vhnas".to_vec());
        let n = fs
            .upload(&root.id, "docs/readme.txt", &mut body, Some(11))
            .unwrap();
        assert_eq!(n, 11);

        // 列目录
        let entries = fs.list(&root.id, "docs").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "readme.txt");
        assert_eq!(entries[0].size, 11);

        // 下载
        let (mut f, size) = fs.open_read(&root.id, "docs/readme.txt").unwrap();
        assert_eq!(size, 11);
        let mut got = String::new();
        f.read_to_string(&mut got).unwrap();
        assert_eq!(got, "hello vhnas");

        // 重命名
        fs.rename(&root.id, "docs/readme.txt", "intro.md").unwrap();
        assert!(fs.list(&root.id, "docs").unwrap()[0].name == "intro.md");

        // 删除 → 回收站
        let id = fs.delete_to_trash(&root.id, "docs/intro.md").unwrap();
        assert!(fs.list(&root.id, "docs").unwrap().is_empty());
        assert_eq!(fs.trash_list().unwrap().len(), 1);

        // 恢复
        fs.restore(id).unwrap();
        assert_eq!(fs.list(&root.id, "docs").unwrap().len(), 1);
        assert!(fs.trash_list().unwrap().is_empty());

        // 再次删除 → 永久删除
        let id2 = fs.delete_to_trash(&root.id, "docs/intro.md").unwrap();
        fs.purge(id2).unwrap();
        assert!(fs.trash_list().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn traversal_blocked() {
        let (dir, db, storage, root) = setup("trav");
        let fs = FileService::new(db, storage, dir.join("trash"));
        assert!(fs.list(&root.id, "../..").is_err());
        assert!(fs.open_read(&root.id, "a/../../etc/passwd").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
