//! 轻量请求日志中间件（约 30 行，替代 tower-http TraceLayer）。

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use std::time::Instant;

/// axum 中间件函数：记录 method / path / 耗时 / status。
pub async fn log_middleware(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let start = Instant::now();
    let res = next.run(req).await;
    let elapsed = start.elapsed();
    tracing::info!(
        target: "vhnas::http",
        "{} {} → {} ({}ms)",
        method,
        path,
        res.status().as_u16(),
        elapsed.as_millis()
    );
    res
}
