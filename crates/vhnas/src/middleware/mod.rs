//! 中间件：请求日志 / 认证辅助。

pub mod log;

/// 认证辅助函数（提取并校验会话）。
pub mod auth {
    use crate::state::AppState;
    use axum::http::HeaderMap;
    use vhnas_core::model::session::Session;

    /// 从请求头提取会话：优先 Bearer token，其次 Cookie。
    #[must_use]
    pub fn extract_session(state: &AppState, headers: &HeaderMap) -> Option<Session> {
        // Bearer
        if let Some(v) = headers.get(axum::http::header::AUTHORIZATION) {
            let s = v.to_str().unwrap_or("");
            if let Some(token) = s.strip_prefix("Bearer ") {
                if let Ok(u) = uuid::Uuid::parse_str(token) {
                    return state.auth.get_session(&u);
                }
            }
        }
        // Cookie: vhnas_session=<uuid>
        if let Some(v) = headers.get(axum::http::header::COOKIE) {
            let s = v.to_str().unwrap_or("");
            for pair in s.split(';') {
                let pair = pair.trim();
                if let Some(val) = pair.strip_prefix("vhnas_session=") {
                    if let Ok(u) = uuid::Uuid::parse_str(val) {
                        return state.auth.get_session(&u);
                    }
                }
            }
        }
        None
    }
}
