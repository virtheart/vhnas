//! 分享管理接口。

use super::api_result::{err, ok, wrap};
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
        Err(Box::new(err(&CoreError::Unauthorized)))
    }
}

/// GET /api/shares
pub async fn list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let shares = state.shares.clone();
    let result = tokio::task::spawn_blocking(move || shares.list())
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result)
}

#[derive(Deserialize)]
pub struct CreateShareBody {
    pub root_id: String,
    pub path: String,
    /// 过期秒数；None = 永久
    pub expires_in: Option<u64>,
    pub password: Option<String>,
}

/// POST /api/shares
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<CreateShareBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let shares = state.shares.clone();
    let result = tokio::task::spawn_blocking(move || {
        shares.create(&b.root_id, &b.path, b.expires_in, b.password.as_deref())
    })
    .await
    .map_err(|e| CoreError::Internal(e.to_string()))
    .and_then(|r| r);
    wrap(result.map(|rec| {
        json!({
            "token": rec.token,
            "url": format!("/s/{}", rec.token),
            "is_dir": rec.is_dir,
            "expires_at": rec.expires_at,
            "has_password": rec.password_hash.is_some(),
        })
    }))
}

/// DELETE /api/shares/{token}
pub async fn revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(token): axum::extract::Path<String>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let shares = state.shares.clone();
    let result = tokio::task::spawn_blocking(move || shares.revoke(&token))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

/// ok 直接复用（分享落地页在 web_share）。
#[allow(unused)]
fn _touch() {
    let _ = ok(json!({}));
}
