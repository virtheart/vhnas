//! 内存态会话模型（不落盘）。

use uuid::Uuid;

/// 会话条目。
#[derive(Debug, Clone)]
pub struct Session {
    /// 同时作为 Cookie 值与 Bearer token
    pub token: Uuid,
    pub user_id: u64,
    pub username: String,
    /// Unix 秒
    pub created_at: u64,
    /// Unix 秒；滑动续期（访问刷新至 now + timeout）
    pub expires_at: u64,
}

/// 会话存储上限（防内存增长）。
pub const MAX_SESSIONS: usize = 64;
