//! 存储接口：根目录管理 / 磁盘 / 用量。

use super::api_result::wrap;
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::{Query, State};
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

/// GET /api/storage/roots
pub async fn list_roots(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let roots = state.storage.roots();
    wrap(Ok(json!(roots)))
}

#[derive(Deserialize)]
pub struct AddRootBody {
    pub path: String,
    #[serde(default)]
    pub label: String,
}

/// POST /api/storage/roots
pub async fn add_root(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<AddRootBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let storage = state.storage.clone();
    let result = tokio::task::spawn_blocking(move || storage.add_root(&b.path, &b.label))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result)
}

/// DELETE /api/storage/roots/{id}
pub async fn remove_root(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let storage = state.storage.clone();
    let result = tokio::task::spawn_blocking(move || storage.remove_root(&id))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

/// GET /api/storage/disks
pub async fn disks(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    wrap(Ok(json!(vhnas_core::service::StorageService::disks())))
}

#[derive(Deserialize)]
pub struct UsageQuery {
    pub root_id: String,
    #[serde(default)]
    pub path: String,
}

/// GET /api/storage/usage?root_id=&path=
pub async fn usage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<UsageQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let storage = state.storage.clone();
    let result = tokio::task::spawn_blocking(move || storage.usage(&q.root_id, &q.path))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result)
}
