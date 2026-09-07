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
#[cfg(feature = "sftp")]
use vhnas_core::service::sftp::SftpService;
#[cfg(feature = "smb")]
use vhnas_core::service::smb::SmbService;
use vhnas_core::config::Config;
use vhnas_core::db::Db;
use vhnas_core::service::{AuthService, FileService, ShareService, StorageService, ThumbnailService};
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

    // SFTP 服务（V04，feature sftp）：装配后按 sftp_enabled 决定是否随进程启动。
    // start() 是 async（hostkey IO + 端口绑定），需在 block_on 内调用。
    #[cfg_attr(not(feature = "sftp"), allow(unused_variables))]
    let sftp = vhnas_sftp_start(
        &rt,
        data_dir.clone(),
        db.clone(),
        auth.clone(),
        storage.clone(),
        conns.clone(),
        config.server.sftp_enabled,
        &config.server,
    )?;

    // SMB 服务（V07，feature smb）：smb_mode=crate 且 smb_enabled 时随进程启动；
    // off / system 路由不启动本服务（system 降级引导为 no-go 分支备料，暂缓）。
    #[cfg_attr(not(feature = "smb"), allow(unused_variables))]
    let smb = vhnas_smb_start(
        &rt,
        auth.clone(),
        storage.clone(),
        conns.clone(),
        &config.server,
    )?;

    // 照片模块服务（V05）：无论开关都装配（handler 侧守卫）；
    // 启用时启动后台扫描循环（需 tokio 上下文，包 block_on）。
    let photos_enabled = config.modules.photos;
    let photos = Arc::new(vhnas_core::photos::PhotosService::new(
        db.clone(),
        data_dir.clone(),
    ));
    if photos_enabled {
        let photos_ref = Arc::clone(&photos);
        rt.block_on(async move { photos_ref.start().await });
        tracing::info!(target: "vhnas::photos", "照片模块已启用，后台扫描循环已启动");
    }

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
        photos: photos.clone(),
        conns,
        #[cfg(feature = "sftp")]
        sftp,
        #[cfg(feature = "smb")]
        smb,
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
            // 优雅停机：先停照片扫描（abort），再等 HTTP server 退出
            let photos_stop = Arc::clone(&app_state.photos);
            let serve = server::serve(app_state, &bind, port);
            let (serve_result,) = tokio::join!(async {
                let r = serve.await;
                photos_stop.shutdown().await;
                r
            },);
            serve_result
        })
}

/// 构建 SFTP 服务并按开关启动（feature `sftp`）。
///
/// 未启用 feature 时返回 `None`（AppState.sftp 需同型——见 state.rs cfg 分支）。
#[cfg(feature = "sftp")]
#[allow(clippy::too_many_arguments)]
fn vhnas_sftp_start(
    rt: &tokio::runtime::Runtime,
    data_dir: PathBuf,
    db: Arc<Db>,
    auth: Arc<AuthService>,
    storage: Arc<StorageService>,
    conns: Arc<ConnRegistry>,
    enabled: bool,
    server_cfg: &vhnas_core::config::ServerConfig,
) -> Result<Arc<SftpService>, String> {
    let sftp = Arc::new(SftpService::new(data_dir, db, auth, storage, conns));
    if enabled {
        let port = rt
            .block_on(async { sftp.start(server_cfg).await })
            .map_err(|e| e.to_string())?;
        tracing::info!(target: "vhnas", "SFTP 已随进程启动，端口 {port}");
    }
    Ok(sftp)
}

/// 无 sftp feature 的裁剪构建：SFTP 永不启动，返回占位 Arc（AppState 未用）。
#[cfg(not(feature = "sftp"))]
#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn vhnas_sftp_start(
    _rt: &tokio::runtime::Runtime,
    _data_dir: PathBuf,
    _db: Arc<Db>,
    _auth: Arc<AuthService>,
    _storage: Arc<StorageService>,
    _conns: Arc<ConnRegistry>,
    _enabled: bool,
    _server_cfg: &vhnas_core::config::ServerConfig,
) -> Result<Arc<SftpPlaceholder>, String> {
    Ok(Arc::new(SftpPlaceholder))
}

/// 裁剪构建下的 SFTP 占位类型（AppState.sftp 字段在无 feature 时被 cfg 掉）。
#[cfg(not(feature = "sftp"))]
struct SftpPlaceholder;

/// 构建 SMB 服务并按开关启动（feature `smb`）。
///
/// 路由：`smb_mode == "crate"` 且 `smb_enabled` → 随进程启动；
/// 其余（off / system）不启动。凭据经 `VHNAS_SMB_PASSWORD` 环境变量 +
/// argon2 校验（见 smb::auth 模块文档），缺失/不符时 SMB 拒启但进程继续
/// （HTTP 管理面不受影响——SMB 失败不致命）。
#[cfg(feature = "smb")]
fn vhnas_smb_start(
    rt: &tokio::runtime::Runtime,
    auth: Arc<AuthService>,
    storage: Arc<StorageService>,
    conns: Arc<ConnRegistry>,
    server_cfg: &vhnas_core::config::ServerConfig,
) -> Result<Arc<SmbService>, String> {
    let smb = Arc::new(SmbService::new(auth, storage, conns));
    let mode_ok = server_cfg.smb_mode == "crate";
    if server_cfg.smb_enabled && mode_ok {
        rt.block_on(async { smb.start(server_cfg).await })
            .map_err(|e| {
                tracing::warn!(target: "vhnas", "SMB 启动失败（进程继续，HTTP 管理面不受影响）：{e}");
                e.to_string()
            })
            .ok();
    } else if server_cfg.smb_enabled && !mode_ok {
        tracing::info!(
            target: "vhnas",
            "SMB 未随进程启动：smb_mode={}（仅 crate 路由由本服务承载）",
            server_cfg.smb_mode
        );
    }
    Ok(smb)
}

/// 无 smb feature 的裁剪构建：SMB 永不启动，返回占位 Arc。
#[cfg(not(feature = "smb"))]
#[allow(clippy::needless_pass_by_value)]
fn vhnas_smb_start(
    _rt: &tokio::runtime::Runtime,
    _auth: Arc<AuthService>,
    _storage: Arc<StorageService>,
    _conns: Arc<ConnRegistry>,
    _server_cfg: &vhnas_core::config::ServerConfig,
) -> Result<Arc<SmbPlaceholder>, String> {
    Ok(Arc::new(SmbPlaceholder))
}

/// 裁剪构建下的 SMB 占位类型（AppState.smb 字段在无 feature 时被 cfg 掉）。
#[cfg(not(feature = "smb"))]
struct SmbPlaceholder;
