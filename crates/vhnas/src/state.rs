//! 应用状态聚合。

use std::sync::{Arc, RwLock};
use std::time::Instant;
#[cfg(feature = "sftp")]
use vhnas_core::service::sftp::SftpService;
#[cfg(feature = "smb")]
use vhnas_core::service::smb::SmbService;
use vhnas_core::config::Config;
use vhnas_core::db::Db;
use vhnas_core::photos::PhotosService;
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
    /// 缩略图基础服务（V03；文件管理与 photos 双消费方）
    pub thumbs: Arc<ThumbnailService>,
    /// 照片模块服务（V05；模块关闭时仍装配，handler 侧按开关拒绝）
    pub photos: Arc<PhotosService>,
    /// 全协议连接登记表（§1.8：HTTP/WebDAV/SFTP/SMB）
    pub conns: Arc<ConnRegistry>,
    /// SFTP 服务（V04，feature sftp；运行状态查询与未来启停 API）
    #[cfg(feature = "sftp")]
    pub sftp: Arc<SftpService>,
    /// SMB 服务（V07，feature smb；运行状态查询）
    #[cfg(feature = "smb")]
    pub smb: Arc<SmbService>,
    /// 数据目录（trash / wallpaper / thumbnails / hostkey / db）
    pub data_dir: std::path::PathBuf,
    /// 进程启动时刻（运行时长统计）
    pub started_at: Instant,
}
