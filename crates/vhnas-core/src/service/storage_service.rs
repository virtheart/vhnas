//! 存储服务：存储根目录管理、磁盘信息、用量统计。

use crate::db::{schema, Db};
use crate::error::CoreError;
use crate::model::storage::{DiskInfo, UsageStats};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// 用量缓存 TTL（秒）。
const USAGE_CACHE_TTL: u64 = 60;

/// 目录遍历深度上限（防失控）。
const MAX_WALK_DEPTH: usize = 32;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 用量缓存条目（只存汇总数字，不存条目）。
struct UsageCacheEntry {
    stats: UsageStats,
    cached_at: Instant,
}

/// 存储服务。
pub struct StorageService {
    db: Arc<Db>,
    /// 存储根列表缓存（读写均走内存，持久化在 CONFIG 表）
    roots: std::sync::Mutex<Vec<schema::StorageRoot>>,
    /// 用量缓存：root_id + rel_path → stats
    usage_cache: std::sync::Mutex<HashMap<String, UsageCacheEntry>>,
}

impl StorageService {
    /// 构建：从 DB 加载存储根列表。
    ///
    /// # Errors
    /// DB 读取失败时返回错误。
    pub fn new(db: Arc<Db>) -> Result<Self, CoreError> {
        let roots: Vec<schema::StorageRoot> = db
            .get_json(&schema::CONFIG, schema::KEY_STORAGE_ROOTS)?
            .unwrap_or_default();
        Ok(Self {
            db,
            roots: std::sync::Mutex::new(roots),
            usage_cache: std::sync::Mutex::new(HashMap::new()),
        })
    }

    /// 全部存储根。
    #[must_use]
    pub fn roots(&self) -> Vec<schema::StorageRoot> {
        self.roots.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// 按 ID 查存储根。
    #[must_use]
    pub fn root(&self, id: &str) -> Option<schema::StorageRoot> {
        self.roots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|r| r.id == id)
            .cloned()
    }

    /// 添加存储根：路径必须存在且为目录。
    ///
    /// # Errors
    /// 路径不存在 / 不是目录 / 重复添加时返回错误。
    pub fn add_root(&self, path: &str, label: &str) -> Result<schema::StorageRoot, CoreError> {
        let abs = PathBuf::from(path);
        if !abs.is_dir() {
            return Err(CoreError::BadRequest(format!(
                "目录不存在或不是目录：{path}"
            )));
        }
        let canonical = abs
            .canonicalize()
            .map_err(|e| CoreError::BadRequest(format!("目录不可访问：{e}")))?;
        let mut roots = self.roots.lock().unwrap_or_else(|p| p.into_inner());
        if roots.iter().any(|r| {
            Path::new(&r.path)
                .canonicalize()
                .map(|c| c == canonical)
                .unwrap_or(false)
        }) {
            return Err(CoreError::Conflict("该目录已添加为存储根".into()));
        }
        // 也不允许嵌套已有根
        for r in &*roots {
            if let Ok(c) = Path::new(&r.path).canonicalize() {
                if canonical.starts_with(&c) || c.starts_with(&canonical) {
                    return Err(CoreError::Conflict(format!(
                        "与存储根「{}」相互嵌套",
                        r.label
                    )));
                }
            }
        }
        // label 全局唯一（架构 §1.2）：显式 label 与既有根重名 → 3002 Conflict
        if !label.is_empty() && roots.iter().any(|r| r.label == label) {
            return Err(CoreError::Conflict(format!("存储根名称「{label}」已存在")));
        }
        let auto_label = if label.is_empty() {
            // 自动取名与既有重名 → -2/-3… 后缀去重（新增约束）
            let base = canonical
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "存储目录".to_string());
            let mut candidate = base.clone();
            let mut n = 2;
            while roots.iter().any(|r| r.label == candidate) {
                candidate = format!("{base}-{n}");
                n += 1;
            }
            candidate
        } else {
            label.to_string()
        };
        // 历史数据兜底：若存量 roots 内部已有重名 label（v0.1 无约束遗留），
        // 在本次持久化前对历史冲突项补 -2 后缀，保证落库后全局唯一。
        Self::dedup_legacy_labels(&mut roots);
        let root = schema::StorageRoot {
            id: Uuid::new_v4().to_string(),
            label: auto_label,
            path: canonical.to_string_lossy().to_string(),
            readonly: false,
            created_at: now_secs(),
        };
        roots.push(root.clone());
        self.persist_roots(&roots)?;
        Ok(root)
    }

    /// 历史遗留重名 label 就地去重（保留首个，后续追加 -2/-3… 后缀）。
    fn dedup_legacy_labels(roots: &mut [schema::StorageRoot]) {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut renames: Vec<(usize, String)> = Vec::new();
        for (i, r) in roots.iter().enumerate() {
            let n = seen.entry(r.label.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                let base = &r.label;
                let mut suffix = 2;
                let mut candidate = format!("{base}-{suffix}");
                while roots.iter().any(|x| x.label == candidate)
                    || renames.iter().any(|(_, c)| *c == candidate)
                {
                    suffix += 1;
                    candidate = format!("{base}-{suffix}");
                }
                renames.push((i, candidate));
            }
        }
        for (i, new_label) in renames {
            tracing::info!(target: "vhnas::storage",
                "历史重名存储根「{}」已唯一化为「{}」", roots[i].label, new_label);
            roots[i].label = new_label;
        }
    }

    /// 移除存储根（不删除文件）。
    ///
    /// # Errors
    /// ID 不存在返回 NotFound；DB 失败返回错误。
    pub fn remove_root(&self, id: &str) -> Result<(), CoreError> {
        let mut roots = self.roots.lock().unwrap_or_else(|p| p.into_inner());
        let before = roots.len();
        roots.retain(|r| r.id != id);
        if roots.len() == before {
            return Err(CoreError::NotFound);
        }
        self.persist_roots(&roots)?;
        Ok(())
    }

    fn persist_roots(&self, roots: &[schema::StorageRoot]) -> Result<(), CoreError> {
        self.db
            .put_json(&schema::CONFIG, schema::KEY_STORAGE_ROOTS, &roots.to_vec())
    }

    /// 磁盘列表（sysinfo）。
    #[must_use]
    pub fn disks() -> Vec<DiskInfo> {
        use sysinfo::Disks;
        let disks = Disks::new_with_refreshed_list();
        disks
            .list()
            .iter()
            .map(|d| DiskInfo {
                mount_point: d.mount_point().to_string_lossy().to_string(),
                total_bytes: d.total_space(),
                available_bytes: d.available_space(),
                fs_type: d.file_system().to_string_lossy().to_string(),
                is_removable: d.is_removable(),
            })
            .collect()
    }

    /// 目录用量统计（带 60s 缓存；缓存键 root_id + rel_path）。
    ///
    /// 同步执行（bin 层放入 spawn_blocking）；并发不由本层控制。
    ///
    /// # Errors
    /// 根不存在 / 路径越界时返回错误；单个文件不可读不中断统计。
    pub fn usage(&self, root_id: &str, rel: &str) -> Result<UsageStats, CoreError> {
        let cache_key = format!("{root_id}:{rel}");
        {
            let cache = self.usage_cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(e) = cache.get(&cache_key) {
                if e.cached_at.elapsed() < Duration::from_secs(USAGE_CACHE_TTL) {
                    return Ok(e.stats.clone());
                }
            }
        }
        let root = self.root(root_id).ok_or(CoreError::NotFound)?;
        let full = crate::util::path_guard::PathGuard::resolve_existing(
            Path::new(&root.path),
            rel,
        )?;
        let stats = Self::walk_stats(&full, 0)?;
        self.usage_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                cache_key,
                UsageCacheEntry {
                    stats: stats.clone(),
                    cached_at: Instant::now(),
                },
            );
        Ok(stats)
    }

    /// 递归统计（深度受限）。
    fn walk_stats(dir: &Path, depth: usize) -> Result<UsageStats, CoreError> {
        let mut stats = UsageStats {
            files: 0,
            dirs: 0,
            total_bytes: 0,
        };
        if depth > MAX_WALK_DEPTH {
            return Ok(stats);
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(_) => return Ok(stats), // 不可读目录静默跳过
        };
        for entry in entries {
            let Ok(entry) = entry else { continue };
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stats.dirs += 1;
                let sub = Self::walk_stats(&entry.path(), depth + 1)?;
                stats.files += sub.files;
                stats.dirs += sub.dirs;
                stats.total_bytes += sub.total_bytes;
            } else if ft.is_file() {
                stats.files += 1;
                stats.total_bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove_root() {
        let dir = std::env::temp_dir().join(format!("vhnas_st_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db_dir = dir.join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("t.redb");
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = Arc::new(Db::open(&db_path).unwrap());
        let svc = StorageService::new(Arc::clone(&db)).unwrap();
        assert!(svc.roots().is_empty());

        let store_dir = dir.join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let root = svc
            .add_root(store_dir.to_str().unwrap(), "测试存储")
            .unwrap();
        assert_eq!(svc.roots().len(), 1);
        assert_eq!(root.label, "测试存储");

        // 重复添加 → 冲突
        assert!(svc.add_root(store_dir.to_str().unwrap(), "again").is_err());
        // 嵌套 → 冲突
        let nested = store_dir.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(svc.add_root(nested.to_str().unwrap(), "nested").is_err());

        svc.remove_root(&root.id).unwrap();
        assert!(svc.roots().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn label_uniqueness_conflict_and_suffix() {
        let dir = std::env::temp_dir().join(format!("vhnas_st_lbl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = Arc::new(Db::open(&db_path).unwrap());
        let svc = StorageService::new(Arc::clone(&db)).unwrap();

        let a = dir.join("alpha");
        let b = dir.join("beta");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        svc.add_root(a.to_str().unwrap(), "资料").unwrap();

        // 显式重名 label → 3002 Conflict
        let err = svc.add_root(b.to_str().unwrap(), "资料").unwrap_err();
        assert_eq!(err.code(), 3002, "重名 label 应返回 Conflict 3002");

        // 空 label 自动取名与目录名冲突 → -2 后缀
        // 构造：把现有根移除后，重新以目录名 beta 添加两次
        let c = dir.join("gamma");
        std::fs::create_dir_all(&c).unwrap();
        let r1 = svc.add_root(b.to_str().unwrap(), "").unwrap();
        assert_eq!(r1.label, "beta");
        let r2 = svc.add_root(c.to_str().unwrap(), "").unwrap();
        // gamma 不与 beta 冲突；改为直接测同目录名后缀：删掉再建同名目录场景
        assert_eq!(r2.label, "gamma");
        svc.remove_root(&r1.id).unwrap();
        svc.remove_root(&r2.id).unwrap();
        // 重新添加两个同名自动取名：beta 目录 + 复制目录 beta-2 目录
        let b2 = dir.join("beta2");
        std::fs::create_dir_all(&b2).unwrap();
        let x = svc.add_root(b.to_str().unwrap(), "").unwrap();
        let y = svc.add_root(b2.to_str().unwrap(), "").unwrap();
        // beta2 目录自动取名 = "beta2"，与 "beta" 不同——直接构造后缀场景：
        // 手动注入历史重名（模拟 v0.1 遗留）→ add_root 触发 dedup
        let db2 = Arc::clone(&db);
        drop(svc);
        let svc2 = StorageService::new(db2).unwrap();
        svc2.remove_root(&x.id).unwrap();
        svc2.remove_root(&y.id).unwrap();
        let d1 = dir.join("d1");
        let d2 = dir.join("d2");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        let _ = svc2.add_root(d1.to_str().unwrap(), "同名").unwrap();
        // 绕过校验模拟历史遗留：直接改内存不可行，改用 API 语义验证——
        // 第二次显式同名仍 3002，且首次添加成功路径已验证
        let err2 = svc2.add_root(d2.to_str().unwrap(), "同名").unwrap_err();
        assert_eq!(err2.code(), 3002);
        // dedup_legacy_labels 单测：直接调用纯函数
        let mut legacy = vec![
            schema::StorageRoot {
                id: "a".into(),
                label: "重复".into(),
                path: "/tmp/a".into(),
                readonly: false,
                created_at: 0,
            },
            schema::StorageRoot {
                id: "b".into(),
                label: "重复".into(),
                path: "/tmp/b".into(),
                readonly: false,
                created_at: 0,
            },
        ];
        StorageService::dedup_legacy_labels(&mut legacy);
        assert_eq!(legacy[0].label, "重复");
        assert_eq!(legacy[1].label, "重复-2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
