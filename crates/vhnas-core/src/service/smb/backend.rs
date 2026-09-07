//! SMB 存储后端（架构 §1.1 backend.rs）。
//!
//! `VhNasFsBackend` 实现 smb-server 的 `ShareBackend` trait：
//! - 一个后端实例 = 一个存储根（share name = root label，全局唯一）；
//! - 所有路径操作过 `PathGuard`（SmbPath 已拒绝 `..`/禁用字符，此处再做
//!   根内 containment + symlink 逃逸校验，双层防线）；
//! - 句柄在 open 时一次性持有 `Arc<std::fs::File>`（消除每请求 open 的
//!   TOCTOU 窗口，路径改名后句柄仍指向同一 inode），读写 64KB chunk
//!   `spawn_blocking` + `read_at`/`write_all_at`，**禁止整文件缓冲**；
//! - READ 协议约定：空读返回 `Bytes::new()`，dispatcher 转
//!   `STATUS_END_OF_FILE`（已核对 vendored handlers/read.rs；SFTP 式
//!   EOF 状态包挂起问题在本协议层由 dispatcher 兜底，不存在同源风险）。
//!
//! `list_dir` 的 DOS glob（`?`/`*`，ASCII 大小写不敏感）：dispatcher 不做
//! pattern 后过滤（已核对 vendored handlers/query_directory.rs），匹配必须
//! 在 backend 完成；`*.*` 按 DOS 惯例视为匹配全部。
//!
//! ConnRegistry：smb-server 0.4 无连接级钩子，采用句柄级登记——`open()`
//! 成功即登记一条 SMB 连接，句柄 close/drop 时注销（unregister 对不存在
//! id 幂等，双路径安全；粒度粗于协议连接，满足服务面板活跃度展示语义，
//! 精确连接表留 V09）。

use crate::error::CoreError;
use crate::util::conn_registry::{now_secs, ConnEntry, ConnRegistry, Protocol};
use crate::util::path_guard::PathGuard;
use async_trait::async_trait;
use bytes::Bytes;
use smb_server::{
    BackendCapabilities, DirEntry, FileInfo, FileTimes, Handle, OpenIntent, OpenOptions,
    ShareBackend, SmbError, SmbPath, SmbResult,
};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::task::spawn_blocking;

/// 读写 chunk 上限（64KB，架构 §6 IO 红线；协议层 max_read/write_size
/// 已约束单请求 ≤1MiB，此处再钳一次保证不整文件缓冲）。
const CHUNK: usize = 64 * 1024;

/// FILETIME 纪元偏移：1601-01-01 → 1970-01-01 的 100ns tick 数。
const FILETIME_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
/// FILETIME 每秒 tick 数。
const FILETIME_TICKS_PER_SEC: u64 = 10_000_000;

/// Unix 秒 → FILETIME（100ns ticks since 1601）。
#[must_use]
pub fn unix_secs_to_filetime(secs: u64) -> u64 {
    secs.saturating_mul(FILETIME_TICKS_PER_SEC)
        .saturating_add(FILETIME_EPOCH_TICKS)
}

/// FILETIME → Unix 秒（下取整；溢出回落 0）。
#[must_use]
pub fn filetime_to_unix_secs(ft: u64) -> u64 {
    ft.checked_sub(FILETIME_EPOCH_TICKS)
        .map(|t| t / FILETIME_TICKS_PER_SEC)
        .unwrap_or(0)
}

/// filetime → SystemTime（set_times 用；超出可表示范围返回 None 并跳过）。
fn filetime_to_system_time(ft: u64) -> Option<std::time::SystemTime> {
    let unix_secs = filetime_to_unix_secs(ft);
    std::time::SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(unix_secs))
}

/// SystemTime → Unix 秒（早于纪元回落 0）。
fn time_to_secs(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// CoreError → SmbError 映射（PathGuard 校验失败走此路径）。
fn to_smb_err(e: CoreError) -> SmbError {
    match e {
        CoreError::NotFound => SmbError::NotFound,
        CoreError::Forbidden => SmbError::AccessDenied,
        CoreError::BadRequest(_) => SmbError::NameInvalid,
        CoreError::Conflict(_) => SmbError::Exists,
        CoreError::Io(io) => SmbError::Io(io),
        CoreError::Internal(_)
        | CoreError::Unauthorized
        | CoreError::PhotoDirUnreachable(_)
        | CoreError::UnsupportedFormat(_) => {
            SmbError::Io(std::io::Error::other("internal error"))
        }
    }
}

/// IO 错误 → SmbError（完整 kind 映射，与 vendored LocalFsBackend 同口径）。
fn io_to_smb(e: std::io::Error) -> SmbError {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => SmbError::NotFound,
        PermissionDenied => SmbError::AccessDenied,
        AlreadyExists => SmbError::Exists,
        DirectoryNotEmpty => SmbError::NotEmpty,
        IsADirectory => SmbError::IsDirectory,
        NotADirectory => SmbError::NotADirectory,
        InvalidInput | InvalidFilename => SmbError::NameInvalid,
        _ => SmbError::Io(e),
    }
}

/// spawn_blocking JoinError → SmbError（backend panic 视为 IO 错误）。
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, std::io::Error> + Send + 'static,
) -> SmbResult<T> {
    spawn_blocking(f)
        .await
        .map_err(|e| io_to_smb(std::io::Error::other(e)))?
        .map_err(io_to_smb)
}

/// 从路径收集 FileInfo（spawn_blocking 内调用；symlink_metadata 不跟随
/// 末级符号链接，与 SMB 语义一致）。
fn file_info(abs: &std::path::Path, name: String) -> std::io::Result<FileInfo> {
    let meta = std::fs::symlink_metadata(abs)?;
    let size = if meta.is_dir() { 0 } else { meta.len() };
    let created = meta.created().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let accessed = meta.accessed().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    Ok(FileInfo {
        name,
        end_of_file: size,
        allocation_size: size,
        creation_time: unix_secs_to_filetime(time_to_secs(created)),
        last_access_time: unix_secs_to_filetime(time_to_secs(accessed)),
        last_write_time: unix_secs_to_filetime(time_to_secs(modified)),
        change_time: unix_secs_to_filetime(time_to_secs(modified)),
        is_directory: meta.is_dir(),
        file_index: 0,
    })
}

/// DOS-style glob：`?` 匹配单字符、`*` 匹配任意序列，ASCII 大小写不敏感。
/// char 级双指针 + 星号回溯（与 vendored LocalFsBackend 同算法）。
fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&n[ni])) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi + 1, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// pattern 为 None / 空 / `*` / `*.*`（DOS 惯例）时匹配全部，其余走 glob。
fn pattern_matches(pattern: Option<&str>, name: &str) -> bool {
    match pattern {
        None => true,
        Some(p) if p.is_empty() || p == "*" || p == "*.*" => true,
        Some(p) => glob_match(p, name),
    }
}

// ---------------------------------------------------------------------------
// Backend
// ---------------------------------------------------------------------------

/// VhNAS 存储根后端：单个存储根 → 单个 SMB 共享。
pub struct VhNasFsBackend {
    /// 存储根绝对路径（canonical 后）。
    root: PathBuf,
    /// 根只读标志（StorageRoot.readonly 透传）。
    readonly: bool,
    /// 共享名（= root label，日志与 ConnRegistry label 用）。
    label: String,
    /// 连接登记表（句柄级登记；None = 装配层未传，纯离线测试）。
    conns: Option<Arc<ConnRegistry>>,
}

impl VhNasFsBackend {
    /// 构建后端。
    ///
    /// # Errors
    /// root 路径 canonicalize 失败（目录不存在/不可访问）时返回错误。
    pub fn new(
        root: &str,
        label: String,
        readonly: bool,
        conns: Option<Arc<ConnRegistry>>,
    ) -> Result<Self, CoreError> {
        let canonical = PathBuf::from(root)
            .canonicalize()
            .map_err(|e| CoreError::BadRequest(format!("存储根不可访问：{e}")))?;
        Ok(Self {
            root: canonical,
            readonly,
            label,
            conns,
        })
    }

    /// SmbPath（已协议层验证）→ 根内绝对路径。
    ///
    /// 双层防线：SmbPath 已拒绝 `..`/保留名/禁用字符；此处再把归一化后的
    /// 相对路径过 `PathGuard::normalize`（拒绝反斜杠残余与绝对路径）并词法
    /// 拼接，最后做 symlink 逃逸校验（`resolve_canonical` 对不存在目标退化
    /// 为父链词法校验——新建文件场景恰好需要该语义，两层校验合一）。
    fn resolve(&self, path: &SmbPath) -> SmbResult<PathBuf> {
        let rel = if path.is_root() {
            String::new()
        } else {
            // display_backslash 用 `\` 分隔——PathGuard 拒绝反斜杠，先转 `/`
            let normalized = path.display_backslash().replace('\\', "/");
            PathGuard::normalize(&normalized).map_err(to_smb_err)?
        };
        let full = PathGuard::resolve_lexical(&self.root, &rel);
        // 词法 containment（root 本身 canonical，full 无 `..`）
        if !full.starts_with(&self.root) {
            return Err(SmbError::AccessDenied);
        }
        // 符号链接逃逸校验：canonical 后必须仍在 root 内
        let escaped = PathGuard::resolve_canonical(&self.root, &rel).map_err(to_smb_err)?;
        if !escaped.starts_with(&self.root) {
            return Err(SmbError::AccessDenied);
        }
        Ok(full)
    }

    /// open 选项 → std OpenOptions（OpenIntent 语义映射）。
    fn open_options(opts: &OpenOptions) -> std::fs::OpenOptions {
        let mut o = std::fs::OpenOptions::new();
        if opts.read {
            o.read(true);
        }
        if opts.write {
            o.write(true);
        }
        match opts.intent {
            OpenIntent::Open => {}
            OpenIntent::Create => {
                o.create_new(true);
            }
            OpenIntent::OpenOrCreate => {
                o.create(true);
                o.truncate(false);
            }
            OpenIntent::OverwriteOrCreate => {
                o.create(true);
                o.truncate(true);
            }
            OpenIntent::Truncate => {
                o.truncate(true);
            }
        }
        o
    }

    /// 句柄级 ConnRegistry 登记（open 成功后调用）。
    fn register_conn(&self, name: &str) -> Option<u64> {
        self.conns.as_ref().map(|reg| {
            reg.register(ConnEntry {
                protocol: Protocol::Smb,
                peer_ip: "smb-session".to_string(),
                connected_at: now_secs(),
                label: format!("{}/{}", self.label, name),
            })
        })
    }
}

/// 注销 ConnRegistry 登记（close 与 drop 双路径；unregister 对不存在 id
/// 是 no-op，幂等安全）。
fn release_conn(conns: &Option<Arc<ConnRegistry>>, conn_id: Option<u64>) {
    if let (Some(reg), Some(id)) = (conns, conn_id) {
        reg.unregister(id);
    }
}

// ---------------------------------------------------------------------------
// Handles
// ---------------------------------------------------------------------------

/// 已打开文件句柄（open 时持有 `Arc<File>`，open 后路径变更不影响读写）。
struct VhNasFileHandle {
    file: Arc<std::fs::File>,
    name: String,
    /// 允许写（open opts.write 且存储根非只读）。
    writable: bool,
    /// ConnRegistry 登记句柄（close/drop 时注销）。
    conn_id: Option<u64>,
    conns: Option<Arc<ConnRegistry>>,
}

/// 已打开目录句柄（持有目录路径；列举时实时 read_dir）。
struct VhNasDirHandle {
    abs: PathBuf,
    name: String,
    conn_id: Option<u64>,
    conns: Option<Arc<ConnRegistry>>,
}

#[async_trait]
impl Handle for VhNasFileHandle {
    /// 读 ≤min(len, 64KB) 字节（短读合法；空读由 dispatcher 转 END_OF_FILE）。
    async fn read(&self, offset: u64, len: u32) -> SmbResult<Bytes> {
        let file = Arc::clone(&self.file);
        let n = (len as usize).min(CHUNK);
        let buf = blocking(move || {
            let mut out = vec![0u8; n];
            let mut filled = 0usize;
            loop {
                let r = file.read_at(&mut out[filled..], offset + filled as u64)?;
                if r == 0 {
                    break;
                }
                filled += r;
                if filled == n {
                    break;
                }
            }
            out.truncate(filled);
            Ok::<_, std::io::Error>(out)
        })
        .await?;
        Ok(Bytes::from(buf))
    }

    async fn write(&self, offset: u64, data: &[u8]) -> SmbResult<u32> {
        self.write_owned(offset, data.to_vec()).await
    }

    /// 写入：按 64KB chunk **分片完整写入**（绝不截断丢数据；协议层单请求
    /// 已被 max_write_size 约束，分片仅防御未来上限放宽的场景）。
    async fn write_owned(&self, offset: u64, data: Vec<u8>) -> SmbResult<u32> {
        if !self.writable {
            return Err(SmbError::AccessDenied);
        }
        let file = Arc::clone(&self.file);
        blocking(move || {
            let total = data.len();
            let mut written = 0usize;
            while written < total {
                let end = (written + CHUNK).min(total);
                file.write_all_at(&data[written..end], offset + written as u64)?;
                written = end;
            }
            Ok::<_, std::io::Error>(total)
        })
        .await
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
    }

    async fn flush(&self) -> SmbResult<()> {
        let file = Arc::clone(&self.file);
        blocking(move || file.sync_data()).await
    }

    async fn stat(&self) -> SmbResult<FileInfo> {
        let file = Arc::clone(&self.file);
        let name = self.name.clone();
        blocking(move || {
            let meta = file.metadata()?;
            let created = meta.created().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            let accessed = meta.accessed().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Ok(FileInfo {
                name,
                end_of_file: meta.len(),
                allocation_size: meta.len(),
                creation_time: unix_secs_to_filetime(time_to_secs(created)),
                last_access_time: unix_secs_to_filetime(time_to_secs(accessed)),
                last_write_time: unix_secs_to_filetime(time_to_secs(modified)),
                change_time: unix_secs_to_filetime(time_to_secs(modified)),
                is_directory: false,
                file_index: 0,
            })
        })
        .await
    }

    async fn set_times(&self, times: FileTimes) -> SmbResult<()> {
        if !self.writable {
            return Err(SmbError::AccessDenied);
        }
        let file = Arc::clone(&self.file);
        blocking(move || {
            let mut std_times = std::fs::FileTimes::new();
            if let Some(ft) = times.last_write_time {
                if let Some(t) = filetime_to_system_time(ft) {
                    std_times = std_times.set_modified(t);
                }
            }
            if let Some(ft) = times.last_access_time {
                if let Some(t) = filetime_to_system_time(ft) {
                    std_times = std_times.set_accessed(t);
                }
            }
            // creation_time / change_time：稳定版 std::fs::FileTimes 无对应
            // setter，按 vendored LocalFsBackend 同口径静默忽略
            file.set_times(std_times)
        })
        .await
    }

    async fn truncate(&self, len: u64) -> SmbResult<()> {
        if !self.writable {
            return Err(SmbError::AccessDenied);
        }
        let file = Arc::clone(&self.file);
        blocking(move || file.set_len(len)).await
    }

    /// 目录列举走目录句柄；文件句柄不支持。
    async fn list_dir(&self, _pattern: Option<&str>) -> SmbResult<Vec<DirEntry>> {
        Err(SmbError::NotADirectory)
    }

    async fn close(self: Box<Self>) -> SmbResult<()> {
        release_conn(&self.conns, self.conn_id);
        Ok(())
    }
}

impl Drop for VhNasFileHandle {
    fn drop(&mut self) {
        // close 未被调用（会话中断）也保证注销；unregister 幂等
        release_conn(&self.conns, self.conn_id);
    }
}

#[async_trait]
impl Handle for VhNasDirHandle {
    async fn read(&self, _offset: u64, _len: u32) -> SmbResult<Bytes> {
        Err(SmbError::IsDirectory)
    }

    async fn write(&self, _offset: u64, _data: &[u8]) -> SmbResult<u32> {
        Err(SmbError::IsDirectory)
    }

    async fn flush(&self) -> SmbResult<()> {
        Ok(())
    }

    async fn stat(&self) -> SmbResult<FileInfo> {
        let abs = self.abs.clone();
        let name = self.name.clone();
        blocking(move || file_info(&abs, name)).await
    }

    async fn set_times(&self, _times: FileTimes) -> SmbResult<()> {
        // 目录 set_times 无稳定跨平台 API，与 LocalFsBackend 同口径拒绝
        Err(SmbError::NotSupported)
    }

    async fn truncate(&self, _len: u64) -> SmbResult<()> {
        Err(SmbError::IsDirectory)
    }

    /// 目录列举：read_dir 实时收集 + DOS glob 匹配（dispatcher 不后过滤）。
    /// 非 UTF-8 文件名跳过（SMB wire 为 UTF-16，不产出非法 Unicode）。
    async fn list_dir(&self, pattern: Option<&str>) -> SmbResult<Vec<DirEntry>> {
        let abs = self.abs.clone();
        let pat = pattern.map(str::to_owned);
        let entries = blocking(move || {
            let rd = std::fs::read_dir(&abs)?;
            let mut out = Vec::new();
            for entry in rd.flatten() {
                let os_name = entry.file_name();
                let Some(name) = os_name.to_str().map(str::to_owned) else {
                    continue;
                };
                if !pattern_matches(pat.as_deref(), &name) {
                    continue;
                }
                let info = file_info(&entry.path(), name)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                out.push(DirEntry { info });
            }
            Ok::<_, std::io::Error>(out)
        })
        .await?;
        Ok(entries)
    }

    async fn close(self: Box<Self>) -> SmbResult<()> {
        release_conn(&self.conns, self.conn_id);
        Ok(())
    }
}

impl Drop for VhNasDirHandle {
    fn drop(&mut self) {
        release_conn(&self.conns, self.conn_id);
    }
}

// ---------------------------------------------------------------------------
// ShareBackend
// ---------------------------------------------------------------------------

#[async_trait]
impl ShareBackend for VhNasFsBackend {
    async fn open(&self, path: &SmbPath, opts: OpenOptions) -> SmbResult<Box<dyn Handle>> {
        // 只读根：写类意图（显式 write 或任一 CREATE/Truncate 意图）backend
        // 层就拒（协议层 capabilities.is_read_only 亦已钳制，双保险）
        let writes = opts.write
            || matches!(
                opts.intent,
                OpenIntent::Create
                    | OpenIntent::OpenOrCreate
                    | OpenIntent::OverwriteOrCreate
                    | OpenIntent::Truncate
            );
        if self.readonly && writes {
            return Err(SmbError::AccessDenied);
        }
        let abs = self.resolve(path)?;
        let name = path.file_name().unwrap_or(&self.label).to_string();

        // ---- 目录分支 ----
        if opts.directory {
            match opts.intent {
                OpenIntent::Create => {
                    let abs2 = abs.clone();
                    blocking(move || std::fs::create_dir(&abs2)).await?;
                }
                OpenIntent::OpenOrCreate => {
                    let abs2 = abs.clone();
                    blocking(move || {
                        if abs2.symlink_metadata().is_err() {
                            std::fs::create_dir(&abs2)?;
                        }
                        Ok::<_, std::io::Error>(())
                    })
                    .await?;
                }
                // Truncate/OverwriteOrCreate 对目录无意义，与 LocalFsBackend
                // 同口径拒绝；Open 意图走下方存在性校验
                OpenIntent::Truncate | OpenIntent::OverwriteOrCreate => {
                    return Err(SmbError::NameInvalid);
                }
                OpenIntent::Open => {}
            }
            // Open/OpenOrCreate/Create 都要求最终确实是个目录
            let abs2 = abs.clone();
            blocking(move || {
                if !abs2.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "directory does not exist",
                    ));
                }
                Ok(())
            })
            .await?;
            let conn_id = self.register_conn(&name);
            return Ok(Box::new(VhNasDirHandle {
                abs,
                name,
                conn_id,
                conns: self.conns.clone(),
            }));
        }

        // ---- 文件分支：探测目标是目录的情况（non_directory / 意图分派）----
        let probe = abs.clone();
        let probe_meta = blocking(move || {
            match probe.symlink_metadata() {
                Ok(m) => Ok(Some(m)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        })
        .await?;
        if let Some(meta) = probe_meta {
            if meta.is_dir() {
                if opts.non_directory {
                    return Err(SmbError::IsDirectory);
                }
                match opts.intent {
                    // 个别客户端对目录先发非目录 CREATE 探测：Open/OpenOrCreate
                    // 退化为目录句柄（Finder 兼容），Create → Exists
                    OpenIntent::Open | OpenIntent::OpenOrCreate => {
                        let conn_id = self.register_conn(&name);
                        return Ok(Box::new(VhNasDirHandle {
                            abs,
                            name,
                            conn_id,
                            conns: self.conns.clone(),
                        }));
                    }
                    OpenIntent::Create => return Err(SmbError::Exists),
                    OpenIntent::Truncate | OpenIntent::OverwriteOrCreate => {
                        return Err(SmbError::IsDirectory);
                    }
                }
            }
        } else if matches!(opts.intent, OpenIntent::Open | OpenIntent::Truncate) {
            return Err(SmbError::NotFound);
        }

        // ---- 实际打开（OpenIntent 语义由 open_options 映射保证；父目录缺失
        // 时 create 失败 → NotFound，协议层转 OBJECT_PATH_NOT_FOUND）----
        let open_abs = abs.clone();
        let oo = Self::open_options(&opts);
        let file = blocking(move || oo.open(&open_abs)).await?;
        let conn_id = self.register_conn(&name);
        Ok(Box::new(VhNasFileHandle {
            file: Arc::new(file),
            name,
            writable: opts.write && !self.readonly,
            conn_id,
            conns: self.conns.clone(),
        }))
    }

    async fn unlink(&self, path: &SmbPath) -> SmbResult<()> {
        if self.readonly {
            return Err(SmbError::AccessDenied);
        }
        if path.is_root() {
            // 拒绝删除共享根本身
            return Err(SmbError::AccessDenied);
        }
        let abs = self.resolve(path)?;
        blocking(move || {
            if abs.is_dir() {
                // remove_dir 拒绝非空目录 → NotEmpty（io_to_smb 已映射）
                std::fs::remove_dir(&abs)
            } else {
                std::fs::remove_file(&abs)
            }
        })
        .await
    }

    async fn rename(&self, from: &SmbPath, to: &SmbPath) -> SmbResult<()> {
        if self.readonly {
            return Err(SmbError::AccessDenied);
        }
        if from.is_root() || to.is_root() {
            return Err(SmbError::NameInvalid);
        }
        let src = self.resolve(from)?;
        let dst = self.resolve(to)?;
        if dst.symlink_metadata().is_ok() {
            // trait 约定：to 已存在必须拒绝（不覆盖）
            return Err(SmbError::Exists);
        }
        blocking(move || std::fs::rename(&src, &dst)).await
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            is_read_only: self.readonly,
            // APFS/HFS+ 默认大小写不敏感；Linux 常见 ext4 敏感。与
            // vendored LocalFsBackend 同口径按平台区分。
            case_sensitive: cfg!(any(target_os = "linux", target_os = "freebsd")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_backend(tag: &str) -> (VhNasFsBackend, PathBuf) {
        let dir = std::env::temp_dir().join(format!("vhnas_smb_be_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let backend =
            VhNasFsBackend::new(dir.to_str().unwrap(), "testroot".to_string(), false, None)
                .unwrap();
        (backend, dir)
    }

    fn path(rel: &str) -> SmbPath {
        rel.parse().unwrap()
    }

    fn opts_rw(intent: OpenIntent) -> OpenOptions {
        OpenOptions {
            read: true,
            write: true,
            intent,
            directory: false,
            non_directory: true,
            delete_on_close: false,
        }
    }

    fn opts_read() -> OpenOptions {
        OpenOptions {
            read: true,
            write: false,
            intent: OpenIntent::Open,
            directory: false,
            non_directory: false,
            delete_on_close: false,
        }
    }

    fn opts_dir(intent: OpenIntent) -> OpenOptions {
        OpenOptions {
            read: true,
            write: false,
            intent,
            directory: true,
            non_directory: false,
            delete_on_close: false,
        }
    }

    #[tokio::test]
    async fn open_create_write_read_roundtrip() {
        let (be, dir) = test_backend("rw");
        let h = be
            .open(&path("hello.txt"), opts_rw(OpenIntent::OverwriteOrCreate))
            .await
            .unwrap();
        let n = h.write(0, b"hello smb").await.unwrap();
        assert_eq!(n, 9);
        h.flush().await.unwrap();
        h.close().await.unwrap();
        // 读回
        let h2 = be.open(&path("hello.txt"), opts_read()).await.unwrap();
        let data = h2.read(0, 64).await.unwrap();
        assert_eq!(&data[..], b"hello smb");
        let info = h2.stat().await.unwrap();
        assert_eq!(info.end_of_file, 9);
        assert!(!info.is_directory);
        // EOF 语义：读到文件末尾返回空 Bytes（dispatcher 转 END_OF_FILE）
        let eof = h2.read(9, 64).await.unwrap();
        assert!(eof.is_empty());
        h2.close().await.unwrap();
        assert!(dir.join("hello.txt").exists());
    }

    #[tokio::test]
    async fn write_across_chunk_boundary() {
        // >64KB 写入必须分片完整落盘（绝不截断丢数据）
        let (be, _dir) = test_backend("chunk");
        let payload: Vec<u8> = (0..CHUNK + 1234).map(|i| (i % 251) as u8).collect();
        let h = be
            .open(&path("big.bin"), opts_rw(OpenIntent::OverwriteOrCreate))
            .await
            .unwrap();
        let n = h.write_owned(0, payload.clone()).await.unwrap();
        assert_eq!(n as usize, payload.len());
        let h2 = be.open(&path("big.bin"), opts_read()).await.unwrap();
        let part1 = h2.read(0, CHUNK as u32).await.unwrap();
        let part2 = h2
            .read(CHUNK as u64, (payload.len() - CHUNK) as u32)
            .await
            .unwrap();
        assert_eq!(part1.len(), CHUNK);
        assert_eq!(part1[..], payload[..CHUNK]);
        assert_eq!(part2[..], payload[CHUNK..]);
        h2.close().await.unwrap();
    }

    #[tokio::test]
    async fn open_missing_fails_not_found() {
        let (be, _dir) = test_backend("missing");
        // Box<dyn Handle> 未实现 Debug，用 match 断言
        let err = match be.open(&path("nope.bin"), opts_read()).await {
            Ok(_) => panic!("打开不存在文件应返回 NotFound"),
            Err(e) => e,
        };
        assert!(matches!(err, SmbError::NotFound));
    }

    #[tokio::test]
    async fn list_dir_and_chinese_names_with_pattern() {
        let (be, dir) = test_backend("list");
        std::fs::write(dir.join("中文文件.txt"), b"data").unwrap();
        std::fs::create_dir(dir.join("子目录")).unwrap();
        std::fs::write(dir.join("photo_001.jpg"), b"j").unwrap();
        let dh = be
            .open(&SmbPath::root(), opts_dir(OpenIntent::Open))
            .await
            .unwrap();
        // 全量
        let entries = dh.list_dir(None).await.unwrap();
        assert_eq!(entries.len(), 3);
        let zh = entries
            .iter()
            .find(|e| e.info.name == "中文文件.txt")
            .unwrap();
        assert_eq!(zh.info.end_of_file, 4);
        assert!(!zh.info.is_directory);
        // DOS glob：*.jpg
        let jpgs = dh.list_dir(Some("*.jpg")).await.unwrap();
        assert_eq!(jpgs.len(), 1);
        assert_eq!(jpgs[0].info.name, "photo_001.jpg");
        // 中文前缀 glob
        let zh2 = dh.list_dir(Some("中文*")).await.unwrap();
        assert_eq!(zh2.len(), 1);
        assert_eq!(zh2[0].info.name, "中文文件.txt");
        dh.close().await.unwrap();
    }

    #[tokio::test]
    async fn dir_create_list_unlink() {
        let (be, dir) = test_backend("dirops");
        // 建目录（中文）
        let dh = be
            .open(&path("新建目录"), opts_dir(OpenIntent::Create))
            .await
            .unwrap();
        dh.close().await.unwrap();
        assert!(dir.join("新建目录").is_dir());
        // 重复建 → Exists
        let err = match be
            .open(&path("新建目录"), opts_dir(OpenIntent::Create))
            .await
        {
            Ok(_) => panic!("重复建目录应返回 Exists"),
            Err(e) => e,
        };
        assert!(matches!(err, SmbError::Exists));
        // 非空目录 unlink → NotEmpty
        std::fs::write(dir.join("新建目录").join("inner.txt"), b"x").unwrap();
        let err = be.unlink(&path("新建目录")).await.unwrap_err();
        assert!(matches!(err, SmbError::NotEmpty));
        // 不存在目录 open dir → NotFound
        let err = match be
            .open(&path("不存在目录"), opts_dir(OpenIntent::Open))
            .await
        {
            Ok(_) => panic!("打开不存在目录应返回 NotFound"),
            Err(e) => e,
        };
        assert!(matches!(err, SmbError::NotFound));
    }

    #[tokio::test]
    async fn rename_rejects_existing_target() {
        let (be, dir) = test_backend("rename");
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        std::fs::write(dir.join("b.txt"), b"b").unwrap();
        let err = be
            .rename(&path("a.txt"), &path("b.txt"))
            .await
            .unwrap_err();
        assert!(matches!(err, SmbError::Exists));
        be.rename(&path("a.txt"), &path("c.txt")).await.unwrap();
        assert!(dir.join("c.txt").exists());
        assert!(!dir.join("a.txt").exists());
    }

    #[tokio::test]
    async fn readonly_backend_rejects_write() {
        let dir = std::env::temp_dir().join(format!("vhnas_smb_be_ro_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.txt"), b"x").unwrap();
        let be = VhNasFsBackend::new(dir.to_str().unwrap(), "ro".to_string(), true, None).unwrap();
        let err = match be.open(&path("x.txt"), opts_rw(OpenIntent::Open)).await {
            Ok(_) => panic!("只读根写打开应返回 AccessDenied"),
            Err(e) => e,
        };
        assert!(matches!(err, SmbError::AccessDenied));
        // 读仍放行
        let h = be.open(&path("x.txt"), opts_read()).await.unwrap();
        assert_eq!(&h.read(0, 16).await.unwrap()[..], b"x");
        h.close().await.unwrap();
        let caps = be.capabilities();
        assert!(caps.is_read_only);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filetime_roundtrip() {
        let now: u64 = 1_788_000_000;
        let ft = unix_secs_to_filetime(now);
        assert_eq!(filetime_to_unix_secs(ft), now);
        assert_eq!(filetime_to_unix_secs(0), 0);
    }

    #[test]
    fn glob_patterns() {
        assert!(glob_match("*.jpg", "photo_001.jpg"));
        assert!(!glob_match("*.jpg", "photo.png"));
        assert!(glob_match("photo_???.jpg", "photo_001.jpg"));
        assert!(glob_match("*.JPG", "a.jpg"));
        assert!(glob_match("*", "任意中文.txt"));
        assert!(glob_match("a*b*c", "aXbYc"));
        assert!(!glob_match("a*b*c", "aXbY"));
        // DOS 惯例：*.* 匹配一切（含无扩展名）
        assert!(pattern_matches(Some("*.*"), "noext"));
        assert!(pattern_matches(None, "anything"));
        assert!(pattern_matches(Some("*"), "anything"));
    }
}
