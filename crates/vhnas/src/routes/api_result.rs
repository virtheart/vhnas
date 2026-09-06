//! API 响应信封与错误映射（统一 {code, data, message}）。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use vhnas_core::CoreError;

/// 成功响应。
pub fn ok<T: Serialize>(data: T) -> Response {
    (
        StatusCode::OK,
        Json(Envelope {
            code: 0,
            data: Some(data),
            message: "ok".to_string(),
        }),
    )
        .into_response()
}

/// 错误响应（CoreError → 状态码 + 信封）。
pub fn err(e: &CoreError) -> Response {
    let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        status,
        Json(Envelope::<()> {
            code: i64::from(e.code()),
            data: None,
            message: e.message(),
        }),
    )
        .into_response()
}

/// 统一响应信封。
#[derive(Serialize)]
pub struct Envelope<T> {
    pub code: i64,
    pub data: Option<T>,
    pub message: String,
}

/// 把 Result<T, CoreError> 转成响应。
pub fn wrap<T: Serialize>(r: Result<T, CoreError>) -> Response {
    match r {
        Ok(v) => ok(v),
        Err(e) => err(&e),
    }
}
