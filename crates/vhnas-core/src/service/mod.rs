//! 核心服务层：认证 / 存储 / 文件 / 分享 / 缩略图（SFTP、SMB 见 feature 门控模块）。

pub mod auth;
pub mod file_service;
pub mod share_service;
pub mod storage_service;
pub mod thumbnail;

#[cfg(feature = "sftp")]
pub mod sftp;
#[cfg(feature = "smb")]
pub mod smb;

pub use auth::{AuthService, LoginOutcome};
pub use file_service::FileService;
pub use share_service::ShareService;
pub use storage_service::StorageService;
pub use thumbnail::{ThumbSize, ThumbnailService};
