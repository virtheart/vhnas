//! SFTP 服务（架构 §1.2，feature `sftp`）。
//!
//! 职责分层：
//! - `mod.rs`（本文件）：`SftpService`——russh server 装配、hostkey 加载、监听端口启停；
//! - `auth.rs`：russh `server::Handler` 的认证桥接（argon2 校验复用 `AuthService`）；
//! - `session.rs`：SSH 会话（subsystem 分发 + 并发上限 + ConnRegistry 登记 + 强断）；
//! - `fs_bridge.rs`：SFTP 虚拟根文件系统桥（虚拟 `/` 下每个子目录 = 一个存储根 label）。

pub mod auth;
pub mod fs_bridge;
pub mod hostkey;
pub mod session;

use crate::config::ServerConfig;
use crate::db::Db;
use crate::error::CoreError;
use crate::service::auth::AuthService;
use crate::service::storage_service::StorageService;
use crate::util::conn_registry::ConnRegistry;
use std::sync::Arc;
use tokio::sync::Mutex;

/// SFTP 服务：持有 russh 运行所需的全部共享状态，负责启停与优雅关闭。
pub struct SftpService {
    /// 数据目录（hostkey 存放处）。
    data_dir: std::path::PathBuf,
    db: Arc<Db>,
    auth: Arc<AuthService>,
    storage: Arc<StorageService>,
    conns: Arc<ConnRegistry>,
    /// 运行句柄（stop 时广播 shutdown 并等待 accept loop 退出）。
    running: Mutex<Option<session::RunningServer>>,
    /// 当前生效端口（start 后可查）。
    bound_port: Mutex<Option<u16>>,
}

impl SftpService {
    /// 构建服务（不启动监听；`start` 由 main.rs 在 tokio 上下文内调用）。
    pub fn new(
        data_dir: std::path::PathBuf,
        db: Arc<Db>,
        auth: Arc<AuthService>,
        storage: Arc<StorageService>,
        conns: Arc<ConnRegistry>,
    ) -> Self {
        Self {
            data_dir,
            db,
            auth,
            storage,
            conns,
            running: Mutex::new(None),
            bound_port: Mutex::new(None),
        }
    }

    /// 当前监听端口（未启动为 None）。
    #[must_use]
    pub async fn bound_port(&self) -> Option<u16> {
        *self.bound_port.lock().await
    }

    /// 是否已在监听。
    #[must_use]
    pub async fn is_running(&self) -> bool {
        self.running.lock().await.is_some()
    }

    /// 启动 SFTP 监听。
    ///
    /// hostkey 首启生成（Ed25519，`<data_dir>/hostkey_ed25519`）；并发上限用
    /// `ServerConfig.sftp_max_sessions`；每个 TCP 连接由 `session::SshSession`
    /// 处理（认证 → sftp subsystem → `fs_bridge::FsBridge`）。
    ///
    /// # Errors
    /// hostkey 加载/生成失败、端口绑定失败时返回错误。
    pub async fn start(&self, cfg: &ServerConfig) -> Result<u16, CoreError> {
        let mut running = self.running.lock().await;
        if running.is_some() {
            return Ok(self.bound_port.lock().await.unwrap_or(cfg.sftp_port));
        }
        // hostkey：首启生成，后续加载（指纹输出到日志）
        let hostkey = hostkey::load_or_generate(&self.data_dir)?;

        let config = Arc::new(russh::server::Config {
            auth_rejection_time: std::time::Duration::from_millis(300),
            auth_rejection_time_initial: Some(std::time::Duration::from_millis(100)),
            keys: vec![hostkey],
            inactivity_timeout: Some(std::time::Duration::from_secs(600)),
            keepalive_interval: Some(std::time::Duration::from_secs(60)),
            keepalive_max: 3,
            // 与 fs_bridge 的 64KB chunk 上限对齐（SSH 单包预算）
            maximum_packet_size: 65535,
            ..russh::server::Config::default()
        });

        let ctx = Arc::new(session::SessionContext {
            db: self.db.clone(),
            auth: self.auth.clone(),
            storage: self.storage.clone(),
            conns: self.conns.clone(),
            max_sessions: cfg.sftp_max_sessions,
            ssh_config: config,
        });

        let addr = std::net::SocketAddr::from(([0, 0, 0, 0], cfg.sftp_port));
        let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| {
            CoreError::Internal(format!("SFTP 端口 {} 绑定失败：{e}", cfg.sftp_port))
        })?;
        let port = listener
            .local_addr()
            .map_err(|e| CoreError::Internal(format!("SFTP local_addr 失败：{e}")))?
            .port();

        tracing::info!(
            target: "vhnas::sftp",
            "SFTP 服务已启动，监听 0.0.0.0:{port}（并发上限 {}）",
            cfg.sftp_max_sessions
        );

        // accept loop：每连接经并发闸门后交给 run_stream（SSH 握手 + 认证 + 通道分发）。
        // stop 通过 Notify 唤醒 select 分支退出循环（listener 随 task 结束释放）。
        let shutdown = Arc::new(tokio::sync::Notify::new());
        let accept_ctx = ctx.clone();
        let accept_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            session::accept_loop(listener, accept_ctx, accept_shutdown).await;
        });
        *running = Some(session::RunningServer {
            shutdown,
            task: Mutex::new(Some(task)),
        });
        *self.bound_port.lock().await = Some(port);
        Ok(port)
    }

    /// 停止服务：通知 accept loop 退出并等待其结束（存量连接由 inactivity/keepalive 自然收敛；
    /// 逐连接强断能力在 V09 连接管理落地）。
    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        if let Some(h) = running.take() {
            h.shutdown.notify_waiters();
            if let Ok(mut task) = h.task.try_lock() {
                if let Some(t) = task.take() {
                    let _ = t.await;
                }
            }
            tracing::info!(target: "vhnas::sftp", "SFTP 服务已停止");
        }
        *self.bound_port.lock().await = None;
    }
}
