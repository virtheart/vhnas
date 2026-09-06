//! Web 管理页面路由 + rust-embed 静态资源。

use crate::state::AppState;
use askama::Template;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use rust_embed::RustEmbed;
use std::sync::Arc;

/// 内嵌静态资源（compression feature：gzip 内嵌）。
#[derive(RustEmbed)]
#[folder = "src/web/static/"]
pub struct StaticFiles;

/// 登录页模板。
#[derive(Template)]
#[template(path = "login.html")]
pub struct LoginTemplate {
    /// 模板占位（当前登录页无错误提示逻辑，保留以匹配模板变量）。
    #[allow(dead_code)]
    pub error: String,
}

/// 桌面（Web-OS 外壳）模板。
#[derive(Template)]
#[template(path = "desktop.html")]
pub struct DesktopTemplate {
    pub username: String,
}

/// GET / → 桌面或登录页
pub async fn index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if crate::middleware::auth::extract_session(&state, &headers).is_some() {
        let username = crate::middleware::auth::extract_session(&state, &headers)
            .map(|s| s.username)
            .unwrap_or_default();
        let tpl = DesktopTemplate { username };
        match tpl.render() {
            Ok(html) => Html(html).into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("模板渲染失败：{e}"),
            )
                .into_response(),
        }
    } else {
        let tpl = LoginTemplate {
            error: String::new(),
        };
        match tpl.render() {
            Ok(html) => Html(html).into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("模板渲染失败：{e}"),
            )
                .into_response(),
        }
    }
}

/// 静态资源 handler：/static/{file}
pub async fn static_file(
    axum::extract::Path(file): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    match StaticFiles::get(&file) {
        Some(content) => {
            // ETag 协商
            let etag = format!("\"{}\"", hex_short(content.metadata.sha256_hash()));
            if let Some(inm) = headers.get(axum::http::header::IF_NONE_MATCH) {
                if inm.to_str().unwrap_or("") == etag {
                    return StatusCode::NOT_MODIFIED.into_response();
                }
            }
            let mime = mime_of(&file);
            let mut resp = content.data.into_response();
            if let Ok(hv) = axum::http::HeaderValue::from_str(mime) {
                resp.headers_mut().insert(axum::http::header::CONTENT_TYPE, hv);
            }
            if let Ok(hv) = axum::http::HeaderValue::from_str(&etag) {
                resp.headers_mut().insert(axum::http::header::ETAG, hv);
            }
            resp
        }
        None => not_found().await,
    }
}

fn hex_short(hash: [u8; 32]) -> String {
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("html") => "text/html; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        _ => "application/octet-stream",
    }
}

/// 404。
pub async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

/// 页面路由表。
///
/// # Errors
/// 不产生错误。
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::get;
    axum::Router::new()
        .route("/", get(index))
        .route("/static/{*file}", get(static_file))
}
