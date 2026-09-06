//! 桌面偏好与壁纸接口（增补决议 #1）。

use super::api_result::{err, wrap};
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use bytes::Bytes;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use vhnas_core::CoreError;

/// 壁纸大小上限 10MB。
const WALLPAPER_MAX: u64 = 10 * 1024 * 1024;

fn require(state: &AppState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    if extract_session(state, headers).is_some() {
        Ok(())
    } else {
        Err(Box::new(err(&CoreError::Unauthorized)))
    }
}

/// GET /api/desktop/prefs
pub async fn get_prefs(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let cfg = state.config.read().unwrap_or_else(|p| p.into_inner()).clone();
    wrap(Ok(json!(cfg.desktop)))
}

#[derive(Deserialize)]
pub struct PutPrefsBody {
    pub wallpaper_path: Option<String>,
    pub dock_order: Option<Vec<String>>,
    pub theme: Option<String>,
    pub dock_autohide: Option<bool>,
}

/// PUT /api/desktop/prefs
pub async fn put_prefs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(b): Json<PutPrefsBody>,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let db = state.db.clone();
    let result = (|| -> Result<serde_json::Value, CoreError> {
        let mut cfg = state.config.write().unwrap_or_else(|p| p.into_inner());
        if let Some(w) = &b.wallpaper_path {
            // None（字符串空）= 恢复内置渐变
            cfg.desktop.wallpaper_path = if w.is_empty() {
                None
            } else {
                // 只允许纯文件名（防路径注入）
                let name = w.rsplit('/').next().unwrap_or_default();
                if name.is_empty() || name.starts_with('.') {
                    return Err(CoreError::BadRequest("壁纸文件名非法".into()));
                }
                Some(name.to_string())
            };
        }
        if let Some(order) = &b.dock_order {
            cfg.desktop.dock_order = order.clone();
        }
        if let Some(theme) = &b.theme {
            vhnas_core::Config::valid_theme(theme)?;
            cfg.desktop.theme = theme.clone();
        }
        if let Some(hide) = b.dock_autohide {
            cfg.desktop.dock_autohide = hide;
        }
        cfg.save_desktop(&db)?;
        Ok(json!(cfg.desktop.clone()))
    })();
    wrap(result)
}

/// GET /api/desktop/wallpaper —— 无自定义壁纸时 404（前端回落 CSS 渐变）
pub async fn get_wallpaper(State(state): State<Arc<AppState>>, _h: HeaderMap) -> Response {
    let name = state
        .config
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .desktop
        .wallpaper_path
        .clone();
    let Some(name) = name else {
        return err(&CoreError::NotFound);
    };
    let path = wallpaper_dir(state.clone()).join(&name);
    match tokio::fs::File::open(&path).await {
        Ok(f) => {
            let meta = f.metadata().await.map_err(CoreError::Io);
            let Ok(_meta) = meta else {
                return err(&CoreError::NotFound);
            };
            let mime = if name.to_lowercase().ends_with(".png") {
                "image/png"
            } else {
                "image/jpeg"
            };
            let stream = tokio_util_stream(f).await;
            let mut resp = Response::new(stream);
            if let Ok(hv) = axum::http::HeaderValue::from_str(mime) {
                resp.headers_mut().insert(axum::http::header::CONTENT_TYPE, hv);
            }
            resp
        }
        Err(_) => err(&CoreError::NotFound),
    }
}

async fn tokio_util_stream(
    f: tokio::fs::File,
) -> Body {
    // tokio::fs::File → 64KB chunk 流（复用与 api_files 一致的阻塞桥接模式，
    // 壁纸 ≤10MB，poll 短轮询可接受）
    let std_file = f.into_std().await;
    Body::from_stream(WallpaperChunkStream {
        file: Some(std_file),
    })
}

/// tokio::fs::File → chunk stream。
struct WallpaperChunkStream {
    file: Option<std::fs::File>,
}

impl futures_core::Stream for WallpaperChunkStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::io::Read;
        let Some(f) = self.file.as_mut() else {
            return std::task::Poll::Ready(None);
        };
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf) {
            Ok(0) => {
                self.file = None;
                std::task::Poll::Ready(None)
            }
            Ok(n) => {
                buf.truncate(n);
                std::task::Poll::Ready(Some(Ok(Bytes::from(buf))))
            }
            Err(e) => {
                self.file = None;
                std::task::Poll::Ready(Some(Err(e)))
            }
        }
    }
}

fn wallpaper_dir(state: Arc<AppState>) -> PathBuf {
    state.data_dir.join("wallpaper")
}

/// POST /api/desktop/wallpaper —— 流式上传（PNG/JPEG 魔数校验，≤10MB）
pub async fn upload_wallpaper(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    body: axum::extract::Request,
) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    // filename 参数
    let q = raw.unwrap_or_default();
    let filename = q
        .split('&')
        .find_map(|kv| kv.strip_prefix("filename="))
        .map(percent_encoding::percent_decode_str)
        .and_then(|d| d.decode_utf8().ok())
        .map(|s| s.to_string());
    let Some(filename) = filename else {
        return err(&CoreError::BadRequest("缺少 filename 参数".into()));
    };
    let filename = filename.rsplit('/').next().unwrap_or_default().to_string();
    if filename.is_empty()
        || filename.starts_with('.')
        || !filename.contains('.')
        || filename.contains("..")
    {
        return err(&CoreError::BadRequest("文件名非法".into()));
    }
    let ext_ok = filename.to_lowercase().ends_with(".png")
        || filename.to_lowercase().ends_with(".jpg")
        || filename.to_lowercase().ends_with(".jpeg");
    if !ext_ok {
        return err(&CoreError::BadRequest("仅支持 PNG / JPEG".into()));
    }

    let content_len = body
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if let Some(len) = content_len {
        if len > WALLPAPER_MAX {
            return err(&CoreError::BadRequest("壁纸超过 10MB 上限".into()));
        }
    }

    // mpsc 桥接（与文件上传同模式）
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<bytes::Bytes, String>>(8);
    let mut b = body.into_body();
    tokio::spawn(async move {
        while let Some(frame) = b.frame().await {
            match frame {
                Ok(f) => match f.into_data() {
                    Ok(data) => {
                        if tx.send(Ok(data)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    break;
                }
            }
        }
    });

    let dir = wallpaper_dir(state.clone());
    let target = dir.join(&filename);
    let result = tokio::task::spawn_blocking(move || -> Result<u64, CoreError> {
        use std::io::Write;
        std::fs::create_dir_all(&dir)?;
        // 先写临时文件，魔数校验通过后 rename
        let tmp = dir.join(format!(".wp_tmp_{}", uuid::Uuid::new_v4()));
        let mut f = std::fs::File::create(&tmp)?;
        let mut written: u64 = 0;
        let mut header: Vec<u8> = Vec::new();
        let mut reader = ChannelReaderWallpaper { rx, pending: None };
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > WALLPAPER_MAX {
                drop(f);
                let _ = std::fs::remove_file(&tmp);
                return Err(CoreError::BadRequest("壁纸超过 10MB 上限".into()));
            }
            if header.len() < 8 {
                let take = (8 - header.len()).min(n);
                header.extend_from_slice(&buf[..take]);
            }
            f.write_all(&buf[..n])?;
        }
        f.sync_all()?;
        // 魔数校验：PNG \x89PNG\r\n\x1a\n；JPEG \xFF\xD8\xFF
        let is_png = header.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let is_jpeg = header.starts_with(&[0xFF, 0xD8, 0xFF]);
        if !is_png && !is_jpeg {
            let _ = std::fs::remove_file(&tmp);
            return Err(CoreError::BadRequest("文件内容不是 PNG / JPEG".into()));
        }
        std::fs::rename(&tmp, &target)?;
        Ok(written)
    })
    .await
    .map_err(|e| CoreError::Internal(e.to_string()))
    .and_then(|r| r);

    match result {
        Ok(n) => {
            // 更新桌面偏好指向新壁纸
            {
                let mut cfg = state.config.write().unwrap_or_else(|p| p.into_inner());
                cfg.desktop.wallpaper_path = Some(filename.clone());
                let _ = cfg.save_desktop(&state.db);
            }
            wrap(Ok(json!({"written": n, "filename": filename})))
        }
        Err(e) => err(&e),
    }
}

/// mpsc → Read（壁纸通道适配器）。
struct ChannelReaderWallpaper {
    rx: std::sync::mpsc::Receiver<Result<bytes::Bytes, String>>,
    pending: Option<bytes::Bytes>,
}

impl Read for ChannelReaderWallpaper {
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
                Err(_) => return Ok(0),
            }
        }
    }
}
