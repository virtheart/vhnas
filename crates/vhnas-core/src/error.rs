//! 统一错误类型 `CoreError`。
//!
//! core 层所有可失败操作只返回 `Result<T, CoreError>`；bin 层负责把
//! 错误映射为 HTTP 状态码 + 统一响应信封。错误码分段：
//! 1xxx 认证 / 2xxx 参数 / 3xxx 存储·文件 / 9xxx 内部错误。

use std::fmt;

/// 统一错误类型。禁止在 core 层 panic（启动期 expect 除外）。
#[derive(Debug)]
pub enum CoreError {
    /// 请求参数非法（HTTP 400）
    BadRequest(String),
    /// 未登录或会话过期（HTTP 401）
    Unauthorized,
    /// 已登录但无权限 / 路径越界（HTTP 403）
    Forbidden,
    /// 资源不存在（HTTP 404）
    NotFound,
    /// 资源冲突：已存在、原位置被占用等（HTTP 409）
    Conflict(String),
    /// 文件系统 IO 错误（HTTP 500）
    Io(std::io::Error),
    /// 其他内部错误（HTTP 500）
    Internal(String),
}

impl CoreError {
    /// 统一错误码（信封 `code` 字段）。
    #[must_use]
    pub fn code(&self) -> u16 {
        match self {
            CoreError::BadRequest(_) => 2001,
            CoreError::Unauthorized => 1001,
            CoreError::Forbidden => 1003,
            CoreError::NotFound => 3001,
            CoreError::Conflict(_) => 3002,
            CoreError::Io(_) => 9001,
            CoreError::Internal(_) => 9002,
        }
    }

    /// 建议的 HTTP 状态码。
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            CoreError::BadRequest(_) => 400,
            CoreError::Unauthorized => 401,
            CoreError::Forbidden => 403,
            CoreError::NotFound => 404,
            CoreError::Conflict(_) => 409,
            CoreError::Io(_) | CoreError::Internal(_) => 500,
        }
    }

    /// 面向用户的人类可读消息（信封 `message` 字段）。
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            CoreError::BadRequest(msg) => format!("请求无效：{msg}"),
            CoreError::Unauthorized => "未登录或会话已过期".to_string(),
            CoreError::Forbidden => "无权访问该资源".to_string(),
            CoreError::NotFound => "资源不存在".to_string(),
            CoreError::Conflict(msg) => format!("资源冲突：{msg}"),
            CoreError::Io(e) => format!("文件读写失败：{e}"),
            CoreError::Internal(msg) => format!("内部错误：{msg}"),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code(), self.message())
    }
}

impl std::error::Error for CoreError {}

impl From<std::io::Error> for CoreError {
    fn from(e: std::io::Error) -> Self {
        CoreError::Io(e)
    }
}

/// russh 协议栈错误（仅 feature sftp/smb 的 SSH 层使用）→ Internal。
#[cfg(feature = "sftp")]
impl From<russh::Error> for CoreError {
    fn from(e: russh::Error) -> Self {
        CoreError::Internal(format!("SSH 协议错误：{e}"))
    }
}

/// 把任意 `Display` 错误统一包装为 `CoreError::Internal` 的便捷函数，
/// 主要用于 redb 等第三方错误类型的转换。
pub(crate) fn map_internal<T, E: fmt::Display>(r: Result<T, E>) -> Result<T, CoreError> {
    r.map_err(|e| CoreError::Internal(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_status_mapping() {
        assert_eq!(CoreError::BadRequest("x".into()).code(), 2001);
        assert_eq!(CoreError::Unauthorized.status(), 401);
        assert_eq!(CoreError::Forbidden.status(), 403);
        assert_eq!(CoreError::NotFound.code(), 3001);
        assert_eq!(CoreError::Conflict("y".into()).status(), 409);
        assert_eq!(
            CoreError::Io(std::io::Error::other("io")).status(),
            500
        );
        assert_eq!(CoreError::Internal("z".into()).code(), 9002);
    }
}
