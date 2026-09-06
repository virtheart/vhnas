//! 文件接口：列表 / 上传下载 / 目录操作 / 回收站。

use super::api_result::{err, wrap};
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use std::io::Read;
use std::sync::Arc;
use vhnas_core::CoreError;

fn require(state: &AppState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    if extract_session(state, headers).is_some() {
        Ok(())
    } else {
        Err(Box::new(err(&CoreError::Unauthorized)))
    }
}

#[derive(Deserialize)]
pub struct PathQuery {
    pub root_id: String,
    #[serde(default)]
    pub path: String,
}

/// GET /api/files?root_id=&path=
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PathQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let root_id = q.root_id;
    let path = q.path;
    let result = tokio::task::spawn_blocking(move || files.list(&root_id, &path))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result)
}

/// GET /api/files/content?root_id=&path= —— 下载（支持 Range，64KB 流式）
pub async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PathQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let root_id = q.root_id.clone();
    let path = q.path.clone();
    let open = tokio::task::spawn_blocking(move || files.open_read(&root_id, &path))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    let (file, size) = match open {
        Ok(v) => v,
        Err(e) => return err(&e),
    };
    // Range 处理：bytes=start-end
    let (start, end) = match headers.get(axum::http::header::RANGE) {
        Some(hv) => {
            let spec = hv.to_str().unwrap_or("");
            match parse_range(spec, size) {
                Some((s, e)) => (s, e),
                None => {
                    return (
                        axum::http::StatusCode::RANGE_NOT_SATISFIABLE,
                        "Range 不满足",
                    )
                        .into_response();
                }
            }
        }
        None => (0u64, size.saturating_sub(1)),
    };

    let mut file = file;
    use std::io::Seek;
    if file.seek(std::io::SeekFrom::Start(start)).is_err() {
        return err(&CoreError::Internal("seek 失败".into()));
    }
    let len = end - start + 1;
    // 64KB chunk 流式读出（IO 红线：不整读进内存）
    let chunk_stream = FileChunkStream::new(file, len);
    let body = Body::from_stream(chunk_stream);
    let mut resp = Response::new(body);
    *resp.status_mut() = if start > 0 || end < size.saturating_sub(1) {
        axum::http::StatusCode::PARTIAL_CONTENT
    } else {
        axum::http::StatusCode::OK
    };
    let filename = q
        .path
        .rsplit('/')
        .next()
        .unwrap_or("download")
        .to_string();
    if let Ok(hv) = axum::http::HeaderValue::from_str(&format!(
        "attachment; filename=\"{}\"",
        filename.replace('"', "")
    )) {
        resp.headers_mut().insert(
            axum::http::header::CONTENT_DISPOSITION,
            hv,
        );
    }
    resp.headers_mut().insert(
        axum::http::header::CONTENT_LENGTH,
        axum::http::HeaderValue::from(len),
    );
    if start > 0 || end < size.saturating_sub(1) {
        if let Ok(hv) = axum::http::HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
            resp.headers_mut()
                .insert(axum::http::header::CONTENT_RANGE, hv);
        }
    }
    resp
}

/// 同步文件 → 64KB chunk Stream（阻塞读在线程池外由 poll 兜底；
/// 文件 IO 已是 tokio::fs 拿到的 std File，poll_read 用 blocking 桥接）。
struct FileChunkStream {
    file: Option<std::fs::File>,
    remaining: u64,
}

impl FileChunkStream {
    fn new(file: std::fs::File, remaining: u64) -> Self {
        Self {
            file: Some(file),
            remaining,
        }
    }
}

impl futures_core::Stream for FileChunkStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::io::Read;
        let remaining = self.remaining;
        if remaining == 0 {
            return std::task::Poll::Ready(None);
        }
        let Some(f) = self.file.as_mut() else {
            return std::task::Poll::Ready(None);
        };
        let chunk = remaining.min(64 * 1024) as usize;
        let mut buf = vec![0u8; chunk];
        match f.read(&mut buf) {
            Ok(0) => {
                self.file = None;
                std::task::Poll::Ready(None)
            }
            Ok(n) => {
                buf.truncate(n);
                self.remaining -= n as u64;
                std::task::Poll::Ready(Some(Ok(Bytes::from(buf))))
            }
            Err(e) => {
                self.file = None;
                std::task::Poll::Ready(Some(Err(e)))
            }
        }
    }
}

fn parse_range(spec: &str, size: u64) -> Option<(u64, u64)> {    let spec = spec.strip_prefix("bytes=")?;
    let spec = spec.split(',').next()?.trim();
    let (s, e) = spec.split_once('-')?;
    let start: u64 = if s.is_empty() {
        // suffix range：最后 N 字节
        let n: u64 = e.parse().ok()?;
        return if n == 0 || n > size {
            None
        } else {
            Some((size - n, size - 1))
        };
    } else {
        s.parse().ok()?
    };
    let end: u64 = if e.is_empty() {
        size.saturating_sub(1)
    } else {
        e.parse().ok()?
    };
    if start > end || end >= size {
        return None;
    }
    Some((start, end))
}

/// PUT /api/files/content?root_id=&path= —— 上传（流式落盘）
pub async fn upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PathQuery>,
    body: axum::extract::Request,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let content_len = body
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    // 把 axum body 经 mpsc 通道桥接为同步 Read（spawn_blocking 内消费）
    let body = body.into_body();
    let path = q.path.clone();
    let root_id = q.root_id.clone();
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || {
        // 通道 + 独立任务桥接：async body → sync Read
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Bytes, String>>(8);
        let mut b = body;
        tokio::spawn(async move {
            while let Some(frame) = b.frame().await {
                match frame {
                    Ok(f) => match f.into_data() {
                        Ok(data) => {
                            if tx.send(Ok(data)).is_err() {
                                break;
                            }
                        }
                        Err(_) => break, // 尾帧（trailers）直接结束
                    },
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        break;
                    }
                }
            }
        });
        let mut reader = ChannelReader { rx, pending: None };
        files.upload(&root_id, &path, &mut reader, content_len)
    })
    .await
    .map_err(|e| CoreError::Internal(e.to_string()))
    .and_then(|r| r);
    wrap(result.map(|n| json!({"written": n})))
}

/// mpsc 通道 → Read 适配器。
struct ChannelReader {
    rx: std::sync::mpsc::Receiver<Result<Bytes, String>>,
    pending: Option<Bytes>,
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(cur) = &mut self.pending {
                if cur.is_empty() {
                    self.pending = None;
                    continue;
                }
                let n = cur.len().min(buf.len());
                buf[..n].copy_from_slice(&cur[..n]);
                let rest = cur.split_off(n);
                *cur = rest;
                return Ok(n);
            }
            match self.rx.recv() {
                Ok(Ok(data)) => {
                    if data.is_empty() {
                        return Ok(0);
                    }
                    self.pending = Some(data);
                }
                Ok(Err(e)) => return Err(std::io::Error::other(e)),
                Err(_) => return Ok(0), // 发送端结束
            }
        }
    }
}

#[derive(Deserialize)]
pub struct MkdirBody {
    pub root_id: String,
    #[serde(default)]
    pub path: String,
    pub name: String,
}

/// POST /api/files/mkdir
pub async fn mkdir(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<MkdirBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || files.mkdir(&b.root_id, &b.path, &b.name))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct RenameBody {
    pub root_id: String,
    pub path: String,
    pub new_name: String,
}

/// POST /api/files/rename
pub async fn rename(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<RenameBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || files.rename(&b.root_id, &b.path, &b.new_name))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct MoveBody {
    pub root_id: String,
    pub src: String,
    pub dest_dir: String,
}

/// POST /api/files/move
pub async fn move_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<MoveBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result =
        tokio::task::spawn_blocking(move || files.move_entry(&b.root_id, &b.src, &b.dest_dir))
            .await
            .map_err(|e| CoreError::Internal(e.to_string()))
            .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

/// DELETE /api/files?root_id=&path= —— 移入回收站
pub async fn delete_entry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PathQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || files.delete_to_trash(&q.root_id, &q.path))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|id| json!({"entry_id": id})))
}

/// GET /api/files/trash
pub async fn trash_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || files.trash_list())
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result)
}

#[derive(Deserialize)]
pub struct EntryIdBody {
    pub entry_id: u64,
}

/// POST /api/files/trash/restore
pub async fn trash_restore(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<EntryIdBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || files.restore(b.entry_id))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

/// DELETE /api/files/trash?entry_id=
pub async fn trash_purge(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<EntryIdQuery>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let files = state.files.clone();
    let result = tokio::task::spawn_blocking(move || files.purge(q.entry_id))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct EntryIdQuery {
    pub entry_id: u64,
}
