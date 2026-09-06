//! 缩略图接口（V03）：`GET /api/thumbs?root_id=&path=&size=t256|t64`。
//!
//! 命中路径零解码：`ThumbnailService::lookup` 反推缓存文件名直接回包；
//! 未命中则同步生成（`process`，spawn_blocking），并向后台队列预填另一档尺寸。

use super::api_result::err;
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use std::sync::Arc;
use vhnas_core::service::ThumbSize;
use vhnas_core::util::path_guard::PathGuard;
use vhnas_core::CoreError;

fn require(state: &AppState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    if extract_session(state, headers).is_some() {
        Ok(())
    } else {
        Err(Box::new(super::api_result::err(&CoreError::Unauthorized)))
    }
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    pub root_id: String,
    #[serde(default)]
    pub path: String,
    /// t256（默认）/ t64
    #[serde(default = "default_size")]
    pub size: String,
}

fn default_size() -> String {
    "t256".to_string()
}

/// GET /api/thumbs —— 返回 JPEG 缩略图（命中零解码；未命中同步生成）。
pub async fn get_thumb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ThumbQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let size = match q.size.as_str() {
        "t64" => ThumbSize::T64,
        _ => ThumbSize::T256,
    };
    // 路径安全：PathGuard 校验 rel path，再解析到存储根内的绝对路径
    let rel = match PathGuard::normalize(&q.path) {
        Ok(r) => r,
        Err(e) => return err(&e),
    };
    let Some(root) = state.storage.root(&q.root_id) else {
        return err(&CoreError::NotFound);
    };
    let abs = match PathGuard::resolve_existing(std::path::Path::new(&root.path), &rel) {
        Ok(p) => p,
        Err(e) => return err(&e),
    };

    let thumbs = state.thumbs.clone();
    let lookup_abs = abs.clone();
    let lookup_size = size;
    let hit = tokio::task::spawn_blocking(move || thumbs.lookup(&lookup_abs, lookup_size))
        .await
        .unwrap_or(None);

    let bytes = match hit {
        Some(b) => b,
        None => {
            // 未命中：同步生成请求档；同时为另一档预填后台请求
            let thumbs2 = state.thumbs.clone();
            let gen_abs = abs.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                thumbs2.process(&vhnas_core::service::thumbnail::ThumbRequest {
                    abs_path: gen_abs,
                    size,
                })
            })
            .await
            .ok()
            .and_then(|o| o.bytes);
            // 预填另一档
            let other = match size {
                ThumbSize::T256 => ThumbSize::T64,
                ThumbSize::T64 => ThumbSize::T256,
            };
            state.thumbs.request(abs, other);
            match outcome {
                Some(b) => b,
                None => {
                    return (
                        StatusCode::NOT_FOUND,
                        "not an image or unsupported format",
                    )
                        .into_response();
                }
            }
        }
    };

    let mut resp = bytes.into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, axum::http::HeaderValue::from_static("image/jpeg"));
    // 缩略图 1 小时浏览器缓存（文件名已含 mtime+size 指纹，内容变化自动失效）
    if let Ok(hv) = header::HeaderValue::from_str("private, max-age=3600") {
        resp.headers_mut().insert(header::CACHE_CONTROL, hv);
    }
    resp
}

/// GET /api/thumbs/status —— 缓存用量（系统状态页展示）。
pub async fn cache_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let quota_mb = state
        .config
        .read()
        .map(|c| c.modules.thumb_cache_mb)
        .unwrap_or(1024);
    super::api_result::wrap(Ok(serde_json::json!({
        "used_bytes": state.thumbs.used_bytes(),
        "quota_mb": quota_mb,
    })))
}
