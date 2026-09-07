//! SMB 认证桥接（架构 §1.1 auth.rs）。
//!
//! smb-server 0.4 的 NTLMv2 校验在 crate 内部完成（服务端需预注册
//! `UserCreds` = NT hash），不提供认证回调钩子。而 VhNAS 管理员密码以
//! argon2id PHC 串持久化（不可逆）。桥接方案：
//!
//! 1. 启动时从环境变量 `VHNAS_SMB_PASSWORD` 读取待校验明文（不落盘、不进配置）；
//! 2. 用 `AuthService::verify_password`（argon2）校验该明文是否为当前管理员密码；
//! 3. 校验通过才把明文交给 smb-server（其内部只保留 NT hash）注册用户。
//!
//! 已知限制（如实记录）：
//! - SMB 认证失败锁定无法复用 `AuthService.login` 的失败计数（NTLM 挑战
//!   在 crate 内闭环，无回调点）；v0.5 依赖 NTLMv2 挑战-响应机制本身 +
//!   回环/局域网部署假设。锁定义务在 V09 连接管理时评估补挂。
//! - 修改管理员密码后需重启进程（SMB 用户表随进程构建），与 sftp_enabled
//!   开关同一重启语义。

use crate::service::auth::AuthService;
use std::sync::Arc;

/// SMB 认证密码的环境变量名。
pub const SMB_PASSWORD_ENV: &str = "VHNAS_SMB_PASSWORD";

/// 认证桥接结果：已验证的管理员凭据（明文密码仅在内存中短暂存在，
/// smb-server `UserCreds::from_password` 内部预计算 NT hash 后不留存明文）。
pub struct SmbCredentials {
    pub username: String,
    pub password: String,
}

/// 尝试构建 SMB 认证凭据。
///
/// 环境变量未设置 → `Ok(None)`（SMB 可启动但无认证用户，挂载将被拒）；
/// 已设置但 argon2 校验失败 → `Err`（拒绝启动 SMB，防暴力猜测）；
/// 校验通过 → `Ok(Some(creds))`。
///
/// # Errors
/// 环境变量存在但与当前管理员密码不匹配时返回 `CoreError::Unauthorized`。
pub fn resolve_credentials(auth: &Arc<AuthService>) -> Result<Option<SmbCredentials>, crate::error::CoreError> {
    let Some(password) = std::env::var(SMB_PASSWORD_ENV).ok().filter(|p| !p.is_empty()) else {
        tracing::warn!(
            target: "vhnas::smb",
            "未设置 {SMB_PASSWORD_ENV}，SMB 将无可认证用户（mount_smbfs/Finder 挂载会被拒绝）"
        );
        return Ok(None);
    };
    // argon2 校验：CPU 密集。当前仅启动路径调用（非请求热路径），同步执行可接受；
    // main.rs 在 block_on 内调用本函数，不能再用 block_in_place（current_thread
    // 测试 runtime 会 panic），故直接同步执行。
    let ok = verify_admin_password(auth, &password);
    if ok {
        tracing::info!(target: "vhnas::smb", "SMB 认证凭据已通过 argon2 校验并注册（user=admin）");
        Ok(Some(SmbCredentials {
            username: "admin".to_string(),
            password,
        }))
    } else {
        Err(crate::error::CoreError::Unauthorized)
    }
}

/// 用 `AuthService` 的 argon2 逻辑校验 `password` 是否为当前管理员密码。
fn verify_admin_password(auth: &Arc<AuthService>, password: &str) -> bool {
    // login() 会生成会话并做锁定计数——这里只需要纯校验，直接复用
    // `AuthService::login` 的校验分支会污染锁定表；改用 verify_password
    // 对 USERS 表中 admin 记录的 PHC 串比对（与 auth.rs 相同查询路径）。
    let users = match auth.db().iter_u64_table(&crate::db::schema::USERS) {
        Ok(u) => u,
        Err(_) => return false,
    };
    users
        .iter()
        .filter_map(|(_, raw)| serde_json::from_str::<crate::db::schema::UserRecord>(raw).ok())
        .find(|u| u.username == "admin")
        .map(|u| AuthService::verify_password(password, &u.password_hash))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SecurityConfig;
    use crate::db::Db;

    fn test_auth(tag: &str) -> Arc<AuthService> {
        let dir = std::env::temp_dir().join(format!("vhnas_smb_auth_{tag}_{}", std::process::id()));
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

    /// 环境变量是进程级全局：三个测试并行跑会互相污染（set/remove 竞争）。
    /// 用互斥锁 + 串行执行保证隔离。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn env_unset_returns_none() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::remove_var(SMB_PASSWORD_ENV);
        let auth = test_auth("unset");
        assert!(resolve_credentials(&auth).unwrap().is_none());
        std::env::remove_var(SMB_PASSWORD_ENV);
    }

    #[test]
    fn correct_password_accepted() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let auth = test_auth("okpass");
        std::env::set_var(SMB_PASSWORD_ENV, "admin");
        let got = resolve_credentials(&auth).unwrap();
        assert!(got.is_some());
        assert_eq!(got.unwrap().username, "admin");
        std::env::remove_var(SMB_PASSWORD_ENV);
    }

    #[test]
    fn wrong_password_rejected() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let auth = test_auth("badpass");
        std::env::set_var(SMB_PASSWORD_ENV, "definitely-wrong");
        assert!(resolve_credentials(&auth).is_err());
        std::env::remove_var(SMB_PASSWORD_ENV);
    }
}
