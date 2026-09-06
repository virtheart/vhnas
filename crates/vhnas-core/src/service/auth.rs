//! 认证服务：argon2 校验、内存态会话、登录锁定。

use crate::config::SecurityConfig;
use crate::db::{schema, Db};
use crate::error::CoreError;
use crate::model::session::{Session, MAX_SESSIONS};
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// 当前 Unix 秒。
pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 登录结果。
pub enum LoginOutcome {
    /// 成功，返回新会话
    Ok(Box<Session>),
    /// 用户名或密码错误
    BadCredentials,
    /// 因连续失败被锁定（剩余秒数）
    Locked(u64),
}

/// 登录失败追踪条目。
#[derive(Debug, Default, Clone)]
struct FailTrack {
    count: u32,
    /// 锁定截止时间（Unix 秒），0 = 未锁定
    locked_until: u64,
}

/// 认证服务。
pub struct AuthService {
    db: std::sync::Arc<Db>,
    security: SecurityConfig,
    /// 内存态会话表
    sessions: Mutex<HashMap<Uuid, Session>>,
    /// 登录失败追踪（按用户名）
    failures: Mutex<HashMap<String, FailTrack>>,
}

impl AuthService {
    /// 构建认证服务。
    #[must_use]
    pub fn new(db: std::sync::Arc<Db>, security: SecurityConfig) -> Self {
        Self {
            db,
            security,
            sessions: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// 哈希密码（argon2id，随机盐）。
    ///
    /// # Errors
    /// 盐生成或哈希计算失败时返回 Internal。
    pub fn hash_password(password: &str) -> Result<String, CoreError> {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| CoreError::Internal(format!("密码哈希失败：{e}")))
    }

    /// 校验密码（常量时间比较，阻塞调用方——bin 层应在 spawn_blocking 中调用）。
    #[must_use]
    pub fn verify_password(password: &str, phc: &str) -> bool {
        PasswordHash::new(phc)
            .map(|parsed| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok()
            })
            .unwrap_or(false)
    }

    /// 确保管理员账户存在：不存在则创建 admin/admin 并告警。
    ///
    /// # Errors
    /// DB 操作失败时返回错误。
    pub fn ensure_admin(&self) -> Result<(), CoreError> {
        let users = self.db.iter_u64_table(&schema::USERS)?;
        if !users.is_empty() {
            return Ok(());
        }
        let hash = Self::hash_password("admin")?;
        let user = schema::UserRecord {
            id: 1,
            username: "admin".to_string(),
            password_hash: hash,
            role: schema::Role::Admin,
            created_at: now_secs(),
        };
        self.db.put_json_u64(&schema::USERS, 1, &user)?;
        tracing::warn!(
            target: "vhnas::auth",
            "已创建默认管理员 admin，初始密码为 admin，请立即通过系统设置修改！"
        );
        Ok(())
    }

    /// 修改当前用户密码。
    ///
    /// # Errors
    /// 旧密码错误返回 Unauthorized；DB 失败返回对应错误。
    pub fn change_password(&self, user_id: u64, old: &str, new: &str) -> Result<(), CoreError> {
        if new.len() < 6 {
            return Err(CoreError::BadRequest("新密码至少 6 位".into()));
        }
        let user: schema::UserRecord = self
            .db
            .get_json_u64(&schema::USERS, user_id)?
            .ok_or(CoreError::NotFound)?;
        if !Self::verify_password(old, &user.password_hash) {
            return Err(CoreError::Unauthorized);
        }
        let updated = schema::UserRecord {
            password_hash: Self::hash_password(new)?,
            ..user
        };
        self.db.put_json_u64(&schema::USERS, user_id, &updated)?;
        // 密码变更后吊销该用户全部会话
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        sessions.retain(|_, s| s.user_id != user_id);
        Ok(())
    }

    /// 登录：验证凭据 → 生成会话。
    ///
    /// # Errors
    /// DB 失败时返回错误；凭据/锁定问题走 `LoginOutcome`。
    pub fn login(&self, username: &str, password: &str) -> Result<LoginOutcome, CoreError> {
        // 锁定检查
        {
            let failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ft) = failures.get(username) {
                let now = now_secs();
                if ft.locked_until > now {
                    return Ok(LoginOutcome::Locked(ft.locked_until - now));
                }
            }
        }
        // 查用户（v0.1 固定单管理员；按用户名匹配首条）
        let users = self.db.iter_u64_table(&schema::USERS)?;
        let user = users
            .iter()
            .filter_map(|(_, raw)| serde_json::from_str::<schema::UserRecord>(raw).ok())
            .find(|u| u.username == username);
        let Some(user) = user else {
            self.record_failure(username);
            return Ok(LoginOutcome::BadCredentials);
        };
        if !Self::verify_password(password, &user.password_hash) {
            self.record_failure(username);
            return Ok(LoginOutcome::BadCredentials);
        }
        // 登录成功清空失败计数
        self.failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(username);
        let session = self.create_session(user.id, &user.username);
        Ok(LoginOutcome::Ok(Box::new(session)))
    }

    /// 按 token 取会话（滑动续期）。
    #[must_use]
    pub fn get_session(&self, token: &Uuid) -> Option<Session> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_secs();
        // 先清理过期
        sessions.retain(|_, s| s.expires_at > now);
        let s = sessions.get_mut(token)?;
        if s.expires_at <= now {
            return None;
        }
        s.expires_at = now + self.security.session_timeout_secs;
        Some(s.clone())
    }

    /// 登出：销毁会话。
    pub fn logout(&self, token: &Uuid) {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(token);
    }

    /// 清理后台调用：每 5 分钟清理过期会话。
    pub fn sweep_expired(&self) {
        let now = now_secs();
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, s| s.expires_at > now);
    }

    /// 当前活跃会话数。
    #[must_use]
    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    fn create_session(&self, user_id: u64, username: &str) -> Session {
        let mut sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        // 超限淘汰最旧 last_seen（这里用 expires_at 最早者）
        if sessions.len() >= MAX_SESSIONS {
            if let Some(oldest_key) = sessions
                .iter()
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(k, _)| *k)
            {
                sessions.remove(&oldest_key);
            }
        }
        let now = now_secs();
        let session = Session {
            token: Uuid::new_v4(),
            user_id,
            username: username.to_string(),
            created_at: now,
            expires_at: now + self.security.session_timeout_secs,
        };
        sessions.insert(session.token, session.clone());
        session
    }

    fn record_failure(&self, username: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        let ft = failures.entry(username.to_string()).or_default();
        ft.count += 1;
        if ft.count >= self.security.max_login_failures {
            ft.locked_until = now_secs() + self.security.lockout_secs;
            ft.count = 0;
            tracing::warn!(target: "vhnas::auth", username, "登录失败次数过多，已临时锁定");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify_roundtrip() {
        let h = AuthService::hash_password("secret123").unwrap();
        assert!(AuthService::verify_password("secret123", &h));
        assert!(!AuthService::verify_password("wrong", &h));
    }

    #[test]
    fn admin_bootstrap_and_login_lockout() {
        let dir = std::env::temp_dir().join(format!("vhnas_auth_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        // 先建库跑迁移，再包 Db（run_migrations 幂等）
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = std::sync::Arc::new(Db::open(&db_path).unwrap());
        let auth = AuthService::new(
            db,
            SecurityConfig {
                max_login_failures: 2,
                ..SecurityConfig::default()
            },
        );
        auth.ensure_admin().unwrap();

        // 错误密码 ×2 → 第 2 次失败后计数达阈值，第 3 次起锁定
        assert!(matches!(
            auth.login("admin", "bad").unwrap(),
            LoginOutcome::BadCredentials
        ));
        assert!(matches!(
            auth.login("admin", "bad").unwrap(),
            LoginOutcome::BadCredentials
        ));
        // 已达 max_login_failures=2，后续登录（无论密码对错）→ Locked
        assert!(matches!(
            auth.login("admin", "bad").unwrap(),
            LoginOutcome::Locked(_)
        ));

        // 正确密码但处于锁定期 → 仍然 Locked
        assert!(matches!(
            auth.login("admin", "admin").unwrap(),
            LoginOutcome::Locked(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_success_and_session_sliding() {
        let dir = std::env::temp_dir().join(format!("vhnas_auth2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t2.redb");
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = std::sync::Arc::new(Db::open(&db_path).unwrap());
        let auth = AuthService::new(db, SecurityConfig::default());
        auth.ensure_admin().unwrap();

        let outcome = auth.login("admin", "admin").unwrap();
        let LoginOutcome::Ok(session) = outcome else {
            panic!("期望登录成功");
        };
        assert_eq!(session.username, "admin");
        let got = auth.get_session(&session.token).expect("会话应存在");
        assert_eq!(got.user_id, 1);
        auth.logout(&session.token);
        assert!(auth.get_session(&session.token).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
