//! 应用状态聚合。

use std::sync::{Arc, RwLock};
use std::time::Instant;
use vhnas_core::config::Config;
use vhnas_core::db::Db;
use vhnas_core::service::{AuthService, FileService, ShareService, StorageService};

/// 全局共享状态（Arc 包裹后进入 axum State）。
pub struct AppState {
    pub db: Arc<Db>,
    /// 运行时可变配置（RWLock；写频率极低）
    pub config: RwLock<Config>,
    pub auth: Arc<AuthService>,
    pub storage: Arc<StorageService>,
    pub files: Arc<FileService>,
    pub shares: Arc<ShareService>,
    /// 数据目录（trash / wallpaper / db）
    pub data_dir: std::path::PathBuf,
    /// 进程启动时刻（运行时长统计）
    pub started_at: Instant,
}
