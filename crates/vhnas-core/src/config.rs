//! 配置模型与默认值。
//!
//! 所有配置以 JSON 字符串整存整取在 CONFIG 表的对应键下：
//! `"server"` / `"modules"` / `"security"` / `"desktop"` / `"storage_roots"` / `"backup"`。
//! 时间一律 Unix 秒（u64），不引入 chrono。
//! schema 纪律：JSON 记录新增字段一律 `#[serde(default)]`（老记录兼容读取）。

use crate::db::schema;
use crate::db::Db;
use crate::error::{map_internal, CoreError};
use serde::{Deserialize, Serialize};

/// WebDAV 默认上传上限：5 GiB（Q4）。
pub const DEFAULT_WEBDAV_MAX_UPLOAD_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// 服务器监听与协议服务配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// 监听地址，默认所有网卡
    pub bind_addr: String,
    /// 监听端口（主理人定案：8322）
    pub port: u16,
    /// SMB 服务开关（v0.5，gated by V01 POC）
    #[serde(default)]
    pub smb_enabled: bool,
    /// SMB 监听端口（Q5：8445）
    #[serde(default = "default_smb_port")]
    pub smb_port: u16,
    /// SMB 路由："crate" | "system" | "off"（§1.1 降级开关）
    #[serde(default = "default_smb_mode")]
    pub smb_mode: String,
    /// SFTP 服务开关（v0.5）
    #[serde(default)]
    pub sftp_enabled: bool,
    /// SFTP 监听端口（Q5：8323）
    #[serde(default = "default_sftp_port")]
    pub sftp_port: u16,
    /// SFTP 并发会话上限
    #[serde(default = "default_sftp_max_sessions")]
    pub sftp_max_sessions: u32,
    /// WebDAV 上传上限字节（Q4：默认 5 GiB）
    #[serde(default = "default_webdav_max_upload_bytes")]
    pub webdav_max_upload_bytes: u64,
}

fn default_smb_port() -> u16 {
    8445
}
fn default_smb_mode() -> String {
    "crate".to_string()
}
fn default_sftp_port() -> u16 {
    8323
}
fn default_sftp_max_sessions() -> u32 {
    8
}
fn default_webdav_max_upload_bytes() -> u64 {
    DEFAULT_WEBDAV_MAX_UPLOAD_BYTES
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0".to_string(),
            port: 8322,
            smb_enabled: false,
            smb_port: default_smb_port(),
            smb_mode: default_smb_mode(),
            sftp_enabled: false,
            sftp_port: default_sftp_port(),
            sftp_max_sessions: default_sftp_max_sessions(),
            webdav_max_upload_bytes: DEFAULT_WEBDAV_MAX_UPLOAD_BYTES,
        }
    }
}

/// 照片目录配置项（CONFIG "modules" 内嵌列表项）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhotoDirCfg {
    pub id: String,
    /// 绝对路径
    pub path: String,
    pub label: String,
}

/// 模块开关（v0.5：photos 转正可控，media 仍占位）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModulesConfig {
    pub photos: bool,
    pub media: bool,
    /// 显式添加的照片目录（Q2）
    #[serde(default)]
    pub photo_dirs: Vec<PhotoDirCfg>,
    /// 缩略图磁盘缓存配额 MB（Q7：默认 1024）
    #[serde(default = "default_thumb_cache_mb")]
    pub thumb_cache_mb: u32,
}

// 手写 Default：整键缺失时 Config::load 走 unwrap_or_default()，
// 派生 Default 会把 thumb_cache_mb 置 0，绕过 serde 字段级默认 1024。
impl Default for ModulesConfig {
    fn default() -> Self {
        Self {
            photos: false,
            media: false,
            photo_dirs: Vec::new(),
            thumb_cache_mb: default_thumb_cache_mb(),
        }
    }
}

fn default_thumb_cache_mb() -> u32 {
    1024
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

/// 备份模块配置（CONFIG 键 "backup"，v0.5 新增）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupConfig {
    /// 备份模块总开关（默认开启）
    #[serde(default = "default_backup_enabled")]
    pub enabled: bool,
    /// 每任务保留执行记录条数（超出淘汰最旧）
    #[serde(default = "default_max_runs_kept")]
    pub max_runs_kept: u32,
}

fn default_backup_enabled() -> bool {
    true
}
fn default_max_runs_kept() -> u32 {
    50
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            enabled: default_backup_enabled(),
            max_runs_kept: default_max_runs_kept(),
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
    pub backup: BackupConfig,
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
        let backup = db
            .get_json::<BackupConfig>(&schema::CONFIG, schema::KEY_BACKUP)?
            .unwrap_or_default();
        Ok(Self {
            server,
            modules,
            security,
            desktop,
            backup,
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

    /// 持久化备份配置（v0.5）。
    pub fn save_backup(&self, db: &Db) -> Result<(), CoreError> {
        db.put_json(&schema::CONFIG, schema::KEY_BACKUP, &self.backup)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_server_json_deserializes_with_defaults() {
        // v0.1 存库的 "server" JSON 只有 bind_addr/port，v0.5 读取必须回落默认值
        let raw = r#"{"bind_addr":"0.0.0.0","port":8322}"#;
        let cfg: ServerConfig = serde_json::from_str(raw).unwrap();
        assert_eq!(cfg.port, 8322);
        assert!(!cfg.smb_enabled);
        assert_eq!(cfg.smb_port, 8445);
        assert_eq!(cfg.smb_mode, "crate");
        assert!(!cfg.sftp_enabled);
        assert_eq!(cfg.sftp_port, 8323);
        assert_eq!(cfg.sftp_max_sessions, 8);
        assert_eq!(cfg.webdav_max_upload_bytes, DEFAULT_WEBDAV_MAX_UPLOAD_BYTES);
    }

    #[test]
    fn v1_modules_json_deserializes_with_defaults() {
        let raw = r#"{"photos":false,"media":false}"#;
        let cfg: ModulesConfig = serde_json::from_str(raw).unwrap();
        assert!(cfg.photo_dirs.is_empty());
        assert_eq!(cfg.thumb_cache_mb, 1024);
    }

    #[test]
    // 回归：整键缺失时 Config::load 走 unwrap_or_default()，
    // 派生 Default 曾把 thumb_cache_mb 置 0（应为 serde 默认 1024）。
    fn modules_config_whole_key_missing_uses_serde_defaults() {
        let cfg = ModulesConfig::default();
        assert_eq!(cfg.thumb_cache_mb, 1024);
        assert!(!cfg.photos);
        assert!(!cfg.media);
        assert!(cfg.photo_dirs.is_empty());
    }

    #[test]
    fn backup_config_defaults() {
        let cfg = BackupConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.max_runs_kept, 50);
        // 空对象也应回落默认（serde(default) 字段级）
        let from_empty: BackupConfig = serde_json::from_str("{}").unwrap();
        assert!(from_empty.enabled);
        assert_eq!(from_empty.max_runs_kept, 50);
    }
}