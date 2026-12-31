//! Error type shared by the relay modules and the Tauri commands.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use super::{auth::AuthError, gateway::GatewayError};

pub(super) const TRAE_U002: &str =
    "Trae 网关拒绝了本次生成请求（4011 / U002），请检查会话访问权限。";
pub(super) const TRAE_REJECTED: &str =
    "Trae 网关拒绝了本次生成请求（4011），请检查登录和访问权限。";

/// Only locally authored diagnostics may enter the desktop UI.
pub(super) fn trae_diagnostic(message: &str) -> Option<&'static str> {
    [TRAE_U002, TRAE_REJECTED, super::gateway::CERTIFICATE_ERROR]
        .into_iter()
        .find(|&known| known == message)
}

/// The native endpoint may reject the HTTP request, while Raw Chat can
/// deliver the same business code inside an HTTP 200 event stream.
pub(super) fn trae_denial(data: &serde_json::Value) -> Option<ApiError> {
    let error = data.get("error").filter(|v| v.is_object()).unwrap_or(data);
    let code = data.get("code").or_else(|| error.get("code"))?;
    if code.as_u64() != Some(4011) && code.as_str() != Some("4011") {
        return None;
    }
    let message = error
        .get("message")
        .or_else(|| error.get("msg"))
        .and_then(|s| s.as_str());
    let reason = if message.is_some_and(|m| m.contains("access_rejected [U002]")) {
        TRAE_U002
    } else {
        TRAE_REJECTED
    };
    Some(ApiError::new(StatusCode::FORBIDDEN, reason))
}

pub(super) fn trae_http_denial(status: u16, body: &str) -> Option<ApiError> {
    if status != 403 {
        return None;
    }
    trae_denial(&serde_json::from_str(body).ok()?)
}

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn membership(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "本机转接密钥无效。")
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        let message = message.into();
        // A context overflow is the caller's request being too large, not the
        // relay or the upstream failing. Reporting it as 502 makes clients
        // treat it as an outage and retry the same oversized turn forever.
        if is_context_overflow(&message) {
            return Self::new(StatusCode::BAD_REQUEST, message);
        }
        Self::new(StatusCode::BAD_GATEWAY, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

/// True when an upstream message reports the prompt exceeding the model window.
///
/// Both upstreams word this differently, so the check matches the phrases they
/// actually use rather than one fixed string.
fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context length")
        || lower.contains("context_length")
        || lower.contains("context window")
        || lower.contains("maximum context")
        || lower.contains("maximum limit")
        || lower.contains("exceeds the maximum")
        || lower.contains("too many tokens")
        || lower.contains("prompt is too long")
        || lower.contains("input is too long")
        || lower.contains("input length")
        || message.contains("上下文长度")
        || message.contains("上下文过长")
        || message.contains("超出上下文")
        || message.contains("输入过长")
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, e.to_string())
    }
}

impl From<GatewayError> for ApiError {
    fn from(e: GatewayError) -> Self {
        let status = match &e {
            GatewayError::Transport(reason) if reason == super::gateway::CERTIFICATE_ERROR => {
                return Self::upstream(reason);
            }
            GatewayError::Http { status, body } => {
                if let Some(denied) = trae_http_denial(*status, body) {
                    return denied;
                }
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            GatewayError::ModelNotFound(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::BAD_GATEWAY,
        };
        Self::new(status, e.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let kind = if self.status == StatusCode::FORBIDDEN && trae_diagnostic(&self.message).is_some() {
            "permission_error"
        } else {
            "request_error"
        };
        let body = serde_json::json!({
            "error": {"message": self.message, "type": kind}
        });
        (self.status, axum::Json(body)).into_response()
    }
}
