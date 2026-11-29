//! JSON response helpers.
//!
//! Upstream answers every route with `web.json_response(...)`; the error
//! envelope is the frozen `{"error": "<message>"}` shape (ADR-004). Some
//! handlers add sibling fields next to `error` (the recoverable-decryption 409
//! and the read-only-store 503), so responses are built as values rather than
//! through [`hive_server::ApiError`].

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// `Json(value)` with an explicit status.
pub fn json(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

/// `{"error": message}` with an explicit status.
pub fn error(status: StatusCode, message: impl Into<String>) -> Response {
    json(status, json!({"error": message.into()}))
}

/// `400 {"error": message}`.
pub fn bad_request(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, message)
}

/// `404 {"error": message}`.
pub fn not_found(message: impl Into<String>) -> Response {
    error(StatusCode::NOT_FOUND, message)
}

/// `500 {"error": "Internal server error"}` (never leaks details).
pub fn internal() -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
}

/// `503 {"error": message}`.
pub fn service_unavailable(message: impl Into<String>) -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, message)
}

/// Parse a request body as a JSON value; `None` for malformed JSON.
pub fn parse_json(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}
