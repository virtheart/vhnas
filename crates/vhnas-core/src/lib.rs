#![forbid(unsafe_code)]
//! VhNAS 核心库。
//!
//! 职责边界：持久化（redb 封装 + schema 迁移）、数据模型、核心服务
//! （认证 / 存储 / 文件 / 分享 / 缩略图）、路径安全（PathGuard）与基础工具
//! （RingBuffer、ConnRegistry）。本 crate 不依赖任何 HTTP 框架，可独立测试。
//! SFTP / SMB 协议服务经 crate feature（`sftp` / `smb`）门控编译。

pub mod config;
pub mod db;
pub mod error;
pub mod model;
pub mod module;
pub mod photos;
pub mod service;
pub mod util;

pub use config::{Config, DesktopConfig, ModulesConfig, SecurityConfig, ServerConfig};
pub use db::db_open;
pub use error::CoreError;

/// 库版本号，供 /api/system/status 上报。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
