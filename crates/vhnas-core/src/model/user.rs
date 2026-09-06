//! 用户记录与角色。

use serde::{Deserialize, Serialize};

/// 用户角色，serde 序列化为 "admin" / "user"。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Admin,
    User,
}

impl Role {
    /// 字符串形式。
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::User => "user",
        }
    }
}

/// 用户记录（USERS 表，值 = JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: u64,
    /// v0.1 固定 "admin"
    pub username: String,
    /// argon2 PHC 字符串
    pub password_hash: String,
    pub role: Role,
    /// 创建时间（Unix 秒）
    pub created_at: u64,
}
