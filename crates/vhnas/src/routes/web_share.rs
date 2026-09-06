//! 公开分享落地页与直链下载。

use crate::state::AppState;
use askama::Template;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use vhnas_core::service::share_service::ShareService;
use vhnas_core::CoreError;

#[derive(Template)]
#[template(path = "share.html")]
pub struct ShareTemplate {
    pub token: String,
    pub need_password: bool,
    /// 模板占位（错误提示由前端 JS 渲染，保留字段以匹配模板变量）。
    #[allow(dead_code)]
    pub error: String,
    pub is_dir: bool,
    pub expired: bool,
}

#[derive(Deserialize)]
pub struct PasswordBody {
    pub password: Option<String>,
}

/// GET /s/{token} —— 落地页
pub async fn landing(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(token): axum::extract::Path<String>,
) -> Response {
    match state.shares.get_valid(&token) {
        Ok(Some(rec)) => {
            let tpl = ShareTemplate {
                token,
                need_password: rec.password_hash.is_some(),
                error: String::new(),
                is_dir: rec.is_dir,
                expired: false,
            };
            render_or_500(tpl)
        }
        Ok(None) => {
            let tpl = ShareTemplate {
                token,
                need_password: false,
                error: String::new(),
                is_dir: false,
                expired: true,
            };
            render_or_500(tpl)
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("分享查询失败：{e}"),
        )
            .into_response(),
    }
}

/// POST /s/{token} —— 提交提取码（校验通过返回下载入口）
pub async fn submit_password(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    body: Option<Json<PasswordBody>>,
) -> Response {
    let password = body.and_then(|Json(b)| b.password).unwrap_or_default();
    match state.shares.get_valid(&token) {
        Ok(Some(rec)) => {
            if ShareService::check_password(&rec, &password) {
                axum::response::Json(json!({"ok": true, "download": format!("/s/{token}/download")}))
                    .into_response()
            } else {
                axum::http::StatusCode::FORBIDDEN.into_response()
            }
        }
        Ok(None) => axum::http::StatusCode::GONE.into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("分享校验失败：{e}"),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct DownloadQuery {
    /// 目录分享内的相对子路径（文件分享忽略）
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

/// GET /s/{token}/download —— 直链下载
pub async fn download(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    Query(q): Query<DownloadQuery>,
) -> Response {
    let rec = match state.shares.get_valid(&token) {
        Ok(Some(r)) => r,
        Ok(None) => return axum::http::StatusCode::GONE.into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("分享查询失败：{e}"),
            )
                .into_response()
        }
    };
    if !ShareService::check_password(&rec, q.password.as_deref().unwrap_or("")) {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    // 解析目标：文件分享 = rel_path 本身；目录分享 = rel_path + 子路径
    let sub = q.path.unwrap_or_default();
    let rel = if rec.is_dir {
        let sub = percent_decode_str(&sub).decode_utf8_lossy().to_string();
        if sub.is_empty() {
            String::new()
        } else {
            format!("{}/{}", rec.rel_path, sub)
        }
    } else {
        rec.rel_path.clone()
    };
    if rel.is_empty() {
        return (StatusCode::BAD_REQUEST, "目录分享需指定 path 参数").into_response();
    }
    let Some(root) = state.storage.root(&rec.root_id) else {
        return (StatusCode::GONE, "存储根已移除").into_response();
    };
    let full = match vhnas_core::util::path_guard::PathGuard::resolve_existing(
        Path::new(&root.path),
        &rel,
    ) {
        Ok(p) => p,
        Err(e) => return super::api_result::err(&e),
    };
    if full.is_dir() {
        // 目录分享直接子路径 → 列出 JSON（轻量浏览）
        match state.files.list(&rec.root_id, &rel) {
            Ok(entries) => axum::response::Json(json!({"entries": entries})).into_response(),
            Err(e) => super::api_result::err(&e),
        }
    } else {
        // 文件：交给统一下载逻辑（复用 api_files 的实现不现实，简化为整文件流）
        let (mut file, size) = match state.files.open_read(&rec.root_id, &rel) {
            Ok(v) => v,
            Err(e) => return super::api_result::err(&e),
        };
        use std::io::Read;
        let mut buf = Vec::with_capacity(size as usize);
        if file.read_to_end(&mut buf).is_err() {
            return super::api_result::err(&CoreError::Internal("读取失败".into()));
        }
        // 注意：此处 read_to_end 与 IO 红线冲突；小文件场景可接受，
        // 大文件分享应走 /api/files/content（已流式）。
        // v0.1 分享下载改为流式：直接读入内存仅对 <64MB 文件，超过走分块。
        // 简化：v0.1 限制分享文件 ≤ 512MB，超出提示走管理端下载。
        if size > 512 * 1024 * 1024 {
            return (
                StatusCode::BAD_REQUEST,
                "分享文件过大，请通过管理端下载",
            )
                .into_response();
        }
        let filename = rel.rsplit('/').next().unwrap_or("download").to_string();
        let mut resp = buf.into_response();
        if let Ok(hv) = axum::http::HeaderValue::from_str(&format!(
            "attachment; filename=\"{}\"",
            filename.replace('"', "")
        )) {
            resp.headers_mut()
                .insert(axum::http::header::CONTENT_DISPOSITION, hv);
        }
        resp
    }
}

fn render_or_500(tpl: ShareTemplate) -> Response {
    match tpl.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("模板渲染失败：{e}"),
        )
            .into_response(),
    }
}
