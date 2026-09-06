//! 核心服务层：认证 / 存储 / 文件 / 分享。

pub mod auth;
pub mod file_service;
pub mod share_service;
pub mod storage_service;

pub use auth::{AuthService, LoginOutcome};
pub use file_service::FileService;
pub use share_service::ShareService;
pub use storage_service::StorageService;
