//! 配置模型与默认值。
//!
//! 所有配置以 JSON 字符串整存整取在 CONFIG 表的对应键下：
//! `"server"` / `"modules"` / `"security"` / `"desktop"` / `"storage_roots"`。
//! 时间一律 Unix 秒（u64），不引入 chrono。

use crate::db::schema;
use crate::db::Db;
use crate::error::{map_internal, CoreError};
use serde::{Deserialize, Serialize};

/// 服务器监听配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// 监听地址，默认所有网卡
    pub bind_addr: String,
    /// 监听端口（主理人定案：8322）
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0".to_string(),
            port: 8322,
        }
    }
}

/// 模块开关（v0.1 photos / media 均默认关闭且不可开启，仅占位）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(Default)]
pub struct ModulesConfig {
    pub photos: bool,
    pub media: bool,
}


/// 安全策略配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// 会话超时（秒），滑动续期
    pub session_timeout_secs: u64,
    /// 登录失败锁定阈值
    pub max_login_failures: u32,
    /// 锁定时长（秒）
    pub lockout_secs: u64,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            session_timeout_secs: 86400,
            max_login_failures: 5,
            lockout_secs: 300,
        }
    }
}

/// Web-OS 桌面偏好（增补决议 #1）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopConfig {
    /// 自定义壁纸文件名（存于 data_dir/wallpaper/），None = 内置 CSS 渐变
    pub wallpaper_path: Option<String>,
    /// Dock 图标展示顺序（应用 id 列表）
    pub dock_order: Vec<String>,
    /// 主题：light / dark / auto
    pub theme: String,
    /// 是否自动隐藏 Dock
    pub dock_autohide: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            wallpaper_path: None,
            dock_order: vec![
                "dashboard".to_string(),
                "files".to_string(),
                "storage".to_string(),
                "settings".to_string(),
                "photos".to_string(),
                "media".to_string(),
                "backup".to_string(),
                "monitor".to_string(),
            ],
            theme: "auto".to_string(),
            dock_autohide: false,
        }
    }
}

/// 聚合配置：从 DB 加载，缺项回落默认值。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    pub server: ServerConfig,
    pub modules: ModulesConfig,
    pub security: SecurityConfig,
    pub desktop: DesktopConfig,
}

impl Config {
    /// 从 CONFIG 表读取全部配置；任何键缺失或解析失败均回落默认值。
    pub fn load(db: &Db) -> Result<Self, CoreError> {
        let server = db
            .get_json::<ServerConfig>(&schema::CONFIG, schema::KEY_SERVER)?
            .unwrap_or_default();
        let modules = db
            .get_json::<ModulesConfig>(&schema::CONFIG, schema::KEY_MODULES)?
            .unwrap_or_default();
        let security = db
            .get_json::<SecurityConfig>(&schema::CONFIG, schema::KEY_SECURITY)?
            .unwrap_or_default();
        let desktop = db
            .get_json::<DesktopConfig>(&schema::CONFIG, schema::KEY_DESKTOP)?
            .unwrap_or_default();
        Ok(Self {
            server,
            modules,
            security,
            desktop,
        })
    }

    /// 持久化 server 配置。
    pub fn save_server(&self, db: &Db) -> Result<(), CoreError> {
        db.put_json(&schema::CONFIG, schema::KEY_SERVER, &self.server)
    }

    /// 持久化模块开关。
    pub fn save_modules(&self, db: &Db) -> Result<(), CoreError> {
        db.put_json(&schema::CONFIG, schema::KEY_MODULES, &self.modules)
    }

    /// 持久化安全策略。
    pub fn save_security(&self, db: &Db) -> Result<(), CoreError> {
        db.put_json(&schema::CONFIG, schema::KEY_SECURITY, &self.security)
    }

    /// 持久化桌面偏好。
    pub fn save_desktop(&self, db: &Db) -> Result<(), CoreError> {
        db.put_json(&schema::CONFIG, schema::KEY_DESKTOP, &self.desktop)
    }

    /// 校验主题合法值。
    pub fn valid_theme(theme: &str) -> Result<(), CoreError> {
        if matches!(theme, "light" | "dark" | "auto") {
            Ok(())
        } else {
            Err(CoreError::BadRequest(
                "theme 仅支持 light / dark / auto".to_string(),
            ))
        }
    }
}

/// 由 `map_internal` 消除未使用告警的占位引用（供未来扩展使用）。
#[allow(dead_code)]
fn _touch() {
    let _ = map_internal::<u8, std::fmt::Error>(Err(std::fmt::Error));
}
