//! SFTP 虚拟根文件系统桥（架构 §1.2 fs_bridge.rs）。
//!
//! 虚拟根 `/` 下每个子目录 = 一个存储根（名称 = root label，全局唯一）。
//! 解析顺序：`/{label}/rel...` → 查 root → `PathGuard` → std::fs 同步 IO 放
//! `spawn_blocking`，读写以 64KB chunk 流式处理，不整文件缓冲。
//!
//! 错误模型：handler `Error = StatusCode`，路径越界 → PermissionDenied，
//! 不存在 → NoSuchFile，IO 失败 → Failure。

use crate::error::CoreError;
use crate::service::storage_service::StorageService;
use crate::util::conn_registry::ConnRegistry;
use crate::util::path_guard::PathGuard;
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// 读写 chunk 上限（64KB，架构 §1.2）。
const CHUNK: usize = 64 * 1024;

    /// 已打开文件句柄（服务端生成的不透明 id → 绝对路径 + 打开语义）。
    struct OpenFile {
        abs_path: PathBuf,
        readonly: bool,
        /// 以 APPEND 标志打开：write 时强制追加到文件尾（SFTPv3 append 语义）。
        append: bool,
    }

/// 已打开目录句柄（缓存条目列表 + 游标；readdir 分批回传）。
struct OpenDir {
    entries: std::vec::IntoIter<File>,
}

/// SFTP server handler（russh-sftp `server::Handler`）。
pub struct FsBridge {
    storage: Arc<StorageService>,
    conns: Arc<ConnRegistry>,
    /// ConnRegistry 登记 id（会话建立时由 session 层传入；None = 未登记）。
    conn_id: Option<u64>,
    username: String,
    /// 打开的文件句柄表。
    files: HashMap<String, OpenFile>,
    /// 打开的目录句柄表。
    dirs: HashMap<String, OpenDir>,
    /// 句柄 id 自增。
    next_handle: u64,
}

impl FsBridge {
    /// 构建桥（每 SFTP 会话一个实例）。
    pub fn new(
        storage: Arc<StorageService>,
        conns: Arc<ConnRegistry>,
        conn_id: Option<u64>,
        username: String,
    ) -> Self {
        Self {
            storage,
            conns,
            conn_id,
            username,
            files: HashMap::new(),
            dirs: HashMap::new(),
            next_handle: 1,
        }
    }

    /// 虚拟路径 → 存储根内相对路径。
    ///
    /// `/label/a/b` →（root("label"), "a/b"）；`/label` →（root, ""）；
    /// `/` →（None, ""）＝虚拟根目录本身。
    fn resolve(&self, virtual_path: &str) -> Result<(Option<crate::db::schema::StorageRoot>, String), StatusCode> {
        let trimmed = virtual_path.trim_start_matches('/');
        if trimmed.is_empty() {
            return Ok((None, String::new()));
        }
        let (label, rel) = match trimmed.split_once('/') {
            Some((l, r)) => (l, r),
            None => (trimmed, ""),
        };
        let root = self
            .storage
            .roots()
            .into_iter()
            .find(|r| r.label == label)
            .ok_or(StatusCode::NoSuchFile)?;
        // rel 必须过 PathGuard（拒绝 .. / 绝对路径 / 反斜杠）
        let rel = PathGuard::normalize(rel).map_err(|_| StatusCode::PermissionDenied)?;
        Ok((Some(root), rel))
    }

    /// 同步 IO 任务的统一封装（spawn_blocking，错误映射 StatusCode）。
    async fn blocking<T: Send + 'static>(
        f: impl FnOnce() -> Result<T, CoreError> + Send + 'static,
    ) -> Result<T, StatusCode> {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|_| StatusCode::Failure)?
            .map_err(fs_err)
    }

    fn next_handle_id(&mut self) -> String {
        let id = format!("h{}", self.next_handle);
        self.next_handle += 1;
        id
    }
}

/// CoreError → SFTP StatusCode。
fn fs_err(e: CoreError) -> StatusCode {
    match e {
        CoreError::NotFound => StatusCode::NoSuchFile,
        CoreError::Forbidden => StatusCode::PermissionDenied,
        CoreError::BadRequest(_) => StatusCode::BadMessage,
        CoreError::Conflict(_) => StatusCode::Failure,
        CoreError::Io(_)
        | CoreError::Internal(_)
        | CoreError::Unauthorized
        | CoreError::PhotoDirUnreachable(_)
        | CoreError::UnsupportedFormat(_) => StatusCode::Failure,
    }
}

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_string(),
        language_tag: "en-US".to_string(),
    }
}

/// 虚拟根（/）的固定目录属性。
fn root_dir_attrs() -> FileAttributes {
    let mut a = FileAttributes::default();
    a.set_dir(true);
    a
}

impl russh_sftp::server::Handler for FsBridge {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        tracing::info!(target: "vhnas::sftp", "SFTP 子系统握手 version={version}");
        Ok(Version::new())
    }

    /// 虚拟根路径规范化：`/x/..` 类输入已被 resolve 拒绝；`.`/`/` → `/`。
    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        // OpenSSH 客户端约定："." 与 "/" 均指虚拟根；相对路径先视作根下相对项
        let trimmed = path.trim_start_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            return Ok(Name {
                id,
                files: vec![File::dummy("/")],
            });
        }
        // label 段原样返回，rel 段过 normalize（同时剥离 `.`）
        let (label, rel) = match trimmed.split_once('/') {
            Some((l, r)) => (l, r),
            None => (trimmed, ""),
        };
        let exists = self.storage.roots().iter().any(|r| r.label == label);
        if !exists {
            return Err(StatusCode::NoSuchFile);
        }
        let rel = PathGuard::normalize(rel).map_err(|_| StatusCode::PermissionDenied)?;
        let canonical = if rel.is_empty() {
            format!("/{label}")
        } else {
            format!("/{label}/{rel}")
        };
        Ok(Name {
            id,
            files: vec![File::dummy(canonical)],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let (root, rel) = self.resolve(&path)?;
        let Some(root) = root else {
            // 虚拟根：固定目录属性
            return Ok(Attrs {
                id,
                attrs: root_dir_attrs(),
            });
        };
        let abs = PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel)
            .map_err(fs_err)?;
        let meta = Self::blocking(move || {
            std::fs::metadata(&abs).map_err(CoreError::Io)
        })
        .await?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&meta),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        // v0.1 虚拟根内不暴露符号链接语义：与 stat 一致（PathGuard 本就阻断逃逸链接）
        self.stat(id, path).await
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let entries: Vec<File> = if path == "/" {
            // 虚拟根：列出全部存储根 label（目录形态）
            self.storage
                .roots()
                .iter()
                .map(|r| File::new(r.label.clone(), root_dir_attrs()))
                .collect()
        } else {
            let (root, rel) = self.resolve(&path)?;
            let Some(root) = root else {
                return Err(StatusCode::NoSuchFile);
            };
            let abs = PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel)
                .map_err(fs_err)?;
            Self::blocking(move || {
                let rd = std::fs::read_dir(&abs).map_err(CoreError::Io)?;
                let mut files = Vec::new();
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let attrs = match entry.metadata() {
                        Ok(m) => FileAttributes::from(&m),
                        Err(_) => FileAttributes::default(),
                    };
                    files.push(File::new(name, attrs));
                }
                Ok(files)
            })
            .await?
        };
        let handle = self.next_handle_id();
        self.dirs.insert(handle.clone(), OpenDir {
            entries: entries.into_iter(),
        });
        Ok(Handle { id, handle })
    }

    /// 分批回传目录条目（单批全量 + 下次 EOF 的简化协议；
    /// OpenSSH 客户端对单次大 Name 响应兼容良好，目录规模受存储根约束）。
    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let Some(dir) = self.dirs.get_mut(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        // 每批最多 100 条（防单包过大）
        let batch: Vec<File> = dir.entries.by_ref().take(100).collect();
        if batch.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Name { id, files: batch })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let (root, rel) = self.resolve(&filename)?;
        let Some(root) = root else {
            return Err(StatusCode::PermissionDenied);
        };
        let readonly = !pflags.contains(OpenFlags::WRITE) && !pflags.contains(OpenFlags::APPEND);
        if root.readonly && !readonly {
            return Err(StatusCode::PermissionDenied);
        }
        // 建新文件（CREATE|TRUNCATE）：目标允许不存在（CREATE 语义，§6.3），
        // 但父目录必须真实存在且经词法校验不出 root（新路径 canonicalize 不了）。
        // 注意此处不能用 resolve_existing——它对不存在的目标直接 NotFound。
        let exists = rel.is_empty() || {
            let probe = PathGuard::resolve_lexical(std::path::Path::new(&root.path), &rel);
            probe.exists()
        };
        let abs = if exists {
            // 已存在目标：resolve_existing 完成符号链接逃逸校验后取 canonical 路径
            PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel).map_err(fs_err)?
        } else {
            if !pflags.contains(OpenFlags::CREATE) {
                return Err(StatusCode::NoSuchFile);
            }
            // 词法校验父目录链：每段均 Normal（normalize 已保证），父目录必须真实存在
            let parent = PathGuard::resolve_lexical(std::path::Path::new(&root.path), &rel)
                .parent()
                .ok_or(StatusCode::NoSuchFile)?
                .to_path_buf();
            if !parent.is_dir() {
                return Err(StatusCode::NoSuchFile);
            }
            PathGuard::resolve_lexical(std::path::Path::new(&root.path), &rel)
        };
        // CREATE + TRUNC 在 open 时刻生效（§6.3：pflags 在 open 处理中即时应用）。
        // 新建路径做一次 create+truncate 打开并立即关闭，保持句柄表轻量；
        // 打开失败（父目录不可写等）在此处即报错，而非推迟到首个 write。
        if pflags.contains(OpenFlags::CREATE) && !readonly {
            let open_abs = abs.clone();
            Self::blocking(move || {
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create(true);
                if pflags.contains(OpenFlags::TRUNCATE) {
                    opts.truncate(true);
                }
                if pflags.contains(OpenFlags::APPEND) {
                    opts.append(true);
                }
                opts.open(&open_abs).map_err(CoreError::Io).map(|_| ())
            })
            .await?;
        }
        let handle = self.next_handle_id();
        self.files.insert(
            handle.clone(),
            OpenFile {
                abs_path: abs,
                readonly,
                append: pflags.contains(OpenFlags::APPEND),
            },
        );
        Ok(Handle { id, handle })
    }

    /// 读文件：spawn_blocking 中 seek + read（最多 64KB），不整文件缓冲。
    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let Some(f) = self.files.get(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        if !f.readonly {
            // SFTP 语义：以 WRITE 打开的句柄也可读（OpenSSH 允许）——此处按打开标志放行
        }
        let abs = f.abs_path.clone();
        let len = (len as usize).min(CHUNK);
        let data = Self::blocking(move || {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(&abs).map_err(CoreError::Io)?;
            file.seek(SeekFrom::Start(offset)).map_err(CoreError::Io)?;
            let mut buf = vec![0u8; len];
            let mut filled = 0;
            loop {
                let n = file.read(&mut buf[filled..]).map_err(CoreError::Io)?;
                if n == 0 {
                    break;
                }
                filled += n;
                if filled == len {
                    break;
                }
            }
            buf.truncate(filled);
            Ok::<_, CoreError>(buf)
        })
        .await?;
        // 读到 EOF（offset ≥ 文件长度）：按协议返回 SSH_FX_EOF 状态。
        // draft-ietf-secsh-filexfer-02 §6.3 要求越界读返回 EOF Status；
        // 返回空 Data 会让 OpenSSH 客户端无法判定传输结束而挂起。
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }

    /// 写文件：spawn_blocking 中 seek + write（≤64KB），写后即落盘语义交给 close/fsync。
    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let Some(f) = self.files.get(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        if f.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let (abs, append) = (f.abs_path.clone(), f.append);
        Self::blocking(move || {
            use std::io::{Seek, SeekFrom, Write};
            // CREATE+TRUNC 已在 open() 侧落盘；此处 create(true) 兜底（覆盖只 open 不写标志的客户端）。
            // append(true) 与 write(true)+seek 互斥，按标志二选一。
            let mut file = if append {
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&abs)
                    .map_err(CoreError::Io)?
            } else {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    // 不设 truncate：按 offset 定位写，保留写入范围外的旧内容
                    .truncate(false)
                    .open(&abs)
                    .map_err(CoreError::Io)?;
                // 非 append：按 offset 定位（sparse 语义下中间空洞由 OS 填零）
                file.seek(SeekFrom::Start(offset)).map_err(CoreError::Io)?;
                file
            };
            file.write_all(&data).map_err(CoreError::Io)?;
            Ok::<_, CoreError>(())
        })
        .await?;
        Ok(ok_status(id))
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        // 文件/目录句柄统一关闭；文件句柄移除时顺带 fsync 一次保证落盘
        if let Some(f) = self.files.remove(&handle) {
            let abs = f.abs_path.clone();
            Self::blocking(move || {
                if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&abs) {
                    let _ = file.sync_all();
                }
                Ok::<_, CoreError>(())
            })
            .await?;
        }
        self.dirs.remove(&handle);
        Ok(ok_status(id))
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let Some(f) = self.files.get(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        let abs = f.abs_path.clone();
        let meta = Self::blocking(move || std::fs::metadata(&abs).map_err(CoreError::Io)).await?;
        Ok(Attrs {
            id,
            attrs: FileAttributes::from(&meta),
        })
    }

    async fn mkdir(&mut self, id: u32, path: String, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        let (root, rel) = self.resolve(&path)?;
        let Some(root) = root else {
            return Err(StatusCode::PermissionDenied);
        };
        if root.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let rel = rel.to_string();
        let root_path = root.path.clone();
        Self::blocking(move || {
            let rel = PathGuard::normalize(&rel)?;
            if rel.is_empty() {
                return Err(CoreError::BadRequest("根目录已存在".into()));
            }
            let abs = PathGuard::resolve_lexical(std::path::Path::new(&root_path), &rel);
            // 父目录必须存在（单级创建语义）
            let parent = abs
                .parent()
                .ok_or_else(|| CoreError::BadRequest("路径非法".into()))?;
            if !parent.is_dir() {
                return Err(CoreError::NotFound);
            }
            std::fs::create_dir(&abs).map_err(CoreError::Io)
        })
        .await?;
        Ok(ok_status(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let (root, rel) = self.resolve(&path)?;
        let Some(root) = root else {
            return Err(StatusCode::PermissionDenied);
        };
        if root.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let abs = PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel)
            .map_err(fs_err)?;
        Self::blocking(move || {
            if !abs.is_dir() {
                return Err(CoreError::BadRequest("不是目录".into()));
            }
            std::fs::remove_dir(&abs).map_err(CoreError::Io)
        })
        .await?;
        Ok(ok_status(id))
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let (root, rel) = self.resolve(&filename)?;
        let Some(root) = root else {
            return Err(StatusCode::PermissionDenied);
        };
        if root.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let abs = PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel)
            .map_err(fs_err)?;
        Self::blocking(move || {
            if abs.is_dir() {
                return Err(CoreError::BadRequest("目标是目录，请用 rmdir".into()));
            }
            std::fs::remove_file(&abs).map_err(CoreError::Io)
        })
        .await?;
        Ok(ok_status(id))
    }

    async fn rename(&mut self, id: u32, oldpath: String, newpath: String) -> Result<Status, Self::Error> {
        let (old_root, old_rel) = self.resolve(&oldpath)?;
        let (new_root, new_rel) = self.resolve(&newpath)?;
        let (Some(old_root), Some(new_root)) = (old_root, new_root) else {
            return Err(StatusCode::PermissionDenied);
        };
        if old_root.readonly || new_root.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let src = PathGuard::resolve_existing(std::path::Path::new(&old_root.path), &old_rel)
            .map_err(fs_err)?;
        let dst = PathGuard::resolve_existing(std::path::Path::new(&new_root.path), &new_rel)
            .map_err(fs_err)?;
        Self::blocking(move || std::fs::rename(&src, &dst).map_err(CoreError::Io)).await?;
        Ok(ok_status(id))
    }

    async fn setstat(&mut self, id: u32, path: String, attrs: FileAttributes) -> Result<Status, Self::Error> {
        let (root, rel) = self.resolve(&path)?;
        let Some(root) = root else {
            return Err(StatusCode::PermissionDenied);
        };
        if root.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let abs = PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel)
            .map_err(fs_err)?;
        Self::blocking(move || {
            let meta = std::fs::metadata(&abs).map_err(CoreError::Io)?;
            // mtime 更新（rsync -t 时间戳同步会用到）；permissions 忽略（NAS 最小面）
            if let Some(mtime) = attrs.mtime {
                let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(mtime));
                set_mtime(&meta, &abs, t)?;
            }
            Ok::<_, CoreError>(())
        })
        .await?;
        Ok(ok_status(id))
    }

    async fn fsetstat(&mut self, id: u32, handle: String, attrs: FileAttributes) -> Result<Status, Self::Error> {
        let Some(f) = self.files.get(&handle) else {
            return Err(StatusCode::NoSuchFile);
        };
        if f.readonly {
            return Err(StatusCode::PermissionDenied);
        }
        let abs = f.abs_path.clone();
        Self::blocking(move || {
            let meta = std::fs::metadata(&abs).map_err(CoreError::Io)?;
            if let Some(mtime) = attrs.mtime {
                let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(mtime));
                set_mtime(&meta, &abs, t)?;
            }
            Ok::<_, CoreError>(())
        })
        .await?;
        Ok(ok_status(id))
    }

    async fn readlink(&mut self, _id: u32, _path: String) -> Result<Name, Self::Error> {
        // 虚拟根内不暴露符号链接
        Err(StatusCode::OpUnsupported)
    }

    async fn symlink(&mut self, _id: u32, _linkpath: String, _targetpath: String) -> Result<Status, Self::Error> {
        Err(StatusCode::OpUnsupported)
    }

    async fn extended(
        &mut self,
        _id: u32,
        request: String,
        _data: Vec<u8>,
    ) -> Result<russh_sftp::protocol::Packet, Self::Error> {
        // limits@openssh.com / fsync@openssh.com 等：v0.1 一律 OpUnsupported
        tracing::debug!(target: "vhnas::sftp", "SFTP extended 请求不支持：{request}");
        Err(StatusCode::OpUnsupported)
    }
}

/// 设置 mtime（unix: utimensat 风格；macOS filetime 不可用则退 set_modified）。
fn set_mtime(meta: &std::fs::Metadata, path: &std::path::Path, t: std::time::SystemTime) -> Result<(), CoreError> {
    // std 的 set_modified 在 Rust 1.75+ 稳定（macOS 落 utimensat）
    let file = if meta.is_dir() {
        std::fs::File::open(path)
    } else {
        std::fs::OpenOptions::new().write(true).open(path)
    }
    .map_err(CoreError::Io)?;
    file.set_modified(t).map_err(CoreError::Io)
}

impl Drop for FsBridge {
    fn drop(&mut self) {
        // 会话结束：清理 ConnRegistry（若 session 层未先行注销）
        if let Some(id) = self.conn_id {
            self.conns.unregister(id);
        }
        tracing::info!(target: "vhnas::sftp", "SFTP 子系统会话结束 user={}", self.username);
    }
}
