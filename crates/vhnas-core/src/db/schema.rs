//! 全部 redb 表定义、CONFIG 键常量与记录结构体。

use serde::{Deserialize, Serialize};

/// META 表：内部元数据（schema_version 等）。
pub const META: redb::TableDefinition<'static, &'static str, &'static str> =
    redb::TableDefinition::new("META");
/// CONFIG 表：整存整取的配置 JSON。
pub const CONFIG: redb::TableDefinition<'static, &'static str, &'static str> =
    redb::TableDefinition::new("CONFIG");
/// USERS 表：v0.1 仅 1 行管理员，表结构按多用户设计。
pub const USERS: redb::TableDefinition<'static, u64, &'static str> =
    redb::TableDefinition::new("USERS");
/// SHARES 表：分享记录，键为 token。
pub const SHARES: redb::TableDefinition<'static, &'static str, &'static str> =
    redb::TableDefinition::new("SHARES");
/// RECYCLE 表：回收站元数据（文件本体在 data_dir/trash/）。
pub const RECYCLE: redb::TableDefinition<'static, u64, &'static str> =
    redb::TableDefinition::new("RECYCLE");
/// PHOTO_DIRS 表：显式添加的照片目录（v0.5 schema v2）。
pub const PHOTO_DIRS: redb::TableDefinition<'static, &'static str, &'static str> =
    redb::TableDefinition::new("PHOTO_DIRS");
/// PHOTOS 表：照片主索引，键为 photo_id 自增（META photo_seq）。
pub const PHOTOS: redb::TableDefinition<'static, u64, &'static str> =
    redb::TableDefinition::new("PHOTOS");
/// PHOTOS_TAKEN 表：时间线索引，键 (taken_at, photo_id)，值恒空串。
/// 逆序 range scan 即时间线（taken_at 无 EXIF 回落 mtime）。
pub const PHOTOS_TAKEN: redb::TableDefinition<'static, (u64, u64), &'static str> =
    redb::TableDefinition::new("PHOTOS_TAKEN");
/// BACKUP_TASKS 表：备份任务定义，键为 task_id。
pub const BACKUP_TASKS: redb::TableDefinition<'static, &'static str, &'static str> =
    redb::TableDefinition::new("BACKUP_TASKS");
/// BACKUP_RUNS 表：备份执行记录，键 (task_id, run_id)；前缀 range scan = 单任务历史。
pub const BACKUP_RUNS: redb::TableDefinition<'static, (&'static str, u64), &'static str> =
    redb::TableDefinition::new("BACKUP_RUNS");

/// CONFIG 表键：服务器配置。
pub const KEY_SERVER: &str = "server";
/// CONFIG 表键：模块开关。
pub const KEY_MODULES: &str = "modules";
/// CONFIG 表键：安全策略。
pub const KEY_SECURITY: &str = "security";
/// CONFIG 表键：桌面偏好（增补决议 #1）。
pub const KEY_DESKTOP: &str = "desktop";
/// CONFIG 表键：存储根目录列表。
pub const KEY_STORAGE_ROOTS: &str = "storage_roots";
/// CONFIG 表键：备份配置（v0.5 schema v2）。
pub const KEY_BACKUP: &str = "backup";
/// META 表键：schema 版本号。
pub const KEY_SCHEMA_VERSION: &str = "schema_version";
/// META 表键：回收站自增 ID。
pub const KEY_RECYCLE_SEQ: &str = "recycle_seq";
/// META 表键：照片自增 ID（v0.5）。
pub const KEY_PHOTO_SEQ: &str = "photo_seq";
/// META 表键：备份执行记录自增 ID（v0.5）。
pub const KEY_BACKUP_RUN_SEQ: &str = "backup_run_seq";
/// META 表键：初始化向导已完成标记（v0.5）。
pub const KEY_WIZARD_DONE: &str = "wizard_done";
/// META 表键：管理员是否仍为默认密码（v0.5）。
pub const KEY_DEFAULT_PASSWORD: &str = "default_password";

/// 用户角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// 管理员
    Admin,
    /// 普通用户（v1.0 启用）
    User,
}

/// 用户记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: u64,
    pub username: String,
    /// argon2 PHC 字符串
    pub password_hash: String,
    pub role: Role,
    /// Unix 秒
    pub created_at: u64,
}

/// 分享记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareRecord {
    /// 8 位 url-safe 随机串
    pub token: String,
    /// 所属存储根
    pub root_id: String,
    /// 相对存储根的路径（/ 分隔）
    pub rel_path: String,
    pub is_dir: bool,
    /// 提取码 argon2 哈希；None = 免码
    pub password_hash: Option<String>,
    /// 过期时间 Unix 秒；None = 永久
    pub expires_at: Option<u64>,
    /// Unix 秒
    pub created_at: u64,
}

/// 回收站条目元数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecycleEntry {
    pub id: u64,
    /// 所属存储根
    pub root_id: String,
    /// 原相对路径（恢复用）
    pub orig_rel_path: String,
    /// trash/ 目录内的实际文件名（{uuid}_{name} 防冲突）
    pub trash_name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix 秒
    pub deleted_at: u64,
}

/// 存储根目录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageRoot {
    pub id: String,
    pub label: String,
    /// 绝对路径
    pub path: String,
    pub readonly: bool,
    /// Unix 秒
    pub created_at: u64,
}

/// 照片目录（v0.5 schema v2）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhotoDir {
    pub id: String,
    /// 绝对路径（等价于一个只读存储根的用法，不进 StorageRoot 列表）
    pub path: String,
    pub label: String,
    /// 添加时间 Unix 秒
    pub added_at: u64,
    /// 最近一次扫描完成时间 Unix 秒，0 = 从未扫描
    pub last_scan_at: u64,
    /// 扫描状态：running / done / error
    pub scan_state: String,
    /// 最近一次扫描的文件计数
    pub file_count: u64,
}

/// 照片记录（v0.5 schema v2）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhotoRecord {
    pub id: u64,
    /// 所属照片目录
    pub dir_id: String,
    /// 相对 photo_dir 根、`/` 分隔（共享知识 #8）
    pub rel_path: String,
    pub file_name: String,
    pub size: u64,
    /// 文件 mtime Unix 秒
    pub mtime: u64,
    /// 拍摄时间 Unix 秒；无 EXIF 回落 mtime
    pub taken_at: u64,
    /// 是否成功读取到 EXIF
    pub has_exif: bool,
    /// 相机型号（EXIF），None = 未知
    pub camera: Option<String>,
    /// 像素宽高（仅读头部，不解码全图）
    pub width: u32,
    pub height: u32,
    /// EXIF 朝向 1-8，None = 未知
    pub orientation: Option<u16>,
    /// GPS (lat, lon)，None = 无
    pub gps: Option<(f64, f64)>,
    /// HEIC/HEIF：v0.5 仅索引不生成缩略图
    pub heic: bool,
}

/// 备份周期（v0.5 schema v2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupPeriod {
    Hourly,
    Daily,
    Weekly,
}

/// 备份任务（v0.5 schema v2，§1.5）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupTask {
    pub id: String,
    pub name: String,
    /// 源目录（外部绝对路径）
    pub source_path: String,
    /// 目标存储根
    pub target_root_id: String,
    /// 目标相对路径，默认 "backups/<task_id>"
    pub target_rel: String,
    pub period: BackupPeriod,
    /// 执行锚点（如 Daily@02:00 → "02:00"；Hourly → 分钟数 "00"）
    pub anchor: String,
    pub enabled: bool,
    /// 最近一次执行 run_id，0 = 从未执行
    pub last_run_id: u64,
}

/// 备份执行状态（v0.5 schema v2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupRunStatus {
    Running,
    Success,
    Failed,
    Cancelled,
}

/// 备份执行记录（v0.5 schema v2，§1.5）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRun {
    pub task_id: String,
    pub run_id: u64,
    /// 开始时间 Unix 秒
    pub started_at: u64,
    /// 结束时间 Unix 秒，0 = 进行中
    pub finished_at: u64,
    pub status: BackupRunStatus,
    pub files_copied: u64,
    pub bytes_copied: u64,
    /// 失败摘要（单文件失败累计），None = 无错误
    pub error: Option<String>,
}
