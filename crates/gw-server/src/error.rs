//! The single API error type and its JSON representation.

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Error returned by API handlers.
///
/// Every variant maps to a stable machine-readable `code`. Responses are
/// `{code, message, request_id}`; the request id is filled in by the request-context middleware.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The resource does not exist or is not visible to the caller.
    #[error("{0}")]
    NotFound(String),
    /// The caller is not authenticated, or its credentials were rejected.
    #[error("{0}")]
    Unauthorized(String),
    /// The caller is authenticated but not allowed.
    #[error("{0}")]
    Forbidden(String),
    /// The request is malformed or fails validation.
    #[error("{0}")]
    Validation(String),
    /// The request conflicts with the current state.
    #[error("{0}")]
    Conflict(String),
    /// A refusal with its own status and stable code, such as 403 `grant_exceeds_actor` or
    /// 409 `last_admin`, so clients can tell refusals apart.
    #[error("{message}")]
    Coded {
        /// HTTP status.
        status: StatusCode,
        /// Stable machine-readable code.
        code: &'static str,
        /// Human-readable message.
        message: String,
    },
    /// The caller exceeded a rate limit.
    #[error("too many requests")]
    RateLimited {
        /// Seconds until the caller may retry.
        retry_after_secs: Option<u64>,
    },
    /// An unexpected failure; details are logged and never returned.
    #[error("internal error")]
    Internal(#[source] anyhow::Error),
}

impl ApiError {
    /// Wrap an unexpected failure.
    pub fn internal(err: impl Into<anyhow::Error>) -> Self {
        Self::Internal(err.into())
    }

    /// A not-found error with a message.
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }

    /// The stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::Validation(_) => "validation",
            Self::Conflict(_) => "conflict",
            Self::Coded { code, .. } => code,
            Self::RateLimited { .. } => "rate_limited",
            Self::Internal(_) => "internal",
        }
    }

    /// The HTTP status for this error.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::Validation(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Coded { status, .. } => *status,
            Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// Error content attached to a response so the request-context middleware can add the request id.
#[derive(Debug, Clone)]
pub struct ErrorContent {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Human-readable message.
    pub message: String,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
    request_id: &'a str,
}

/// Render the final JSON error response for `content`, preserving the other headers.
pub fn render_error(mut response: Response, content: &ErrorContent, request_id: &str) -> Response {
    let status = response.status();
    response.headers_mut().remove(header::CONTENT_LENGTH);
    let mut json = Json(ErrorBody {
        code: content.code,
        message: &content.message,
        request_id,
    })
    .into_response();
    *json.status_mut() = status;
    for (name, value) in response.headers() {
        if name != header::CONTENT_TYPE {
            json.headers_mut().append(name.clone(), value.clone());
        }
    }
    json
}

/// Code and message for an error response that did not come from [`ApiError`], such as a timeout
/// or body-limit rejection from a middleware layer.
pub fn content_for_status(status: StatusCode) -> ErrorContent {
    let (code, message) = match status {
        StatusCode::UNAUTHORIZED => ("unauthorized", "authentication required"),
        StatusCode::FORBIDDEN => ("forbidden", "forbidden"),
        StatusCode::NOT_FOUND => ("not_found", "not found"),
        StatusCode::METHOD_NOT_ALLOWED => ("method_not_allowed", "method not allowed"),
        StatusCode::REQUEST_TIMEOUT => ("timeout", "request timed out"),
        StatusCode::PAYLOAD_TOO_LARGE => ("payload_too_large", "request body too large"),
        StatusCode::TOO_MANY_REQUESTS => ("rate_limited", "too many requests"),
        s if s.is_server_error() => ("internal", "internal error"),
        _ => ("validation", "invalid request"),
    };
    ErrorContent {
        code,
        message: message.into(),
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let message = match &self {
            Self::Internal(err) => {
                tracing::error!(error = ?err, "internal error");
                "internal error; quote the request id when reporting it".to_owned()
            }
            other => other.to_string(),
        };
        let content = ErrorContent {
            code: self.code(),
            message,
        };
        let mut response = (
            self.status(),
            Json(serde_json::json!({
                "code": content.code,
                "message": content.message,
            })),
        )
            .into_response();
        if let Self::RateLimited {
            retry_after_secs: Some(secs),
        } = &self
        {
            response.headers_mut().insert(
                header::RETRY_AFTER,
                secs.to_string()
                    .parse()
                    .unwrap_or_else(|_| header::HeaderValue::from_static("1")),
            );
        }
        response.extensions_mut().insert(content);
        response
    }
}
