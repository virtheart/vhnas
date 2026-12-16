//! 照片模块 API（V05，架构 §1.3 bin 层）。
//!
//! 路由（server.rs 注册；模块未启用时 handler 返回 400 引导开启模块）：
//! - `GET    /api/photos/dirs`          目录列表
//! - `POST   /api/photos/dirs`          添加目录（显式添加，Q2）
//! - `DELETE /api/photos/dirs/{id}`     删除目录（级联删索引）
//! - `POST   /api/photos/dirs/{id}/scan` 手动重扫（全量口径）
//! - `GET    /api/photos/timeline`      时间线视图（游标 50/批 + 月/日分组）
//! - `GET    /api/photos/folder`        目录视图（同口径）
//! - `GET    /api/photos/photo/{id}`    详情（EXIF 全字段）
//! - `GET    /api/photos/photo/{id}/file` 原图（登录态 inline；前端大图/下载用）
//! - `GET    /api/photos/thumb`         缩略图代理（复用 ThumbnailService；HEIC 拒绝）
//! - `POST   /api/photos/share`         分享入口（复用 ShareService）
//!
//! 错误码 5xxx：5001 目录不可达（`PhotoDirUnreachable`，HTTP 422）、
//! 5002 不支持格式（`UnsupportedFormat`，HTTP 415）。

use super::api_result::{err, ok, wrap};
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use vhnas_core::service::ThumbSize;
use vhnas_core::util::conn_registry::now_secs;
use vhnas_core::CoreError;

/// 模块未启用时的统一拒绝。
fn module_disabled() -> Response {
    err(&CoreError::BadRequest(
        "照片模块未启用：请在 设置 → 模块 中开启".into(),
    ))
}

/// 登录态校验 + 模块启用守卫。
fn require(state: &AppState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    if extract_session(state, headers).is_none() {
        return Err(Box::new(err(&CoreError::Unauthorized)));
    }
    let enabled = state
        .config
        .read()
        .map(|c| c.modules.photos)
        .unwrap_or(false);
    if !enabled {
        return Err(Box::new(module_disabled()));
    }
    Ok(())
}

// ---- 目录管理 ----

/// GET /api/photos/dirs —— 目录列表（含扫描状态）。
pub async fn list_dirs(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    wrap(state.photos.list_dirs().map(|dirs| json!({ "dirs": dirs })))
}

#[derive(Deserialize)]
pub struct AddDirBody {
    /// 绝对路径
    pub path: String,
    #[serde(default)]
    pub label: String,
}

/// POST /api/photos/dirs —— 添加照片目录（Q2：显式添加；不进存储根列表）。
pub async fn add_dir(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<AddDirBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let label = if body.label.trim().is_empty() {
        Path::new(&body.path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "照片目录".to_string())
    } else {
        body.label.trim().to_string()
    };
    wrap(
        state
            .photos
            .add_dir(&body.path, &label)
            .map(|d| json!(d)),
    )
}

/// DELETE /api/photos/dirs/{id} —— 删除目录（级联删索引行）。
pub async fn remove_dir(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(dir_id): axum::extract::Path<String>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    wrap(state.photos.remove_dir(&dir_id).map(|_| json!({"ok": true})))
}

/// POST /api/photos/dirs/{id}/scan —— 手动重扫（全量口径，后台执行）。
pub async fn rescan_dir(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(dir_id): axum::extract::Path<String>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    wrap(state
        .photos
        .rescan_dir(&dir_id)
        .map(|_| json!({"ok": true, "note": "扫描已开始（后台执行）"})))
}

// ---- 时间线 / 目录视图 ----

#[derive(Deserialize)]
pub struct PageQuery {
    /// 游标："taken_at:photo_id"（上一批末条）；缺省 = 从最新开始
    #[serde(default)]
    pub cursor: Option<String>,
    /// 目录视图：dir_id
    #[serde(default)]
    pub dir_id: Option<String>,
}

/// 游标字符串 → 复合键。
fn parse_cursor(raw: &Option<String>) -> Result<Option<(u64, u64)>, CoreError> {
    match raw {
        None => Ok(None),
        Some(s) if s.is_empty() => Ok(None),
        Some(s) => {
            let (a, b) = s
                .split_once(':')
                .ok_or_else(|| CoreError::BadRequest(format!("游标格式非法：{s}")))?;
            let taken_at = a
                .parse::<u64>()
                .map_err(|_| CoreError::BadRequest(format!("游标 taken_at 非法：{a}")))?;
            let photo_id = b
                .parse::<u64>()
                .map_err(|_| CoreError::BadRequest(format!("游标 photo_id 非法：{b}")))?;
            Ok(Some((taken_at, photo_id)))
        }
    }
}

/// GET /api/photos/timeline —— 时间线视图（月/日分组，游标分页）。
pub async fn timeline(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let cursor = match parse_cursor(&q.cursor) {
        Ok(c) => c,
        Err(e) => return err(&e),
    };
    wrap(state.photos.timeline.page(cursor).map(|p| json!(p)))
}

/// GET /api/photos/folder —— 目录视图（需 dir_id）。
pub async fn folder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let Some(dir_id) = q.dir_id.clone().filter(|s| !s.is_empty()) else {
        return err(&CoreError::BadRequest("缺少 dir_id 参数".into()));
    };
    // 目录存在性校验（404）
    if state.photos.index.get_dir(&dir_id).ok().flatten().is_none() {
        return err(&CoreError::NotFound);
    }
    let cursor = match parse_cursor(&q.cursor) {
        Ok(c) => c,
        Err(e) => return err(&e),
    };
    wrap(state
        .photos
        .timeline
        .folder_page(&dir_id, cursor)
        .map(|p| json!(p)))
}

// ---- 详情 ----

/// GET /api/photos/photo/{id} —— 详情（EXIF 全字段 + 绝对路径供分享校验）。
pub async fn photo_detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(photo_id): axum::extract::Path<u64>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let photo = match state.photos.photo_detail(photo_id) {
        Ok(p) => p,
        Err(e) => return err(&e),
    };
    // 目录可能已被删除（级联删索引后不会命中；防御性兜底）
    let Some(dir) = state.photos.index.get_dir(&photo.dir_id).ok().flatten() else {
        return err(&CoreError::NotFound);
    };
    let abs = Path::new(&dir.path).join(&photo.rel_path);
    wrap(Ok(json!({
        "photo": photo,
        "dir_label": dir.label,
        "abs_path": abs.to_string_lossy(),
    })))
}

// ---- 原图端点 ----

/// GET /api/photos/photo/{id}/file —— 原图（登录态 + 模块守卫，inline 展示）。
///
/// 与分享 `/s/{token}/download`（公开、attachment）语义区分：本端点要求
/// 会话，供前端详情层大图与「下载原图」按钮使用；整文件读入（照片级
/// 大小有限，与缩略图代理同口径；Range 流式属文件管理职责）。
pub async fn photo_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(photo_id): axum::extract::Path<u64>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let photo = match state.photos.photo_detail(photo_id) {
        Ok(p) => p,
        Err(e) => return err(&e),
    };
    let Some(dir) = state.photos.index.get_dir(&photo.dir_id).ok().flatten() else {
        return err(&CoreError::NotFound);
    };
    let abs = Path::new(&dir.path).join(&photo.rel_path);
    match tokio::fs::read(&abs).await {
        Ok(bytes) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("image/jpeg"),
            );
            if let Ok(hv) = header::HeaderValue::from_str(&format!(
                "inline; filename=\"{}\"",
                photo.file_name.replace('"', "")
            )) {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
            }
            resp
        }
        // 文件被外部移除：404（增量扫描会清理索引行）
        Err(_) => err(&CoreError::NotFound),
    }
}

// ---- 缩略图代理 ----

#[derive(Deserialize)]
pub struct PhotoThumbQuery {
    pub photo_id: u64,
    /// t256（默认）/ t64
    #[serde(default = "default_size")]
    pub size: String,
}

fn default_size() -> String {
    "t256".to_string()
}

/// GET /api/photos/thumb —— 缩略图代理（复用 ThumbnailService 基础服务）。
///
/// HEIC/HEIF 拒绝（5002 UnsupportedFormat；v0.5 只索引不缩略）。
pub async fn thumb(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PhotoThumbQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let photo = match state.photos.photo_detail(q.photo_id) {
        Ok(p) => p,
        Err(e) => return err(&e),
    };
    if photo.heic {
        return err(&CoreError::UnsupportedFormat(
            "HEIC/HEIF 仅索引，v0.5 不生成缩略图".into(),
        ));
    }
    let Some(dir) = state.photos.index.get_dir(&photo.dir_id).ok().flatten() else {
        return err(&CoreError::NotFound);
    };
    let abs = Path::new(&dir.path).join(&photo.rel_path);
    if !abs.is_file() {
        // 文件被外部移除：返回 404（增量扫描会自动清理索引行）
        return err(&CoreError::NotFound);
    }
    let size = match q.size.as_str() {
        "t64" => ThumbSize::T64,
        _ => ThumbSize::T256,
    };
    let thumbs = Arc::clone(&state.thumbs);
    let hit = tokio::task::spawn_blocking(move || thumbs.lookup(&abs, size))
        .await
        .unwrap_or(None);

    let bytes = match hit {
        Some(b) => b,
        None => {
            let thumbs2 = Arc::clone(&state.thumbs);
            let gen_abs = {
                // 重新拼路径（lookup 借用结束）
                Path::new(&dir.path).join(&photo.rel_path)
            };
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
            if let Some(abs_other) = state
                .photos
                .index
                .get_dir(&photo.dir_id)
                .ok()
                .flatten()
                .map(|d| Path::new(&d.path).join(&photo.rel_path))
            {
                state.thumbs.request(abs_other, other);
            }
            match outcome {
                Some(b) => b,
                None => {
                    return err(&CoreError::UnsupportedFormat(
                        "图像解码失败（格式不支持或文件损坏）".into(),
                    ));
                }
            }
        }
    };

    let mut resp = bytes.into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("image/jpeg"),
    );
    // 缩略图 1 小时浏览器缓存（缓存文件名含 mtime+size 指纹，内容变化自动失效）
    if let Ok(hv) = header::HeaderValue::from_str("private, max-age=3600") {
        resp.headers_mut().insert(header::CACHE_CONTROL, hv);
    }
    resp
}

// ---- 分享入口 ----

#[derive(Deserialize)]
pub struct ShareBody {
    pub photo_id: u64,
    /// 提取码（可选；非空即启用）
    #[serde(default)]
    pub password: Option<String>,
    /// 有效期秒数；None = 永久
    #[serde(default)]
    pub expires_in_secs: Option<u64>,
}

/// POST /api/photos/share —— 为单张照片创建分享（复用 ShareService）。
///
/// 照片目录不是存储根： ShareService.create 以 root_id 为锚，这里把照片
/// 所在照片目录注册为一次性锚点不可行——改为直接落 SHARES 表？不：
/// ShareRecord.root_id 语义为存储根 id。**方案**：分享记录复用照片目录
/// 绝对路径的父存储根不可靠，v0.5 简化为「照片必须位于某存储根覆盖范围内
/// 才可分享」，否则返回 5001 语义化拒绝（前端引导把目录同时添加为存储根）。
pub async fn share(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<ShareBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let photo = match state.photos.photo_detail(body.photo_id) {
        Ok(p) => p,
        Err(e) => return err(&e),
    };
    let Some(dir) = state.photos.index.get_dir(&photo.dir_id).ok().flatten() else {
        return err(&CoreError::NotFound);
    };
    let abs = Path::new(&dir.path).join(&photo.rel_path);

    // 在存储根列表中找覆盖该照片的根（canonicalize 防符号链接差异）
    let abs_canon = abs
        .canonicalize()
        .map_err(|e| CoreError::PhotoDirUnreachable(format!("{}：{e}", abs.display())))
        .and_then(|c| {
            let root = state
                .storage
                .roots()
                .into_iter()
                .find(|r| Path::new(&r.path).canonicalize().is_ok_and(|rc| c.starts_with(rc)));
            root.map(|r| (c, r))
                .ok_or_else(|| {
                    CoreError::PhotoDirUnreachable(
                        "照片不在任何存储根覆盖范围内，无法分享（可将该目录同时添加为存储根）"
                            .into(),
                    )
                })
        });
    let (abs_canon, root) = match abs_canon {
        Ok(v) => v,
        Err(e) => return err(&e),
    };
    let root_canon = match Path::new(&root.path).canonicalize() {
        Ok(c) => c,
        Err(e) => return err(&CoreError::PhotoDirUnreachable(e.to_string())),
    };
    let rel = abs_canon
        .strip_prefix(&root_canon)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| photo.rel_path.clone());

    match state.shares.create(
        &root.id,
        &rel,
        body.expires_in_secs,
        body.password.as_deref(),
    ) {
        Ok(rec) => ok(json!({
            "token": rec.token,
            "url": format!("/s/{}", rec.token),
            "expires_at": rec.expires_at,
            "created_at": now_secs(),
        })),
        Err(e) => err(&e),
    }
}

/// 500 响应辅助（模板化，供扩展）。
#[allow(dead_code)]
fn internal(msg: &str) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, msg.to_string()).into_response()
}
