//! 分享记录模型。

use serde::{Deserialize, Serialize};

/// 文件分享（SHARES 表，token 为主键）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareRecord {
    /// 8 位 url-safe 随机串
    pub token: String,
    /// 受限资源：存储根
    pub root_id: uuid::Uuid,
    /// 受限资源：相对路径
    pub rel_path: String,
    pub is_dir: bool,
    /// 提取码（argon2 PHC），None = 免码
    pub password_hash: Option<String>,
    /// 过期时间（Unix 秒），None = 永久
    pub expires_at: Option<u64>,
    pub created_at: u64,
}

impl ShareRecord {
    /// 是否已过期（now 为 Unix 秒）。
    #[must_use]
    pub fn expired(&self, now: u64) -> bool {
        self.expires_at.is_some_and(|e| now >= e)
    }
}
