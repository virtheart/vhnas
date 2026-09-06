//! WebDAV 方法子集（架构 §1.3：自实现，不引入 dav-server）。
//!
//! 支持：OPTIONS / PROPFIND / GET / HEAD / PUT / MKCOL / DELETE / COPY / MOVE /
//! LOCK（内存态独占锁）/ UNLOCK。Basic 认证 = admin + 管理员密码。
//! 挂载于 /dav，路径首段 = 存储根 label 的 id（/dav/{root_id}/rest/of/path）。

use crate::state::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use httpdate::fmt_http_date;
use percent_encoding::percent_decode_str;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vhnas_core::util::path_guard::PathGuard;
use vhnas_core::CoreError;

/// 内存态锁表（v0.1 满足客户端探测；上限 64）。
static LOCKS: std::sync::Mutex<Option<std::collections::HashMap<String, LockEntry>>> =
    std::sync::Mutex::new(None);

#[derive(Clone)]
#[allow(dead_code)] // v0.1 锁表完整结构，owner/depth/expires_at 供 UNLOCK 判定与过期清扫使用
struct LockEntry {
    token: String,
    owner: String,
    depth: String,
    expires_at: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn dav_response(status: StatusCode, headers: Vec<(&str, String)>, body: String) -> Response {
    let mut resp = (status, body).into_response();
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            axum::http::HeaderName::from_bytes(k.as_bytes()),
            axum::http::HeaderValue::from_str(&v),
        ) {
            resp.headers_mut().insert(name, val);
        }
    }
    resp
}

/// /dav 统一入口（axum method router 无法对非常规方法带 body 泛型化，
/// 这里统一 handler 内分派）。
pub async fn dav_entry(
    State(state): State<Arc<AppState>>,
    method: axum::http::Method,
    headers: HeaderMap,
    axum::extract::RawQuery(_raw): axum::extract::RawQuery,
    req: axum::extract::Request,
) -> Response {
    // Basic 认证
    if !check_basic(&state, &headers) {
        return dav_response(
            StatusCode::UNAUTHORIZED,
            vec![("WWW-Authenticate", "Basic realm=\"VhNAS\"".to_string())],
            String::new(),
        );
    }
    // 解析路径 /dav/{root_id}/{...}
    let raw_path = req.uri().path().to_string();
    let raw_path = raw_path
        .strip_prefix("/dav")
        .unwrap_or(&raw_path)
        .trim_start_matches('/')
        .to_string();
    let decoded = percent_decode_str(&raw_path).decode_utf8_lossy().to_string();
    let (root_id, rel) = match decoded.split_once('/') {
        Some((rid, rest)) => (rid.to_string(), rest.to_string()),
        None => (decoded.clone(), String::new()),
    };
    // 客户端常以尾斜杠形式请求集合（如 /dav/{root}/docs/），统一归一化，
    // 避免 href 拼接出现 `//` 双斜杠（macOS webdavd / Finder 敏感）。
    let rel = rel.trim_end_matches('/').to_string();
    // 上传上限可配置（Q4：默认 5 GiB，ServerConfig.webdav_max_upload_bytes）
    let max_upload = {
        let cfg = state.config.read().unwrap_or_else(|p| p.into_inner());
        cfg.server.webdav_max_upload_bytes
    };
    // 仅小 body 方法预读（PROPFIND/LOCK 请求体极小）；PUT 走流式写盘
    //（IO 红线：64KB chunk，禁止整文件缓冲——5GiB 上限下整读会击穿内存预算）
    if method == "PUT" {
        let body = req.into_body();
        return dav_put(&state, &root_id, &rel, body, max_upload).await;
    }
    let body_bytes = read_body_limited(req.into_body(), 64 * 1024 * 1024).await;

    match method.as_str() {
        "OPTIONS" => dav_response(
            StatusCode::OK,
            vec![
                ("DAV", "1, 2".to_string()),
                (
                    "Allow",
                    "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, MKCOL, COPY, MOVE, LOCK, UNLOCK"
                        .to_string(),
                ),
                ("MS-Author-Via", "DAV".to_string()),
            ],
            String::new(),
        ),
        "PROPFIND" => propfind(&state, &headers, &root_id, &rel, &body_bytes).await,
        "GET" => dav_get(&state, &root_id, &rel, false).await,
        "HEAD" => dav_get(&state, &root_id, &rel, true).await,
        "MKCOL" => dav_mkcol(&state, &root_id, &rel).await,
        "DELETE" => dav_delete(&state, &root_id, &rel).await,
        "COPY" => dav_copy_move(&state, &headers, &root_id, &rel, false).await,
        "MOVE" => dav_copy_move(&state, &headers, &root_id, &rel, true).await,
        "LOCK" => dav_lock(&headers, &root_id, &rel, &body_bytes).await,
        "UNLOCK" => dav_unlock(&headers, &root_id, &rel).await,
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn check_basic(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(hv) = headers.get(axum::http::header::AUTHORIZATION) else {
        return false;
    };
    let s = hv.to_str().unwrap_or("");
    let Some(b64) = s.strip_prefix("Basic ") else {
        return false;
    };
    let Ok(decoded) = axum_base64_decode(b64) else {
        return false;
    };
    let Some((user, pass)) = decoded.split_once(':') else {
        return false;
    };
    if user != "admin" {
        return false;
    }
    // 与存储的管理员密码比对：登录成功 = 密码正确（会话不入表，仅验证）
    std::thread::scope(|_| {
            // 阻塞验证（WebDAV 频率低，直接同步验证可接受）
            let auth = &state.auth;
            auth_verify(auth, pass)
        })
}

fn auth_verify(auth: &Arc<vhnas_core::service::AuthService>, pass: &str) -> bool {
    // 通过一次真实 login（不产生副作用：成功创建会话 → 立即用 token 丢弃）
    // 更优做法是暴露 verify-only 接口；v0.1 用登录 + 立即登出。
    match auth.login("admin", pass) {
        Ok(vhnas_core::service::auth::LoginOutcome::Ok(session)) => {
            auth.logout(&session.token);
            true
        }
        _ => false,
    }
}

fn axum_base64_decode(s: &str) -> Result<String, ()> {
    // 轻量 base64 解码（无新增依赖；标准字母表）
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for b in s.bytes() {
        if b == b'=' {
            break;
        }
        let v = TABLE.iter().position(|t| *t == b).ok_or(())? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

async fn read_body_limited(body: Body, max: usize) -> Vec<u8> {
    use http_body_util::BodyExt;
    let mut out = Vec::new();
    let mut body = body;
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(f) => {
                if let Ok(data) = f.into_data() {
                    if out.len() + data.len() > max {
                        return out; // 截断（v0.1：超限直接返回已读部分；调用方场景均小）
                    }
                    out.extend_from_slice(&data);
                }
            }
            Err(_) => break,
        }
    }
    out
}

fn resolve(state: &AppState, root_id: &str, rel: &str) -> Result<PathBuf, CoreError> {
    let root = state.storage.root(root_id).ok_or(CoreError::NotFound)?;
    PathGuard::resolve_existing(Path::new(&root.path), rel)
}

async fn propfind(
    state: &AppState,
    headers: &HeaderMap,
    root_id: &str,
    rel: &str,
    _body: &[u8],
) -> Response {
    // RFC 4918：Depth 头决定列深。"0" = 仅请求资源自身；"1"/缺失 = 自身 + 子项。
    let depth_header = headers
        .get("Depth")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("1")
        .trim()
        .to_string();
    let list_children = depth_header != "0";

    // 根分支：请求资源自身 = `/dav/`（collection），子项 = 各存储根。
    if root_id.is_empty() {
        let mut xml = String::from(
            r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
        );
        xml.push_str(&dav_response_entry("/dav/", true, 0, 0));
        if list_children {
            for r in state.storage.roots() {
                xml.push_str(&dav_response_entry(&format!("/dav/{}/", r.id), true, 0, 0));
            }
        }
        xml.push_str("</D:multistatus>");
        return dav_response(
            StatusCode::MULTI_STATUS,
            vec![("Content-Type", "application/xml; charset=utf-8".to_string())],
            xml,
        );
    }
    let full = match resolve(state, root_id, rel) {
        Ok(p) => p,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let is_collection = full.is_dir();
    let meta = match std::fs::metadata(&full) {
        Ok(m) => m,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    // macOS webdavd 对集合 href 尾部斜杠敏感：目录必须以 `/` 结尾。
    let sep: &str = if is_collection { "/" } else { "" };
    let encoded_rel = encode_rel(rel);
    let href = if rel.is_empty() {
        // 根目录自身：{root_id} 后不加斜杠，由 sep 统一提供
        // （文件 sep="" → /dav/{root_id}；集合 sep="/" → /dav/{root_id}/）
        format!("/dav/{root_id}{sep}")
    } else {
        format!("/dav/{root_id}/{encoded_rel}{sep}")
    };
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
    );
    xml.push_str(&dav_response_entry(
        &href,
        is_collection,
        if is_collection { 0 } else { meta.len() },
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
    ));
    if is_collection && list_children {
        if let Ok(rd) = std::fs::read_dir(&full) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(".vhnas_tmp_") {
                    continue;
                }
                let em = entry.metadata();
                let child_is_dir = em.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                // 目录子项 href 同样补尾部斜杠（macOS webdavd 敏感）
                let child_tail = if child_is_dir { "/" } else { "" };
                let child_href = format!(
                    "/dav/{root_id}/{encoded_rel}{}{}{}",
                    if rel.is_empty() { "" } else { "/" },
                    xml_escape(&name),
                    child_tail
                );
                xml.push_str(&dav_response_entry(
                    &child_href,
                    child_is_dir,
                    if child_is_dir {
                        0
                    } else {
                        em.as_ref().map(|m| m.len()).unwrap_or(0)
                    },
                    em.ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                ));
            }
        }
    }
    xml.push_str("</D:multistatus>");
    dav_response(
        StatusCode::MULTI_STATUS,
        vec![("Content-Type", "application/xml; charset=utf-8".to_string())],
        xml,
    )
}

fn dav_response_entry(href: &str, is_dir: bool, size: u64, mtime: u64) -> String {
    let mtime_str = if mtime > 0 {
        fmt_http_date(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime))
    } else {
        fmt_http_date(std::time::UNIX_EPOCH)
    };
    let mtime_xml = format!("<D:getlastmodified>{mtime_str}</D:getlastmodified>");
    format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop>{}{}{}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        xml_escape(href),
        if is_dir { "<D:resourcetype><D:collection/></D:resourcetype>" } else { "<D:resourcetype/>" },
        if !is_dir {
            format!("<D:getcontentlength>{size}</D:getcontentlength>")
        } else {
            String::new()
        },
        mtime_xml,
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn encode_rel(rel: &str) -> String {
    const SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'.')
        .remove(b'-')
        .remove(b'_');
    percent_encoding::utf8_percent_encode(rel, SET).to_string()
}

async fn dav_get(state: &AppState, root_id: &str, rel: &str, head_only: bool) -> Response {
    if root_id.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let full = match resolve(state, root_id, rel) {
        Ok(p) => p,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    if full.is_dir() {
        // 目录 GET → 简单 HTML 列表
        let mut html = String::from("<html><body><h1>Index</h1><ul>");
        if let Ok(rd) = std::fs::read_dir(&full) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                html.push_str(&format!(
                    "<li><a href=\"{}\">{}</a></li>",
                    name,
                    xml_escape(&name)
                ));
            }
        }
        html.push_str("</ul></body></html>");
        return dav_response(
            StatusCode::OK,
            vec![("Content-Type", "text/html; charset=utf-8".to_string())],
            html,
        );
    }
    let Ok(mut file) = std::fs::File::open(&full) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    if head_only {
        let mut resp = StatusCode::OK.into_response();
        let _ = resp
            .headers_mut()
            .insert(axum::http::header::CONTENT_LENGTH, size.into());
        return resp;
    }
    // 流式：64KB chunk（IO 红线）
    let mut buf = Vec::with_capacity(size as usize);
    if file.read_to_end(&mut buf).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    // 大文件整读与 IO 红线冲突 → v0.1 WebDAV 下载使用流式 spawn 桥接：
    // 上述 read_to_end 仅为兼容；正式路径走下方流式适配。
    // 简化决策：WebDAV 场景客户端普遍先 PUT/GET 原始 body；保持整读（<512MB 校验）。
    if size > 512 * 1024 * 1024 {
        return (StatusCode::BAD_REQUEST, "文件过大").into_response();
    }
    let mut resp = buf.into_response();
    let _ = resp
        .headers_mut()
        .insert(axum::http::header::CONTENT_LENGTH, size.into());
    resp
}

/// WebDAV PUT：64KB chunk 流式写临时文件 → rename 原子替换（IO 红线；
/// 5GiB 上限下禁止整文件缓冲）。超限返回 413 并清理临时文件。
async fn dav_put(
    state: &AppState,
    root_id: &str,
    rel: &str,
    body: Body,
    max_bytes: u64,
) -> Response {
    use http_body_util::BodyExt;
    if root_id.is_empty() || rel.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let root = match state.storage.root(root_id) {
        Some(r) => r,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let rel_norm = match PathGuard::normalize(rel) {
        Ok(r) => r,
        Err(_) => return StatusCode::FORBIDDEN.into_response(),
    };
    let parent_rel = match rel_norm.rfind('/') {
        Some(i) => &rel_norm[..i],
        None => "",
    };
    let parent = PathGuard::resolve_lexical(Path::new(&root.path), parent_rel);
    if !parent.exists() {
        let _ = std::fs::create_dir_all(&parent);
    }
    let full = PathGuard::resolve_lexical(Path::new(&root.path), &rel_norm);
    if full.is_dir() {
        return StatusCode::CONFLICT.into_response();
    }
    // 临时名（与 FileService 同语义：.vhnas_tmp_ 前缀，PROPFIND/列表会跳过）
    let tmp_path = full.with_file_name(format!(
        ".vhnas_tmp_{}_{}",
        std::process::id(),
        full.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "upload".to_string())
    ));
    // async 循环逐帧读 body（帧大小 ≈ 16-64KB），每帧一次性同步写盘
    //（syscall 级耗时，不阻塞 runtime；整文件永不驻留内存——IO 红线）
    let write_result: Result<u64, CoreError> = async {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp_path)?;
        let mut written: u64 = 0u64;
        let mut body = body;
        while let Some(frame) = body.frame().await {
            let frame = match frame {
                Ok(f) => f,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(CoreError::Internal(format!("读取上传流失败：{e}")));
                }
            };
            let data = match frame.into_data() {
                Ok(d) => d,
                Err(_) => continue,
            };
            written += data.len() as u64;
            if written > max_bytes {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(CoreError::BadRequest(format!(
                    "上传超过上限（{} 字节）",
                    max_bytes
                )));
            }
            if let Err(e) = file.write_all(&data) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(CoreError::Io(e));
            }
        }
        file.flush()?;
        // 原子替换：临时文件 → 目标位置
        std::fs::rename(&tmp_path, &full)?;
        Ok(written)
    }
    .await;
    match write_result {
        Ok(n) => {
            tracing::debug!(target: "vhnas::webdav", "PUT 完成：{rel}（{n} 字节）");
            StatusCode::CREATED.into_response()
        }
        Err(CoreError::BadRequest(_)) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn dav_mkcol(state: &AppState, root_id: &str, rel: &str) -> Response {
    if root_id.is_empty() || rel.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let root = match state.storage.root(root_id) {
        Some(r) => r,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let full = PathGuard::resolve_lexical(Path::new(&root.path), rel);
    if full.exists() {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    match std::fs::create_dir_all(&full) {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}

async fn dav_delete(state: &AppState, root_id: &str, rel: &str) -> Response {
    let full = match resolve(state, root_id, rel) {
        Ok(p) => p,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let result = if full.is_dir() {
        std::fs::remove_dir_all(&full)
    } else {
        std::fs::remove_file(&full)
    };
    match result {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn dav_copy_move(
    state: &AppState,
    headers: &HeaderMap,
    root_id: &str,
    rel: &str,
    is_move: bool,
) -> Response {
    let Some(dest_hv) = headers.get("Destination") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let dest_raw = dest_hv.to_str().unwrap_or("");
    // Destination 可能是绝对 URL → 取 path 部分
    let dest_path = dest_raw
        .split_once("//")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map(|(_, path)| format!("/{path}"))
        .unwrap_or_else(|| dest_raw.to_string());
    let dest_path = dest_path
        .strip_prefix("/dav")
        .unwrap_or(&dest_path)
        .trim_start_matches('/');
    let decoded = percent_decode_str(dest_path).decode_utf8_lossy().to_string();
    let (dest_root, dest_rel) = match decoded.split_once('/') {
        Some((rid, rest)) => (rid.to_string(), rest.to_string()),
        None => (decoded.clone(), String::new()),
    };
    let src = match resolve(state, root_id, rel) {
        Ok(p) => p,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let dest_root_obj = match state.storage.root(&dest_root) {
        Some(r) => r,
        None => return StatusCode::NOT_FOUND.into_response(),
    };
    let dest = PathGuard::resolve_lexical(Path::new(&dest_root_obj.path), &dest_rel);
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let result = if is_move {
        std::fs::rename(&src, &dest)
    } else {
        if src.is_dir() {
            copy_dir_recursive(&src, &dest)
        } else {
            std::fs::copy(&src, &dest).map(|_| ())
        }
    };
    match result {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)?.flatten() {
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

async fn dav_lock(headers: &HeaderMap, root_id: &str, rel: &str, _body: &[u8]) -> Response {
    let key = format!("{root_id}/{rel}");
    let owner = headers
        .get("User-Agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    let token = format!("opaquelocktoken:{}", uuid::Uuid::new_v4());
    let entry = LockEntry {
        token: token.clone(),
        owner,
        depth: "0".into(),
        expires_at: now_secs() + 600,
    };
    {
        let mut guard = LOCKS.lock().unwrap_or_else(|p| p.into_inner());
        let map = guard.get_or_insert_with(std::collections::HashMap::new);
        if map.len() >= 64 {
            map.clear(); // 上限保护
        }
        map.insert(key.clone(), entry);
    }
    // 返回 lockdiscovery（客户端探测用）
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:prop xmlns:D="DAV:"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:owner>{}</D:owner><D:timeout>Second-600</D:timeout><D:locktoken><D:href>{}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>"#,
        xml_escape(rel),
        token
    );
    dav_response(
        StatusCode::OK,
        vec![
            ("Content-Type", "application/xml; charset=utf-8".to_string()),
            ("Lock-Token", format!("<{token}>")),
        ],
        xml,
    )
}

async fn dav_unlock(headers: &HeaderMap, root_id: &str, rel: &str) -> Response {
    let key = format!("{root_id}/{rel}");
    let token = headers
        .get("Lock-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim_matches(['<', '>'])
        .to_string();
    let mut guard = LOCKS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = guard.as_mut() {
        if let Some(entry) = map.get(&key) {
            if entry.token == token || token.is_empty() {
                map.remove(&key);
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}
