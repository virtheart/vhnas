//! 服务器组装：Router、中间件、TCP listener、优雅停机。

use crate::middleware;
use crate::routes;
use crate::state::AppState;
use axum::routing::{delete, get, post};
use axum::Router;
use std::sync::Arc;

/// 组装总路由。
///
/// # Errors
/// 目前不产生错误；保留 Result 签名以便未来扩展。
pub fn build_router(state: Arc<AppState>) -> Router<()> {
    Router::new()
        // Web 页面 + 静态资源
        .merge(routes::web_pages::router())
        // REST API
        .route("/api/auth/login", post(routes::api_auth::login))
        .route("/api/auth/logout", post(routes::api_auth::logout))
        .route("/api/auth/me", get(routes::api_auth::me))
        .route("/api/auth/password", post(routes::api_auth::change_password))
        .route("/api/files", get(routes::api_files::list))
        .route("/api/files/content", get(routes::api_files::download).put(routes::api_files::upload))
        .route("/api/files/mkdir", post(routes::api_files::mkdir))
        .route("/api/files/rename", post(routes::api_files::rename))
        .route("/api/files/move", post(routes::api_files::move_entry))
        .route("/api/files", delete(routes::api_files::delete_entry))
        .route("/api/files/trash", get(routes::api_files::trash_list))
        .route("/api/files/trash/restore", post(routes::api_files::trash_restore))
        .route("/api/files/trash", delete(routes::api_files::trash_purge))
        .route("/api/storage/roots", get(routes::api_storage::list_roots).post(routes::api_storage::add_root))
        .route("/api/storage/roots/{id}", delete(routes::api_storage::remove_root))
        .route("/api/storage/disks", get(routes::api_storage::disks))
        .route("/api/storage/usage", get(routes::api_storage::usage))
        .route("/api/settings/server", get(routes::api_settings::get_server).put(routes::api_settings::put_server))
        .route("/api/settings/modules", get(routes::api_settings::get_modules).put(routes::api_settings::put_modules))
        .route("/api/settings/security", get(routes::api_settings::get_security).put(routes::api_settings::put_security))
        // 初始化向导（v0.5 §1.6；status 免登录）
        .route("/api/wizard/status", get(routes::api_wizard::status))
        .route("/api/wizard/complete", post(routes::api_wizard::complete))
        .route("/api/system/status", get(routes::api_system::status))
        .route("/api/system/metrics", get(routes::api_system::metrics))
        // 缩略图（V03：文件管理任意图像复用；命中零解码）
        .route("/api/thumbs", get(routes::api_thumbs::get_thumb))
        .route("/api/thumbs/status", get(routes::api_thumbs::cache_status))
        // 照片模块（V05：handler 内做模块开关守卫 + 登录校验）
        .route("/api/photos/dirs", get(routes::api_photos::list_dirs).post(routes::api_photos::add_dir))
        .route("/api/photos/dirs/{id}", delete(routes::api_photos::remove_dir))
        .route("/api/photos/dirs/{id}/scan", post(routes::api_photos::rescan_dir))
        .route("/api/photos/timeline", get(routes::api_photos::timeline))
        .route("/api/photos/folder", get(routes::api_photos::folder))
        .route("/api/photos/photo/{id}", get(routes::api_photos::photo_detail))
        .route("/api/photos/photo/{id}/file", get(routes::api_photos::photo_file))
        .route("/api/photos/thumb", get(routes::api_photos::thumb))
        .route("/api/photos/share", post(routes::api_photos::share))
        .route("/api/shares", get(routes::api_share::list).post(routes::api_share::create))
        .route("/api/shares/{token}", delete(routes::api_share::revoke))
        // 桌面偏好与壁纸（增补决议 #1）
        .route("/api/desktop/prefs", get(routes::api_desktop::get_prefs).put(routes::api_desktop::put_prefs))
        .route("/api/desktop/wallpaper", get(routes::api_desktop::get_wallpaper).post(routes::api_desktop::upload_wallpaper))
        // 公开分享
        .route("/s/{token}", get(routes::web_share::landing).post(routes::web_share::submit_password))
        .route("/s/{token}/download", get(routes::web_share::download))
        // WebDAV（Basic 认证在 handler 内做）。
        // 用 any 注册：PROPFIND/MKCOL/COPY/MOVE/LOCK/UNLOCK 等自定义方法
        // 无法经 MethodFilter 表达（仅支持 9 个标准方法），由 handler 内分派。
        // "/dav" 精确 + "/dav/{*rest}" 通配，覆盖 /dav 与 /dav/{root_id}/... 全部路径。
        .route("/dav", axum::routing::any(routes::webdav::dav_entry))
        .route("/dav/", axum::routing::any(routes::webdav::dav_entry))
        .route("/dav/{*rest}", axum::routing::any(routes::webdav::dav_entry))
        .fallback(routes::web_pages::not_found)
        .layer(axum::middleware::from_fn(middleware::log::log_middleware))
        .with_state(state)
}

/// 启动 HTTP 服务并等待优雅停机。
///
/// # Errors
/// 端口绑定失败时返回错误字符串。
pub async fn serve(state: Arc<AppState>, bind: &str, port: u16) -> Result<(), String> {
    let app = build_router(state.clone());
    let addr = format!("{bind}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("端口绑定失败 {addr}：{e}"))?;
    tracing::info!(target: "vhnas", "管理端已启动：http://localhost:{port}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("服务器错误：{e}"))?;
    tracing::info!(target: "vhnas", "服务器已停止");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
