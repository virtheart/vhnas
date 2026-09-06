//! 应用状态聚合。

use std::sync::{Arc, RwLock};
use std::time::Instant;
use vhnas_core::config::Config;
use vhnas_core::db::Db;
use vhnas_core::service::{AuthService, FileService, ShareService, StorageService, ThumbnailService};
use vhnas_core::util::conn_registry::ConnRegistry;

/// 全局共享状态（Arc 包裹后进入 axum State）。
pub struct AppState {
    pub db: Arc<Db>,
    /// 运行时可变配置（RWLock；写频率极低）
    pub config: RwLock<Config>,
    pub auth: Arc<AuthService>,
    pub storage: Arc<StorageService>,
    pub files: Arc<FileService>,
    pub shares: Arc<ShareService>,
    /// 缩略图基础服务（V03；文件管理与未来 photos 双消费方）
    pub thumbs: Arc<ThumbnailService>,
    /// 全协议连接登记表（§1.8：HTTP/WebDAV/SFTP/SMB）
    pub conns: Arc<ConnRegistry>,
    /// 数据目录（trash / wallpaper / thumbnails / db）
    pub data_dir: std::path::PathBuf,
    /// 进程启动时刻（运行时长统计）
    pub started_at: Instant,
}
