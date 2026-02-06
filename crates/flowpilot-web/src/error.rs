//! Error types for the web server.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use thiserror::Error;

/// Errors that can occur in the web layer.
#[derive(Error, Debug)]
pub enum WebError {
    /// Authentication failed.
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    /// Invalid request parameters.
    #[error("bad request: {0}")]
    BadRequest(String),

    /// Resource not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Command execution failed.
    #[error("command failed: {0}")]
    CommandFailed(String),

    /// Internal server error.
    #[error("internal error: {0}")]
    Internal(String),

    /// WebSocket error.
    #[error("websocket error: {0}")]
    WebSocket(String),
}

/// Result type alias for web operations.
pub type WebResult<T> = Result<T, WebError>;

/// Error response body.
#[derive(Debug, Serialize)]
struct ErrorResponse {
    success: bool,
    error: String,
    message: String,
}

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        let (status, error_type, message) = match &self {
            WebError::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, "unauthorized", msg.clone()),
            WebError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg.clone()),
            WebError::NotFound(msg) => (StatusCode::NOT_FOUND, "not_found", msg.clone()),
            WebError::CommandFailed(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "command_failed",
                msg.clone(),
            ),
            WebError::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                msg.clone(),
            ),
            WebError::WebSocket(msg) => (StatusCode::BAD_REQUEST, "websocket_error", msg.clone()),
        };

        let body = ErrorResponse {
            success: false,
            error: error_type.into(),
            message,
        };

        (status, Json(body)).into_response()
    }
}

impl From<flowpilot_api::ApiError> for WebError {
    fn from(err: flowpilot_api::ApiError) -> Self {
        use flowpilot_api::ApiError;
        match err {
            ApiError::NotFound(msg) => WebError::NotFound(msg),
            ApiError::InvalidParameter(msg) => WebError::BadRequest(msg),
            ApiError::NotAllowed(msg) => WebError::BadRequest(msg),
            _ => WebError::CommandFailed(err.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = WebError::Unauthorized("invalid token".into());
        assert_eq!(err.to_string(), "unauthorized: invalid token");
    }

    #[tokio::test]
    async fn test_error_into_response() {
        let err = WebError::NotFound("position xyz".into());
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
