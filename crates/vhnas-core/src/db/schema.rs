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
/// META 表键：schema 版本号。
pub const KEY_SCHEMA_VERSION: &str = "schema_version";
/// META 表键：回收站自增 ID。
pub const KEY_RECYCLE_SEQ: &str = "recycle_seq";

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
