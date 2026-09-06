//! VhNAS 主程序入口。
//!
//! 启动流程：日志初始化 → data_dir 解析 → Db 打开 + 迁移 → Config 加载
//! → 服务实例化 → ModuleRegistry（仅启用模块）→ Router 组装 → serve。

#![forbid(unsafe_code)]

mod middleware;
mod routes;
mod server;
mod state;
mod web;

use std::path::PathBuf;
use std::sync::Arc;
use vhnas_core::config::Config;
use vhnas_core::db::Db;
use vhnas_core::service::{
    AuthService, FileService, ShareService, StorageService, ThumbnailService,
};
use vhnas_core::util::conn_registry::ConnRegistry;

fn main() {
    // 日志：默认 info，RUST_LOG 可覆盖
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .without_time()
        .init();

    // data_dir：--data-dir CLI > VHNAS_DATA 环境变量 > 平台默认
    let data_dir = resolve_data_dir();
    if let Err(e) = run(data_dir) {
        eprintln!("启动失败：{e}");
        std::process::exit(1);
    }
}

fn resolve_data_dir() -> PathBuf {
    // CLI 参数
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--data-dir") {
        if let Some(v) = args.get(pos + 1) {
            return PathBuf::from(v);
        }
    }
    // 环境变量
    if let Ok(v) = std::env::var("VHNAS_DATA") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    // 平台默认（v0.1 仅验证 macOS）
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("VhNAS");
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".vhnas");
        }
    }
    PathBuf::from(".vhnas-data")
}

fn run(data_dir: PathBuf) -> Result<(), String> {
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    tracing::info!(target: "vhnas", data = %data_dir.display(), "VhNAS 启动中");

    let db_path = data_dir.join("vhnas.redb");
    // 打开 + 迁移（core 封装；迁移完成后关闭，再由 Db::open 正式打开）
    vhnas_core::db_open::open(&db_path).map_err(|e| e.to_string())?;
    let db = Arc::new(Db::open(&db_path).map_err(|e| e.to_string())?);
    let config = Config::load(&db).map_err(|e| e.to_string())?;

    let auth = Arc::new(AuthService::new(db.clone(), config.security.clone()));
    auth.ensure_admin().map_err(|e| e.to_string())?;

    let storage = Arc::new(StorageService::new(db.clone()).map_err(|e| e.to_string())?);
    let files = Arc::new(FileService::new(
        db.clone(),
        storage.clone(),
        data_dir.join("trash"),
    ));
    let shares = Arc::new(ShareService::new(db.clone(), storage.clone()));

    // tokio runtime：固定 2 worker（架构 §1.2）。需先于 ThumbnailService 构建，
    // 因为其后台 worker 通过 tokio::spawn 启动，必须在 runtime 上下文内调用。
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime 初始化失败：{e}"))?;

    // 缩略图基础服务（V03）：配额来自 ModulesConfig.thumb_cache_mb（默认 1024MB）
    let thumbs = rt.block_on(async {
        ThumbnailService::new(&data_dir, config.modules.thumb_cache_mb)
            .map_err(|e| e.to_string())
    })?;
    let conns = Arc::new(ConnRegistry::new());

    let port = config.server.port;
    let bind = config.server.bind_addr.clone();
    let app_state = Arc::new(state::AppState {
        db,
        config: std::sync::RwLock::new(config),
        auth,
        storage,
        files,
        shares,
        thumbs,
        conns,
        data_dir: data_dir.clone(),
        started_at: std::time::Instant::now(),
    });

    // 首启检测：admin 是否仍为默认密码 → META default_password（§1.6 向导前置）
    if let Err(e) = routes::api_wizard::detect_default_password(&app_state) {
        tracing::warn!(target: "vhnas", "向导首启检测失败：{e}");
    }

    // 后台：会话/分享过期清理（每 5 分钟）
    let sweep_state = app_state.clone();
    rt.block_on(async move {
            let _sweep = tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(300));
                loop {
                    tick.tick().await;
                    sweep_state.auth.sweep_expired();
                    if let Ok(n) = sweep_state.shares.sweep_expired() {
                        if n > 0 {
                            tracing::info!(target: "vhnas", "清理过期分享 {n} 条");
                        }
                    }
                }
            });
            server::serve(app_state, &bind, port).await
        })
}
