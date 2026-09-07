//! 系统接口：状态 / 监控指标（环形缓冲，进程内静态上限）。

use super::api_result::wrap;
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::json;
use std::sync::Arc;
use vhnas_core::CoreError;
use vhnas_core::VERSION;

/// 监控样本环形缓冲容量：300（5 分钟 × 1Hz）。
const METRICS_CAP: usize = 300;

fn require(state: &AppState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    if extract_session(state, headers).is_some() {
        Ok(())
    } else {
        Err(Box::new(super::api_result::err(&CoreError::Unauthorized)))
    }
}

/// GET /api/system/status
pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let uptime = state.started_at.elapsed().as_secs();
    // RSS（macOS：proc_pidinfo 太重，用 sysinfo 的 process 内存；进程自身 PID）
    let rss_bytes = read_own_rss();
    // 活跃连接（§1.8 ConnRegistry：HTTP/WebDAV/SFTP/SMB 分组计数）
    let conns = state.conns.snapshot();
    let conns_by_protocol: Vec<serde_json::Value> =
        vhnas_core::util::conn_registry::Protocol::ALL
            .iter()
            .map(|p| {
                serde_json::json!({
                    "protocol": p.as_str(),
                    "count": conns.iter().filter(|(_, e)| e.protocol == *p).count(),
                })
            })
            .collect();
    let thumb_quota_mb = state
        .config
        .read()
        .map(|c| c.modules.thumb_cache_mb)
        .unwrap_or(1024);
    // SFTP 服务状态（V04；无 feature 裁剪构建返回 null）
    #[cfg(feature = "sftp")]
    let sftp_status = json!({
        "running": state.sftp.is_running().await,
        "port": state.sftp.bound_port().await,
    });
    #[cfg(not(feature = "sftp"))]
    let sftp_status = serde_json::Value::Null;
    // SMB 服务状态（V07；无 feature 裁剪构建返回 null）
    #[cfg(feature = "smb")]
    let smb_status = json!({
        "running": state.smb.is_running().await,
        "port": state.smb.bound_port().await,
    });
    #[cfg(not(feature = "smb"))]
    let smb_status = serde_json::Value::Null;
    // 照片模块状态（V05：开关 + 索引照片数 + 目录扫描态）
    let photos_enabled = state
        .config
        .read()
        .map(|c| c.modules.photos)
        .unwrap_or(false);
    let (photo_dirs, photo_count) = if photos_enabled {
        let dirs = state.photos.list_dirs().unwrap_or_default();
        let count = state.photos.index.photo_count().unwrap_or(0);
        (
            dirs.into_iter()
                .map(|d| {
                    json!({
                        "id": d.id,
                        "label": d.label,
                        "scan_state": d.scan_state,
                        "file_count": d.file_count,
                        "last_scan_at": d.last_scan_at,
                    })
                })
                .collect::<Vec<_>>(),
            count,
        )
    } else {
        (Vec::new(), 0)
    };
    let photos_status = json!({
        "enabled": photos_enabled,
        "photo_count": photo_count,
        "dirs": photo_dirs,
    });
    wrap(Ok(json!({
        "version": VERSION,
        "uptime_secs": uptime,
        "rss_bytes": rss_bytes,
        "sessions": state.auth.session_count(),
        "data_dir": state.data_dir.display().to_string(),
        "platform": std::env::consts::OS,
        "connections": conns_by_protocol,
        "thumb_cache": {
            "used_bytes": state.thumbs.used_bytes(),
            "quota_mb": thumb_quota_mb,
        },
        "sftp": sftp_status,
        "smb": smb_status,
        "photos": photos_status,
    })))
}

/// GET /api/system/metrics —— 最近 5 分钟采样序列（v0.1 用即时单点 + 占位序列）
pub async fn metrics(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(e) = require(&state, &headers) {
        return *e;
    }
    let _ = METRICS_CAP; // 容量见 METRICS_BUFFER（全局静态）
    let rss = read_own_rss();
    let (cpu, mem_total, mem_used) = snapshot_sys();
    wrap(Ok(json!({
        "now": {"cpu_percent": cpu, "rss_bytes": rss, "mem_total_bytes": mem_total, "mem_used_bytes": mem_used},
        // v0.1：环形缓冲采集任务在 T10 收尾接入；当前返回即时快照
        "series": []
    })))
}

fn snapshot_sys() -> (f32, u64, u64) {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_usage();
    let cpu = sys.global_cpu_usage();
    (
        cpu,
        sys.total_memory(),
        sys.used_memory(),
    )
}

/// 读当前进程 RSS（字节）。macOS/Linux 用 /proc 或 proc_pidinfo 的简化实现。
fn read_own_rss() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // macOS：用 sysinfo 进程内存（feature=process 未启用 → 用 task_info FFI 太重）
        // 折中：ps 命令太重，改用 mach 内建 —— v0.1 先返回 0 占位并在文档标注
        // （RSS 采样通过 `ps -o rss= -p <pid>` 外部工具在验收脚本中进行）
        let _ = METRICS_CAP;
        0
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
            for line in s.lines() {
                if let Some(v) = line.strip_prefix("VmRSS:") {
                    let kb: u64 = v
                        .trim()
                        .trim_end_matches("kB")
                        .trim()
                        .parse()
                        .unwrap_or(0);
                    return kb * 1024;
                }
            }
        }
        0
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        0
    }
}
