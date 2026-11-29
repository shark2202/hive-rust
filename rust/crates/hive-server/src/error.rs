//! The JSON error envelope shared by every handler.
//!
//! Trace: SRV-01. Parity: `framework/server/app.py::error_middleware` and the
//! `web.json_response({"error": ...}, status=...)` sites across the route
//! modules. The envelope is frozen (ADR-004): `{"error": "<message>"}`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// A handler failure rendered as the upstream JSON error envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// HTTP status the handler answers with.
    pub status: StatusCode,
    /// Client-visible message (`{"error": message}`).
    pub message: String,
}

impl ApiError {
    /// Build an error with an explicit status and message.
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    /// `400 {"error": message}`.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// `401 {"error": message}`.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }

    /// `404 {"error": message}`.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    /// `500 {"error": "Internal server error"}`.
    ///
    /// The message is deliberately generic: upstream never leaks file paths,
    /// config values or stack traces to the client (the full panic is logged
    /// server-side by [`crate::middleware::catch_panic`]).
    pub fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    }

    /// `503 {"error": message}`.
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    /// Render just the envelope body.
    pub fn body(&self) -> Value {
        json!({ "error": self.message })
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body())).into_response()
    }
}

/// Convenience alias for handlers that answer with [`ApiError`].
pub type ApiResult<T> = Result<T, ApiError>;

/// Build an error response without going through a handler return type.
pub fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    ApiError::new(status, message).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn envelope_shape_is_error_key_only() {
        let response = ApiError::bad_request("Invalid JSON body").into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(content_type.starts_with("application/json"));
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value, json!({"error": "Invalid JSON body"}));
    }

    #[tokio::test]
    async fn internal_error_never_leaks_details() {
        let response = ApiError::internal().into_response();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"], "Internal server error");
        assert_eq!(value.as_object().map(|map| map.len()), Some(1));
    }
}
