//! SFTP SSH 会话层（架构 §1.2 session.rs）。
//!
//! - `SessionContext`：全局共享（db/auth/storage/conns/并发上限/ssh config）；
//! - `accept_loop`：TCP accept + 并发闸门 + 每连接 `run_stream`；
//! - `SshSession`：russh `server::Handler`——认证桥接、sftp subsystem 分发、
//!   ConnRegistry 登记（IP/协议/开始时间/用户名）与断开清理；
//! - 拒绝 shell/exec/pty/端口转发等一切非 sftp 请求（NAS 文件服务最小面）。

use super::auth;
use super::fs_bridge::FsBridge;
use crate::db::Db;
use crate::service::auth::AuthService;
use crate::service::storage_service::StorageService;
use crate::util::conn_registry::{now_secs, ConnEntry, ConnRegistry, Protocol};
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};

/// 每连接共享上下文（由 `SftpService` 构建，accept_loop 传给 handler）。
pub struct SessionContext {
    pub db: Arc<Db>,
    pub auth: Arc<AuthService>,
    pub storage: Arc<StorageService>,
    pub conns: Arc<ConnRegistry>,
    /// 并发 SSH 会话上限（`ServerConfig.sftp_max_sessions`，默认 8）。
    pub max_sessions: u32,
    /// russh server 配置（含 hostkey），accept loop 逐连接克隆引用。
    pub ssh_config: Arc<russh::server::Config>,
}

/// 运行句柄：accept loop 任务 + shutdown 通知（stop 用）。
pub struct RunningServer {
    pub shutdown: Arc<tokio::sync::Notify>,
    pub task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// TCP accept 主循环：并发闸门 → spawn 每连接任务。
///
/// 闸门满员时连接在 accept 后等待许可（TCP 队列兜底），不拒绝服务。
pub async fn accept_loop(
    listener: tokio::net::TcpListener,
    ctx: Arc<SessionContext>,
    shutdown: Arc<tokio::sync::Notify>,
) {
    let gate = Arc::new(Semaphore::new(ctx.max_sessions as usize));
    loop {
        tokio::select! {
            _ = shutdown.notified() => {
                tracing::info!(target: "vhnas::sftp", "SFTP accept loop 收到停止信号");
                return;
            }
            accepted = listener.accept() => {
                let Ok((socket, peer)) = accepted else {
                    tracing::warn!(target: "vhnas::sftp", "SFTP accept 失败，退出循环");
                    return;
                };
                let ctx = ctx.clone();
                let gate = gate.clone();
                tokio::spawn(async move {
                    // 并发上限：等待许可（超过 max_sessions 的连接排队等待）
                    if let Ok(permit) = gate.acquire_owned().await {
                        let handler = SshSession::new(ctx.clone(), peer.ip().to_string());
                        let result = russh::server::run_stream(
                            ctx.ssh_config.clone(),
                            socket,
                            handler,
                        )
                        .await;
                        // 连接结束（正常断开或错误）：等待 Future 完成即回收许可
                        if let Ok(running) = result {
                            let _ = running.await;
                        }
                        drop(permit);
                    }
                });
            }
        }
    }
}

/// SSH 连接级 handler（一连接一实例）。
pub struct SshSession {
    ctx: Arc<SessionContext>,
    /// 对端 IP（ConnRegistry 登记）。
    peer_ip: String,
    /// 认证成功后的 ConnRegistry id（断开时注销）。
    conn_id: Mutex<Option<u64>>,
    /// 认证用户名（label 显示 + FsBridge 日志用）。
    username: Mutex<Option<String>>,
    /// `channel_open_session` 暂存的会话通道（subsystem_request 时取回）。
    pending_channel: Option<russh::Channel<russh::server::Msg>>,
}

impl SshSession {
    /// 构建连接 handler。
    pub fn new(ctx: Arc<SessionContext>, peer_ip: String) -> Self {
        Self {
            ctx,
            peer_ip,
            conn_id: Mutex::new(None),
            username: Mutex::new(None),
            pending_channel: None,
        }
    }
}

impl russh::server::Handler for SshSession {
    type Error = crate::error::CoreError;

    /// 密码认证：桥接 AuthService（spawn_blocking argon2 + 失败锁定复用）。
    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        match auth::verify_credentials(&self.ctx.auth, user, password).await? {
            Some(username) => {
                // 认证成功即登记连接（协议=SFTP；label=用户名）
                let conn_id = self.ctx.conns.register(ConnEntry {
                    protocol: Protocol::Sftp,
                    peer_ip: self.peer_ip.clone(),
                    connected_at: now_secs(),
                    label: username.clone(),
                });
                *self.conn_id.lock().await = Some(conn_id);
                *self.username.lock().await = Some(username.clone());
                tracing::info!(
                    target: "vhnas::sftp",
                    "SFTP 认证成功 user={username} ip={}", self.peer_ip
                );
                Ok(russh::server::Auth::Accept)
            }
            None => {
                tracing::info!(
                    target: "vhnas::sftp",
                    "SFTP 认证失败 user={user} ip={}", self.peer_ip
                );
                Ok(russh::server::Auth::reject())
            }
        }
    }

    /// v0.1 仅密码认证（publickey 留 v1.0）。
    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: &russh::keys::PublicKey,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(russh::server::Auth::UnsupportedMethod)
    }

    /// 认证探测（none）：直接拒绝。
    async fn auth_none(&mut self, _user: &str) -> Result<russh::server::Auth, Self::Error> {
        Ok(russh::server::Auth::reject())
    }

    /// 会话通道开启：接受（sftp subsystem 在此通道上跑）。
    async fn channel_open_session(
        &mut self,
        channel: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        // 通道暂存，等待 subsystem_request 取用（同一连接可有多个会话通道，
        // 覆盖前先关旧通道语义可接受：v0.1 每连接一个 sftp 会话）
        self.pending_channel = Some(channel);
        Ok(())
    }

    /// subsystem 请求：仅接受 "sftp"，通道流转给 russh-sftp server + FsBridge。
    async fn subsystem_request(
        &mut self,
        channel_id: russh::ChannelId,
        name: &str,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            session.channel_failure(channel_id)?;
            return Ok(());
        }
        // 取回 channel_open_session 时暂存的通道
        let Some(channel) = self.pending_channel.take() else {
            session.channel_failure(channel_id)?;
            return Ok(());
        };
        let username = self.username.lock().await.clone().unwrap_or_default();
        let conn_id = *self.conn_id.lock().await;
        let bridge = FsBridge::new(
            self.ctx.storage.clone(),
            self.ctx.conns.clone(),
            conn_id,
            username,
        );
        session.channel_success(channel_id)?;
        // SFTP 子系统跑在该通道上，直至客户端关闭通道
        russh_sftp::server::run(channel.into_stream(), bridge).await;
        Ok(())
    }

    /// 拒绝 shell（NAS 文件服务最小面：无交互 shell）。
    async fn shell_request(
        &mut self,
        channel: russh::ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    /// 拒绝 exec（rsync over sftp 走 SFTP 子系统，不依赖服务端 exec；
    /// 传统 scp 协议需要 exec——v0.5 验收口径为 sftp 客户端 + rsync over sftp）。
    async fn exec_request(
        &mut self,
        channel: russh::ChannelId,
        _data: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    /// 拒绝 PTY 分配。
    async fn pty_request(
        &mut self,
        channel: russh::ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

}

impl Drop for SshSession {
    /// 连接结束（run_stream 返回后 handler 被 drop）：注销 ConnRegistry。
    ///
    /// russh 0.63 的 Handler 无 `disconnected` 回调，用 Drop 兜底；
    /// SFTP 子系统提前结束时由 FsBridge::drop 先行注销。
    fn drop(&mut self) {
        if let Some(id) = self
            .conn_id
            .try_lock()
            .ok()
            .and_then(|mut g| g.take())
        {
            self.ctx.conns.unregister(id);
        }
    }
}
