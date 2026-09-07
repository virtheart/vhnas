//! SMB 服务（架构 §1.1，feature `smb`，gated by V01 POC go）。
//!
//! 职责分层：
//! - `mod.rs`（本文件）：`SmbService`——smb-server 装配（每个存储根一个
//!   共享，share name = root label）、监听启停、优雅关闭；
//! - `backend.rs`：`VhNasFsBackend`——`ShareBackend` 实现（PathGuard +
//!   64KB chunk 流式 + 句柄级 ConnRegistry 登记）；
//! - `auth.rs`：认证桥接——env 明文经 argon2 校验后注册为 smb-server 用户
//!   （crate 无认证回调钩子，方案与限制见模块文档）。
//!
//! smb_mode（ServerConfig.smb_mode）：`"crate"` = 本服务（当前实现）；
//! `"off"` = 关闭；`"system"` = 系统共享引导（V07 no-go 分支备料，暂未实现）。

pub mod auth;
pub mod backend;

use crate::config::ServerConfig;
use crate::error::CoreError;
use crate::service::auth::AuthService;
use crate::service::storage_service::StorageService;
use crate::util::conn_registry::ConnRegistry;
use smb_server::{Access, Share, SmbServer};
use std::sync::Arc;
use tokio::sync::Mutex;

/// SMB 服务：持有 smb-server 运行所需全部共享状态，负责启停。
pub struct SmbService {
    auth: Arc<AuthService>,
    storage: Arc<StorageService>,
    conns: Arc<ConnRegistry>,
    /// 运行句柄（stop 时触发优雅关闭并等待 accept loop 退出）。
    running: Mutex<Option<RunningServer>>,
    /// 当前生效端口（start 后可查）。
    bound_port: Mutex<Option<u16>>,
}

struct RunningServer {
    shutdown: smb_server::ShutdownHandle,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl SmbService {
    /// 构建服务（不启动监听；`start` 由 main.rs 在 tokio 上下文内调用）。
    pub fn new(
        auth: Arc<AuthService>,
        storage: Arc<StorageService>,
        conns: Arc<ConnRegistry>,
    ) -> Self {
        Self {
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

    /// 启动 SMB 监听（端口来自 `ServerConfig.smb_port`，默认 8445）。
    ///
    /// 共享布局：每个存储根一个共享（share name = root label）；后端
    /// `VhNasFsBackend` 透传根只读标志。认证用户：admin（auth.rs 桥接）。
    ///
    /// # Errors
    /// 凭据校验失败、无存储根、端口绑定失败时返回错误。
    pub async fn start(&self, cfg: &ServerConfig) -> Result<u16, CoreError> {
        let mut running = self.running.lock().await;
        if running.is_some() {
            return Ok(self.bound_port.lock().await.unwrap_or(cfg.smb_port));
        }

        // 认证桥接：env 明文 → argon2 校验 → 注册（见 auth.rs 模块文档）
        let Some(creds) = auth::resolve_credentials(&self.auth)? else {
            return Err(CoreError::Internal(format!(
                "SMB 无法启动：未设置 {}（认证凭据缺失）",
                auth::SMB_PASSWORD_ENV
            )));
        };

        let roots = self.storage.roots();
        if roots.is_empty() {
            return Err(CoreError::Internal(
                "SMB 无法启动：尚无存储根（请先在管理端添加）".to_string(),
            ));
        }

        let mut builder = SmbServer::builder()
            .listen(std::net::SocketAddr::from(([0, 0, 0, 0], cfg.smb_port)))
            .user(&creds.username, &creds.password)
            .netbios_name("VHNAS");

        for root in &roots {
            let backend = backend::VhNasFsBackend::new(
                &root.path,
                root.label.clone(),
                root.readonly,
                Some(self.conns.clone()),
            )
            .map_err(|e| CoreError::Internal(format!("SMB 共享 {} 构建失败：{e}", root.label)))?;
            let access = if root.readonly {
                Access::Read
            } else {
                Access::ReadWrite
            };
            let share = Share::new(root.label.clone(), backend)
                .user(&creds.username, access);
            builder = builder.share(share);
            tracing::info!(
                target: "vhnas::smb",
                "SMB 共享已挂载：/{label} → {path}（{mode}）",
                label = root.label,
                path = root.path,
                mode = if root.readonly { "只读" } else { "可写" },
            );
        }

        // 传输块上限 1MiB（crate 默认；VhNAS 侧 Handle 内部再钳 64KB chunk）
        let server = builder
            .max_read_size(1024 * 1024)
            .max_write_size(1024 * 1024)
            .build()
            .map_err(|e| CoreError::Internal(format!("SMB server 构建失败：{e}")))?;

        // bind 先行拿实际端口（端口 0 时自愈；smb_port 非法时在此报错）
        let addr = server
            .bind()
            .await
            .map_err(|e| CoreError::Internal(format!("SMB 端口 {} 绑定失败：{e}", cfg.smb_port)))?
            .port();

        tracing::info!(
            target: "vhnas::smb",
            "SMB 服务已启动，监听 0.0.0.0:{addr}（{} 个共享，认证用户 {}）",
            roots.len(),
            creds.username
        );

        let shutdown = server.shutdown_handle();
        let task = tokio::spawn(async move {
            if let Err(e) = server.serve().await {
                tracing::error!(target: "vhnas::smb", "SMB accept loop 退出：{e}");
            }
        });
        *running = Some(RunningServer {
            shutdown,
            task: Mutex::new(Some(task)),
        });
        *self.bound_port.lock().await = Some(addr);
        Ok(addr)
    }

    /// 停止服务：优雅关闭（accept loop 退出，存量会话自然收敛）。
    pub async fn stop(&self) {
        let mut running = self.running.lock().await;
        if let Some(h) = running.take() {
            h.shutdown.shutdown();
            if let Ok(mut task) = h.task.try_lock() {
                if let Some(t) = task.take() {
                    let _ = t.await;
                }
            }
            tracing::info!(target: "vhnas::smb", "SMB 服务已停止");
        }
        *self.bound_port.lock().await = None;
    }
}
