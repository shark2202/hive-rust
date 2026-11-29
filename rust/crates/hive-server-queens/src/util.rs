//! Small shared helpers: responses, JSON-body parsing, path validation.
//!
//! Trace: SRV-04/06/09. Parity notes live on each helper; the security
//! requirement (R-016) is stricter than upstream for ids that reach the
//! filesystem and is marked `Parity-exempt`.

use std::collections::HashMap;

use axum::Json;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use hive_server::ApiError;
use serde_json::{Map, Value, json};

/// A JSON response with an explicit status.
pub fn json(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

/// `200 OK` JSON.
pub fn ok(value: Value) -> Response {
    json(StatusCode::OK, value)
}

/// `201 Created` JSON.
pub fn created(value: Value) -> Response {
    json(StatusCode::CREATED, value)
}

/// `400 {"error": message}`.
pub fn bad_request(message: impl Into<String>) -> Response {
    ApiError::bad_request(message).into_response()
}

/// `404 {"error": message}`.
pub fn not_found(message: impl Into<String>) -> Response {
    ApiError::not_found(message).into_response()
}

/// `409 {"error": message}`.
pub fn conflict(message: impl Into<String>) -> Response {
    ApiError::new(StatusCode::CONFLICT, message).into_response()
}

/// `403 {"error": message}`.
pub fn forbidden(message: impl Into<String>) -> Response {
    ApiError::new(StatusCode::FORBIDDEN, message).into_response()
}

/// `500 {"error": message}`.
///
/// Used only for failures upstream renders with an explicit message; generic
/// internals use [`ApiError::internal`] (never leaking paths).
pub fn internal_with(message: impl Into<String>) -> Response {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
}

/// `503 {"error": reason}` for an operation whose runtime is not wired here.
pub fn unavailable(reason: impl Into<String>) -> Response {
    ApiError::service_unavailable(reason).into_response()
}

/// Parse a request body as a JSON object.
///
/// Parity: `await request.json()` followed by an `isinstance(body, dict)`
/// check, except the caller picks the message for a non-object body.
pub fn parse_object(
    bytes: &Bytes,
    non_object_message: &str,
) -> Result<Map<String, Value>, Response> {
    let value = parse_json(bytes)?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(bad_request(non_object_message)),
    }
}

/// Parse a request body as any JSON value.
///
/// An empty or malformed body is upstream's `Invalid JSON body` 400.
pub fn parse_json(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Err(bad_request("Invalid JSON body"));
    }
    serde_json::from_slice(bytes).map_err(|_| bad_request("Invalid JSON body"))
}

/// Parse a body that upstream reads only when one is present.
///
/// `can_read_body` is false for an empty body, which upstream treats as `{}`;
/// a present but malformed body still answers `Invalid JSON body`.
pub fn parse_json_or_empty(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    parse_json(bytes)
}

/// `{"error": "Invalid JSON body"}`.
pub fn invalid_json() -> Response {
    bad_request("Invalid JSON body")
}

/// Query string as a map. Repeated keys keep the last value, which matches
/// aiohttp's `query.get` for the single-valued parameters used here.
pub type QueryMap = HashMap<String, String>;

/// Value of a string field, or `None` when absent/non-string.
pub fn str_field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

/// Python `str(value)` for the scalars these routes read.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// Python truthiness for JSON values (used by `x or default` fallbacks).
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Whether the value is a non-empty string (Python `if text:`).
pub fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// Validate a colony id: non-empty, ≤64 chars, `[a-z0-9_]+`.
///
/// Parity: `routes_colonies.py::_validate_colony_id`.
pub fn validate_colony_id(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("colony name is required");
    }
    if name.chars().count() > 64 {
        return Err("colony name too long (max 64 chars)");
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
    {
        return Err("colony name must match [a-z0-9_]+");
    }
    Ok(())
}

/// Validate a path segment that will be joined into a destination directory.
///
/// Parity: `routes_colonies.py::_validate_session_segment`, and also rejects
/// `.`/`..`/separators explicitly (R-016: traversal must fail closed).
pub fn validate_session_segment(segment: &str, label: &str) -> Result<(), String> {
    if segment.is_empty() {
        return Err(format!("{label} is required"));
    }
    if segment.chars().count() > 128 {
        return Err(format!("{label} too long (max 128 chars)"));
    }
    if !segment
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(format!("{label} must match [a-zA-Z0-9_-]+"));
    }
    Ok(())
}

/// A session id used in a URL path: no separators, no `..`, no NUL.
///
/// Parity: `app.py::safe_path_segment`; rejects the same values plus any
/// non-ASCII byte so a crafted id can never name an on-disk directory
/// (R-016).
pub fn validate_path_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
}

/// Worker ids are `[A-Za-z0-9_-]+` (upstream `_WORKER_ID_RE`).
pub fn validate_worker_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// A safe queen id for this crate's filesystem joins.
///
/// Upstream's profile routes do not validate the id before joining it to
/// `QUEENS_DIR` (a traversal hole). This crate refuses it instead.
/// Parity-exempt: security hardening (R-016).
pub fn validate_queen_id(value: &str) -> bool {
    hive_queen::is_valid_queen_id(value)
}

/// A safe MCP server name (no separators; the registry treats names as keys).
pub fn validate_mcp_name(value: &str) -> bool {
    !value.trim().is_empty()
        && !value.contains('/')
        && !value.contains('\\')
        && value != "."
        && value != ".."
        && !value.contains('\0')
}

/// `str.strip()` for the fields these handlers trim.
pub fn py_strip(value: &str) -> &str {
    value.trim()
}

/// `int(time.time() * 1000)` for prompt ids.
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Decimal seconds since the epoch (`time.time()` / `st_mtime`).
pub fn now_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as f64 / 1_000_000_000.0)
        .unwrap_or(0.0)
}
