//! 照片模块（架构 §1.3，R5，Module trait 转正）。
//!
//! 组成：
//! - `index.rs`：redb 读写封装（PHOTO_DIRS / PHOTOS / PHOTOS_TAKEN）；
//! - `scanner.rs`：后台扫描（启用即全量 + 每 10 分钟增量，取消协作）；
//! - `timeline.rs`：时间线/目录双视图游标分页 + 月/日分组；
//! - `mod.rs`（本文件）：`PhotosService` 服务聚合 + `PhotosModule`
//!   实现 `Module` trait（enabled/routes/描述；真实生命周期由 bin 层
//!   在 AppState 装配时持有 `PhotosService` 并调用 start/shutdown）。
//!
//! 注册顺序：photos → backup（架构 §7.3）。bin 层路由见
//! `crates/vhnas/src/routes/api_photos.rs`。

pub mod index;
pub mod scanner;
pub mod timeline;

use crate::config::ModulesConfig;
use crate::db::schema::{PhotoDir, PhotoRecord};
use crate::db::Db;
use crate::error::CoreError;
use crate::module::{Module, RouteDesc};
use crate::util::conn_registry::now_secs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

pub use index::PhotoIndex;
pub use scanner::PhotoScanner;
pub use timeline::Timeline;

/// 照片模块路由描述（bin 层据此注册真实 axum 路由）。
pub const ROUTES: [RouteDesc; 10] = [
    RouteDesc { method: "GET", path: "/api/photos/dirs" },
    RouteDesc { method: "POST", path: "/api/photos/dirs" },
    RouteDesc { method: "DELETE", path: "/api/photos/dirs/{id}" },
    RouteDesc { method: "POST", path: "/api/photos/dirs/{id}/scan" },
    RouteDesc { method: "GET", path: "/api/photos/timeline" },
    RouteDesc { method: "GET", path: "/api/photos/folder" },
    RouteDesc { method: "GET", path: "/api/photos/photo/{id}" },
    RouteDesc { method: "GET", path: "/api/photos/photo/{id}/file" },
    RouteDesc { method: "GET", path: "/api/photos/thumb" },
    RouteDesc { method: "POST", path: "/api/photos/share" },
];

/// 照片模块服务聚合（bin 层 `AppState.photos` 持有）。
pub struct PhotosService {
    pub index: Arc<PhotoIndex>,
    pub timeline: Arc<Timeline>,
    scanner: Arc<PhotoScanner>,
    /// 模块是否已启动（start 幂等 + 路由守卫）
    started: AtomicBool,
    /// 扫描循环 JoinHandle（shutdown 时 abort）
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl PhotosService {
    /// 构建服务（不启动扫描；`start` 由 bin 层在 tokio 上下文内调用）。
    #[must_use]
    pub fn new(db: Arc<Db>, data_dir: PathBuf) -> Self {
        let index = Arc::new(PhotoIndex::new(db));
        let timeline = Arc::new(Timeline::new(Arc::clone(&index)));
        let scanner = Arc::new(PhotoScanner::new(Arc::clone(&index)));
        let _ = data_dir; // 预留：缩略图预热队列等挂载点（V06 前端联调时用）
        Self {
            index,
            timeline,
            scanner,
            started: AtomicBool::new(false),
            task: Mutex::new(None),
        }
    }

    /// 模块启用时启动后台扫描循环（重复调用幂等）。
    pub async fn start(&self) {
        if self.started.swap(true, Ordering::Relaxed) {
            return;
        }
        let dirs = self.index.list_dirs().unwrap_or_default();
        let handle = self.scanner.clone().spawn_loop(dirs).await;
        *self.task.lock().await = Some(handle);
    }

    /// 优雅停机：abort 扫描任务。
    pub async fn shutdown(&self) {
        self.started.store(false, Ordering::Relaxed);
        self.scanner.shutdown().await;
        if let Some(h) = self.task.lock().await.take() {
            h.abort();
        }
    }

    // ---- 目录管理（bin 层 API 转发） ----

    /// 全部照片目录。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    pub fn list_dirs(&self) -> Result<Vec<PhotoDir>, CoreError> {
        self.index.list_dirs()
    }

    /// 显式添加照片目录（Q2 决策；路径须存在且为目录）。
    ///
    /// # Errors
    /// 目录不存在 → `BadRequest`；路径不可达 → `PhotoDirUnreachable`（5001）；
    /// 重复/嵌套 → `Conflict`。
    pub fn add_dir(&self, path: &str, label: &str) -> Result<PhotoDir, CoreError> {
        let p = PathBuf::from(path);
        if !p.is_dir() {
            return Err(CoreError::BadRequest(format!("目录不存在或不是目录：{path}")));
        }
        let canonical = p
            .canonicalize()
            .map_err(|e| CoreError::PhotoDirUnreachable(format!("{path}：{e}")))?;
        let existing = self.index.list_dirs()?;
        if existing
            .iter()
            .any(|d| Path::new(&d.path).canonicalize().is_ok_and(|c| c == canonical))
        {
            return Err(CoreError::Conflict("该目录已添加".into()));
        }
        for d in &existing {
            if let Ok(c) = Path::new(&d.path).canonicalize() {
                if canonical.starts_with(&c) || c.starts_with(&canonical) {
                    return Err(CoreError::Conflict(format!(
                        "与照片目录「{}」相互嵌套",
                        d.label
                    )));
                }
            }
        }
        let dir = PhotoDir {
            id: uuid::Uuid::new_v4().to_string(),
            path: canonical.to_string_lossy().to_string(),
            label: label.to_string(),
            added_at: now_secs(),
            last_scan_at: 0,
            scan_state: "running".to_string(),
            file_count: 0,
        };
        self.index.put_dir(&dir)?;
        // 运行时新增目录立即全量扫描（不等 10 分钟增量 tick；spawn_loop 只
        // 快照启动时的目录，事后 add 的目录必须单独触发）
        let scanner = Arc::clone(&self.scanner);
        let d = dir.clone();
        tokio::spawn(async move {
            let res =
                tokio::task::spawn_blocking(move || scanner.scan_dir_blocking(&d, false)).await;
            if let Ok(Err(e)) = res {
                tracing::warn!(target: "vhnas::photos", "新目录首次扫描失败：{e}");
            }
        });
        Ok(dir)
    }

    /// 删除照片目录 + 级联删全部索引行。
    ///
    /// # Errors
    /// 目录不存在 → `NotFound`；DB 写失败 → 对应错误。
    pub fn remove_dir(&self, dir_id: &str) -> Result<(), CoreError> {
        let dir = self
            .index
            .get_dir(dir_id)?
            .ok_or(CoreError::NotFound)?;
        for photo in self.index.photos_of_dir(&dir.id)? {
            self.index.delete_photo(&photo)?;
        }
        self.index.delete_dir(&dir.id)?;
        Ok(())
    }

    /// 手动触发单目录重扫（全量口径，后台执行立即返回）。
    ///
    /// # Errors
    /// 目录不存在 → `NotFound`；目录不可达 → `PhotoDirUnreachable`（5001）。
    ///
    /// # Panics
    /// 无 tokio 上下文时 panic（bin 层调用点均在 runtime 内）。
    pub fn rescan_dir(&self, dir_id: &str) -> Result<(), CoreError> {
        let dir = self
            .index
            .get_dir(dir_id)?
            .ok_or(CoreError::NotFound)?;
        // 即时可达性校验（5001 语义化响应；扫描侧还有兜底标记）
        let p = Path::new(&dir.path);
        if !p.is_dir() {
            return Err(CoreError::PhotoDirUnreachable(dir.path.clone()));
        }
        let scanner = Arc::clone(&self.scanner);
        tokio::spawn(async move {
            let d = dir;
            let res =
                tokio::task::spawn_blocking(move || scanner.scan_dir_blocking(&d, false)).await;
            if let Ok(Err(e)) = res {
                tracing::warn!(target: "vhnas::photos", "手动重扫失败：{e}");
            }
        });
        Ok(())
    }

    /// 单张照片详情（含 EXIF 全字段）。
    ///
    /// # Errors
    /// 不存在 → `NotFound`。
    pub fn photo_detail(&self, photo_id: u64) -> Result<PhotoRecord, CoreError> {
        self.index
            .get_photo(photo_id)?
            .ok_or(CoreError::NotFound)
    }
}

/// Module trait 实现（模块开关 + 路由声明 + 工厂注册）。
///
/// 真实生命周期管理（start/shutdown）由 bin 层直接持有 `PhotosService`
/// 完成——`Module` trait 是同步接口，扫描任务的 async 生命周期无法经其
/// 表达；本结构承担「模块元数据 + 注册声明」职责。
pub struct PhotosModule {
    service: Option<Arc<PhotosService>>,
}

impl PhotosModule {
    /// 绑定已装配的服务实例（bin 层构建 AppState 后调用）。
    #[must_use]
    pub fn with_service(service: Arc<PhotosService>) -> Self {
        Self {
            service: Some(service),
        }
    }

    /// 工厂（ModuleRegistry factories 用；无服务实例的合规占位）。
    #[must_use]
    pub fn factory() -> Box<dyn Fn() -> Box<dyn Module> + Send + Sync> {
        Box::new(|| Box::new(Self { service: None }))
    }
}

impl Module for PhotosModule {
    fn id(&self) -> &'static str {
        "photos"
    }

    fn name(&self) -> &'static str {
        "照片"
    }

    fn enabled(&self, cfg: &ModulesConfig) -> bool {
        cfg.photos
    }

    /// 懒初始化：校验 PHOTO_DIRS 表可读 + 目录可达性检查（不可达仅告警，
    /// 扫描器会后台重试；即时 5001 校验在 add_dir/rescan 时返回）。
    ///
    /// # Errors
    /// DB 读失败时返回错误。
    fn init(&mut self, ctx: &crate::module::ModuleCtx) -> Result<(), CoreError> {
        if let Some(svc) = &self.service {
            let dirs = svc.list_dirs()?;
            for d in &dirs {
                if !Path::new(&d.path).is_dir() {
                    tracing::warn!(
                        target: "vhnas::photos",
                        dir = %d.label,
                        "照片目录不可达（将随增量扫描重试）：{}",
                        d.path
                    );
                }
            }
            let _ = ctx; // data_dir 预留（V06 前端联调挂载点）
            return Ok(());
        }
        // 工厂路径（无服务实例）：仅声明合规，实际接线在 bin 层
        Ok(())
    }

    fn routes(&self) -> Vec<RouteDesc> {
        ROUTES.to_vec()
    }

    /// 释放缓存、终止后台任务（同步接口：置取消标记 + abort）。
    fn shutdown(&mut self) {
        if let Some(svc) = self.service.take() {
            // 协作取消：scanner 循环在文件/目录边界检查标记后退出。
            // trait 同步约束下不做 async 等待，abort 由 bin 层
            // `PhotosService::shutdown()`（async）兜底。
            svc.request_shutdown();
        }
    }
}

impl PhotosService {
    /// 同步取消请求（Module::shutdown 兼容路径；完整清理见 async `shutdown`）。
    fn request_shutdown(&self) {
        self.started.store(false, Ordering::Relaxed);
        self.scanner.request_cancel();
    }
}
