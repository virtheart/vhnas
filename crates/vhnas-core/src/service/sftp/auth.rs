//! SFTP 认证桥接（架构 §1.2 auth.rs）。
//!
//! russh `server::Handler::auth_password` → `AuthService`：
//! - argon2 校验是 CPU 密集操作，放 `spawn_blocking`（不阻塞 reactor）；
//! - 失败复用 `AuthService.login` 的失败计数（达到阈值触发锁定）；
//! - v0.1 仅单管理员 + password 认证（publickey 留 v1.0）。

use crate::error::CoreError;
use crate::service::auth::{AuthService, LoginOutcome};
use std::sync::Arc;

/// 校验 SFTP 登录凭据。
///
/// 成功返回 `Ok(Some(username))`；凭据错误返回 `Ok(None)`（计入失败锁定）；
/// 锁定期返回 `Ok(None)` 且不产生额外计数；DB 故障返回 `Err`。
pub async fn verify_credentials(
    auth: &Arc<AuthService>,
    username: &str,
    password: &str,
) -> Result<Option<String>, CoreError> {
    let auth = auth.clone();
    let user = username.to_string();
    let pass = password.to_string();
    // argon2 阻塞校验 → spawn_blocking
    tokio::task::spawn_blocking(move || auth.login(&user, &pass))
        .await
        .map_err(|e| CoreError::Internal(format!("认证任务 join 失败：{e}")))?
        .map(|outcome| match outcome {
            LoginOutcome::Ok(session) => Some(session.username),
            LoginOutcome::BadCredentials | LoginOutcome::Locked(_) => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SecurityConfig;
    use crate::db::Db;

    fn test_auth(tag: &str) -> Arc<AuthService> {
        let dir = std::env::temp_dir().join(format!("vhnas_sftp_auth_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("t.redb");
        {
            let raw = redb::Database::create(&db_path).unwrap();
            crate::db::migrate::run_migrations(&raw).unwrap();
        }
        let db = Arc::new(Db::open(&db_path).unwrap());
        let auth = Arc::new(AuthService::new(db, SecurityConfig::default()));
        auth.ensure_admin().unwrap();
        auth
    }

    #[tokio::test]
    async fn correct_password_accepted() {
        let auth = test_auth("ok");
        let got = verify_credentials(&auth, "admin", "admin").await.unwrap();
        assert_eq!(got.as_deref(), Some("admin"));
    }

    #[tokio::test]
    async fn wrong_password_rejected_and_counted() {
        let auth = test_auth("lock");
        for _ in 0..auth.security().max_login_failures {
            let got = verify_credentials(&auth, "admin", "bad").await.unwrap();
            assert_eq!(got, None);
        }
        // 达到阈值：即使密码正确也处于锁定期（复用 AuthService 锁定语义）
        let got = verify_credentials(&auth, "admin", "admin").await.unwrap();
        assert_eq!(got, None, "锁定期内正确密码也应被拒绝");
    }

    #[tokio::test]
    async fn unknown_user_rejected() {
        let auth = test_auth("unknown");
        let got = verify_credentials(&auth, "nobody", "x").await.unwrap();
        assert_eq!(got, None);
    }
}
