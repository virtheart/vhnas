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
        cfg.save_server(&db)?;
        Ok(json!({"server": cfg.server.clone(), "note": "端口/地址修改需重启进程生效"}))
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
        "note": "照片/影视模块 v0.5+ 提供，当前不可开启"
    })))
}

#[derive(Deserialize)]
pub struct PutModulesBody {
    pub photos: Option<bool>,
    pub media: Option<bool>,
}

/// PUT /api/settings/modules —— v0.1 拒绝开启（模块未内置）
pub async fn put_modules(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<PutModulesBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    if b.photos == Some(true) || b.media == Some(true) {
        return super::api_result::err(&CoreError::BadRequest(
            "照片/影视模块将在 v0.5+ 提供，v0.1 无法开启".into(),
        ));
    }wrap(Ok(json!({"ok": true})))
}
