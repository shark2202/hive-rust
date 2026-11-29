//! Small response helpers.
//!
//! Trace: SRV-04/SRV-07. Upstream answers with `web.json_response(value,
//! status=...)`; the frozen error envelope is `{"error": "<message>"}`
//! (ADR-004). Handlers return whole [`Response`] values so the same helper
//! covers successes, the `signed_out` 401, the 409 conflict sibling fields and
//! the generic 502.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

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

/// Parse a request body that must be a JSON object.
///
/// Returns `None` for malformed JSON **and** for any non-object value; every
/// caller maps that to the upstream `400 invalid JSON body`.
pub fn parse_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn parse_object_rejects_non_objects() {
        assert!(parse_object(b"{\"a\":1}").is_some());
        assert!(parse_object(b"[1]").is_none());
        assert!(parse_object(b"null").is_none());
        assert!(parse_object(b"not json").is_none());
        assert!(parse_object(b"").is_none());
    }

    #[tokio::test]
    async fn error_helper_shape() {
        let response = bad_request("nope");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value, json!({"error": "nope"}));
    }
}
