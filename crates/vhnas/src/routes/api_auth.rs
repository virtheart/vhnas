//! 认证接口：登录 / 登出 / 当前用户 / 修改密码。

use super::api_result::{err, ok, wrap};
use crate::middleware::auth::extract_session;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use std::sync::Arc;
use vhnas_core::service::auth::LoginOutcome;
use vhnas_core::CoreError;

#[derive(Deserialize)]
pub struct LoginBody {
    pub username: String,
    pub password: String,
}

/// POST /api/auth/login
pub async fn login(
    State(state): State<Arc<AppState>>,
    Json(body): Json<LoginBody>,
) -> Response {
    let username = body.username;
    let password = body.password;
    // argon2 校验是 CPU 密集 → spawn_blocking（架构 §3.4）
    let auth = state.auth.clone();
    let result = tokio::task::spawn_blocking(move || auth.login(&username, &password))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()));
    let result = match result {
        Ok(r) => r,
        Err(e) => return err(&e),
    };
    match result {
        Ok(LoginOutcome::Ok(session)) => {
            let mut res = ok(serde_json::json!({
                "token": session.token.to_string(),
                "expires_at": session.expires_at,
                "username": session.username,
            }));
            if let Ok(hv) = axum::http::HeaderValue::from_str(&format!(
                "vhnas_session={}; Path=/; HttpOnly; SameSite=Lax",
                session.token
            )) {
                res.headers_mut().append(axum::http::header::SET_COOKIE, hv);
            }
            res
        }
        Ok(LoginOutcome::BadCredentials) => err(&CoreError::Unauthorized),
        Ok(LoginOutcome::Locked(remaining)) => (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            Json(super::api_result::Envelope {
                code: 1002,
                data: Option::<()>::None,
                message: format!("登录失败次数过多，请 {remaining} 秒后重试"),
            }),
        )
            .into_response(),
        Err(e) => err(&e),
    }
}

/// POST /api/auth/logout
pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(session) = extract_session(&state, &headers) {
        state.auth.logout(&session.token);
    }
    ok(serde_json::json!({"ok": true}))
}

/// GET /api/auth/me
pub async fn me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match extract_session(&state, &headers) {
        Some(session) => ok(serde_json::json!({
            "user_id": session.user_id,
            "username": session.username,
        })),
        None => err(&CoreError::Unauthorized),
    }
}

#[derive(Deserialize)]
pub struct ChangePasswordBody {
    pub old_password: String,
    pub new_password: String,
}

/// POST /api/auth/password（增补决议 #5）
pub async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordBody>,
) -> Response {
    let Some(session) = extract_session(&state, &headers) else {
        return err(&CoreError::Unauthorized);
    };
    let auth = state.auth.clone();
    let uid = session.user_id;
    let old = body.old_password;
    let new = body.new_password;
    let result = tokio::task::spawn_blocking(move || auth.change_password(uid, &old, &new))
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))
        .and_then(|r| r);
    wrap(result.map(|_| serde_json::json!({"ok": true})))
}
