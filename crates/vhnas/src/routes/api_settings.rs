//! 设置接口：服务器配置 / 模块开关。

use super::api_result::wrap;
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use vhnas_core::CoreError;

fn require(state: &AppState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    if extract_session(state, headers).is_some() {
        Ok(())
    } else {
        Err(Box::new(super::api_result::err(&CoreError::Unauthorized)))
    }
}

/// GET /api/settings/server
pub async fn get_server(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let cfg = state.config.read().unwrap_or_else(|p| p.into_inner()).clone();
    wrap(Ok(json!(cfg.server)))
}

#[derive(Deserialize)]
pub struct PutServerBody {
    pub bind_addr: Option<String>,
    pub port: Option<u16>,
    /// SFTP 开关（V04；重启进程生效——SFTP 随进程启动，不做运行时热切换）
    pub sftp_enabled: Option<bool>,
    /// SFTP 监听端口（默认 8323）
    pub sftp_port: Option<u16>,
    /// SMB 开关（V07；重启进程生效；还需 smb_mode=crate 与 VHNAS_SMB_PASSWORD）
    pub smb_enabled: Option<bool>,
    /// SMB 监听端口（默认 8445）
    pub smb_port: Option<u16>,
    /// SMB 路由（crate|system|off；V07 仅实现 crate 与 off）
    pub smb_mode: Option<String>,
}

/// PUT /api/settings/server（改端口提示需重启生效）
pub async fn put_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<PutServerBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let db = state.db.clone();
    let result = (|| -> Result<serde_json::Value, CoreError> {
        let mut cfg = state.config.write().unwrap_or_else(|p| p.into_inner());
        if let Some(addr) = &b.bind_addr {
            cfg.server.bind_addr = addr.clone();
        }
        if let Some(port) = b.port {
            if port < 1 {
                return Err(CoreError::BadRequest("端口非法".into()));
            }
            cfg.server.port = port;
        }
        if let Some(en) = b.sftp_enabled {
            cfg.server.sftp_enabled = en;
        }
        if let Some(port) = b.sftp_port {
            if port < 1 {
                return Err(CoreError::BadRequest("SFTP 端口非法".into()));
            }
            cfg.server.sftp_port = port;
        }
        if let Some(en) = b.smb_enabled {
            cfg.server.smb_enabled = en;
        }
        if let Some(port) = b.smb_port {
            if port < 1 {
                return Err(CoreError::BadRequest("SMB 端口非法".into()));
            }
            cfg.server.smb_port = port;
        }
        if let Some(mode) = b.smb_mode {
            if !matches!(mode.as_str(), "crate" | "system" | "off") {
                return Err(CoreError::BadRequest("smb_mode 仅支持 crate|system|off".into()));
            }
            cfg.server.smb_mode = mode;
        }
        cfg.save_server(&db)?;
        Ok(json!({"server": cfg.server.clone(), "note": "端口/地址/SFTP 开关修改需重启进程生效"}))
    })();
    wrap(result)
}

/// GET /api/settings/modules
pub async fn get_modules(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let cfg = state.config.read().unwrap_or_else(|p| p.into_inner()).clone();
    wrap(Ok(json!({
        "modules": cfg.modules,
        "note": "照片模块 v0.5 可开启；影视模块 v1.0 提供"
    })))
}

#[derive(Deserialize)]
pub struct PutModulesBody {
    pub photos: Option<bool>,
    pub media: Option<bool>,
}

/// PUT /api/settings/modules —— photos 可开启（V05 转正）；media 仍拒绝。
/// photos 开关热生效（PhotosService::start 幂等；关闭仅停路由守卫，
/// 扫描循环随下次重启收敛——模块开关属低频操作，语义可接受）。
pub async fn put_modules(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<PutModulesBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    if b.media == Some(true) {
        return super::api_result::err(&CoreError::BadRequest(
            "影视模块将在 v1.0 提供".into(),
        ));
    }
    if let Some(photos) = b.photos {
        let db = state.db.clone();
        let result = (|| -> Result<(), CoreError> {
            let mut cfg = state.config.write().unwrap_or_else(|p| p.into_inner());
            cfg.modules.photos = photos;
            cfg.save_modules(&db)?;
            Ok(())
        })();
        if let Err(e) = result {
            return super::api_result::err(&e);
        }
        if photos {
            let svc = Arc::clone(&state.photos);
            tokio::spawn(async move { svc.start().await });
        }
    }
    wrap(Ok(json!({"ok": true})))
}

/// GET /api/settings/security —— 读取安全策略（v0.5 §1.7）
pub async fn get_security(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    // 热生效值以 AuthService 内 RwLock 为准
    wrap(Ok(json!(state.auth.security())))
}

#[derive(Deserialize)]
pub struct PutSecurityBody {
    pub session_timeout_secs: Option<u64>,
    pub max_login_failures: Option<u32>,
    pub lockout_secs: Option<u64>,
}

/// PUT /api/settings/security —— 更新安全策略，立即热生效（RwLock），并持久化。
pub async fn put_security(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<PutSecurityBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let result = (|| -> Result<serde_json::Value, CoreError> {
        // 校验（参数段 2xxx）
        if let Some(t) = b.session_timeout_secs {
            if !(60..=30 * 24 * 3600).contains(&t) {
                return Err(CoreError::BadRequest(
                    "会话超时应介于 60 秒 ~ 30 天".into(),
                ));
            }
        }
        if let Some(n) = b.max_login_failures {
            if !(1..=100).contains(&n) {
                return Err(CoreError::BadRequest("登录失败阈值应介于 1 ~ 100".into()));
            }
        }
        if let Some(l) = b.lockout_secs {
            if !(10..=24 * 3600).contains(&l) {
                return Err(CoreError::BadRequest("锁定时长应介于 10 秒 ~ 24 小时".into()));
            }
        }
        // 部分更新：仅覆盖提供的字段
        let mut cfg = state.auth.security();
        if let Some(t) = b.session_timeout_secs {
            cfg.session_timeout_secs = t;
        }
        if let Some(n) = b.max_login_failures {
            cfg.max_login_failures = n;
        }
        if let Some(l) = b.lockout_secs {
            cfg.lockout_secs = l;
        }
        // 先热生效，再持久化（DB 失败仅告警，内存值仍为最新——语义：热生效优先）
        state.auth.update_security(cfg.clone());
        let mut full = state.config.write().unwrap_or_else(|p| p.into_inner());
        full.security = cfg.clone();
        full.save_security(&state.db)?;
        Ok(json!(cfg))
    })();
    wrap(result)
}
