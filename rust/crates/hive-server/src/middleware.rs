//! HTTP middleware stack.
//!
//! Trace: SRV-01. Parity: `framework/server/app.py` (`cors_middleware`,
//! `no_cache_api_middleware`, `desktop_auth_middleware`,
//! `access_log_middleware`, `error_middleware`); reference
//! `go_hive/go-hive/internal/server/app.go`.
//!
//! Composition order (outermost first) is `request id → CORS → access log →
//! desktop auth → API no-store → panic boundary → route`. That matches
//! `create_app`'s middleware list once the two port-only middlewares (request
//! id, CORS) are placed outside it.
//!
//! * **Request id** is additive (upstream has none): an inbound
//!   `X-Request-ID` survives when it is 1–128 printable ASCII bytes,
//!   otherwise a UUIDv4 is generated; the value is echoed on the response and
//!   available to handlers as [`RequestId`].
//! * **CORS** follows the upstream helper (`cors_middleware` is defined but
//!   not registered in `create_app`; SRV-01 asks for it): only
//!   `http://localhost[:port]` and `http://127.0.0.1[:port]` origins get
//!   headers, and any `OPTIONS` request answers `204` like the helper.
//! * **Access log** writes `[access] METHOD URI -> status (Nms)[ SLOW]`;
//!   non-2xx and >1 s responses are warnings, `/api/runtime-logs` polls are
//!   quiet. Query values for credentials are redacted (port hygiene; R-018).
//! * **Desktop auth** enforces `X-Hive-Token` when a token is configured;
//!   `/api/queen-mail/` bypasses it like upstream.
//! * **API no-store** stamps `Cache-Control: no-store` on `/api/` responses.
//! * **Panic boundary** answers `500 {"error": "Internal server error"}` and
//!   never leaks the panic text (upstream `error_middleware`).

use std::panic::AssertUnwindSafe;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::FutureExt;

use crate::app::AppState;
use crate::error::ApiError;

/// Runtime logs path whose successful polls are not logged (`RUNTIME_LOGS_PATH`).
pub const RUNTIME_LOGS_PATH: &str = "/api/runtime-logs";
/// Response/request correlation header.
pub const REQUEST_ID_HEADER: &str = "x-request-id";
/// CORS preflight cache lifetime (upstream `Access-Control-Max-Age`).
pub const CORS_MAX_AGE: &str = "3600";

/// Correlation id attached to the request extensions and echoed back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestId(pub String);

/// Access-log severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessLogLevel {
    /// 2xx/3xx, fast.
    Info,
    /// 4xx/5xx or slower than one second.
    Warn,
}

/// Sink for access-log lines. The default writes to stderr; tests inject a
/// capturing implementation through [`AppState::access_logger`].
pub trait AccessLogger: Send + Sync {
    /// Emit one already-formatted line.
    fn log(&self, level: AccessLogLevel, line: &str);
}

/// Default access logger (`eprintln!`, which the workspace allows).
#[derive(Clone, Copy, Debug, Default)]
pub struct StderrAccessLogger;

impl AccessLogger for StderrAccessLogger {
    fn log(&self, level: AccessLogLevel, line: &str) {
        match level {
            AccessLogLevel::Info => eprintln!("{line}"),
            AccessLogLevel::Warn => eprintln!("WARN {line}"),
        }
    }
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// Assign or preserve `X-Request-ID`.
pub async fn request_id(mut request: Request, next: Next) -> Response {
    let incoming = request
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| valid_request_id(value))
        .map(str::to_string);
    let id = incoming.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    request.extensions_mut().insert(RequestId(id.clone()));
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&id) {
        response
            .headers_mut()
            .insert(HeaderName::from_static(REQUEST_ID_HEADER), value);
    }
    response
}

/// `_is_cors_allowed`: localhost/127.0.0.1 on any port.
pub fn is_cors_allowed(origin: &str) -> bool {
    ["http://localhost", "http://127.0.0.1"]
        .iter()
        .any(|base| origin == *base || origin.starts_with(&format!("{base}:")))
}

fn apply_cors_headers(response: &mut Response, origin: &str, allowed: bool) {
    if !allowed {
        return;
    }
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Content-Type"),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static(CORS_MAX_AGE),
    );
}

/// CORS middleware scoped to localhost origins.
pub async fn cors(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let allowed = state.cors_enabled && is_cors_allowed(&origin);

    // Upstream's helper short-circuits *every* OPTIONS request with 204, even
    // for a disallowed origin (the origin then simply gets no headers).
    if state.cors_enabled && request.method() == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(&mut response, &origin, allowed);
        return response;
    }

    let mut response = next.run(request).await;
    apply_cors_headers(&mut response, &origin, allowed);
    response
}

fn sensitive_query_key(name: &str) -> bool {
    let lowered = name.to_lowercase();
    matches!(
        lowered.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "code"
            | "key"
            | "api_key"
            | "apikey"
            | "secret"
            | "client_secret"
            | "password"
            | "signature"
            | "sig"
            | "auth"
            | "jwt"
    ) || lowered.ends_with("_token")
        || lowered.ends_with("_secret")
        || lowered.ends_with("_key")
        || lowered.ends_with("-token")
        || lowered.ends_with("-secret")
        || lowered.ends_with("-key")
}

/// Replace the values of credential-bearing query parameters with `REDACTED`.
///
/// Shapes are preserved (parameter order and non-sensitive pairs stay
/// verbatim), so an access-log line remains useful for debugging without
/// copying OAuth codes or webhook secrets into logs.
pub fn redact_query(uri: &str) -> String {
    let Some((path, query)) = uri.split_once('?') else {
        return uri.to_string();
    };
    let redacted: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((key, _)) if sensitive_query_key(key) => format!("{key}=REDACTED"),
            _ => pair.to_string(),
        })
        .collect();
    format!("{path}?{}", redacted.join("&"))
}

/// Access-log middleware: `[access] METHOD URI -> status (Nms)[ SLOW]`.
pub async fn access_log(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let started = Instant::now();
    let quiet = request.uri().path() == RUNTIME_LOGS_PATH;
    let method = request.method().clone();
    let uri = redact_query(&request.uri().to_string());

    let response = next.run(request).await;

    let status = response.status();
    let elapsed = started.elapsed();
    let slow = elapsed.as_secs_f64() > 1.0;
    if quiet && status.as_u16() < 400 && !slow {
        return response;
    }
    let level = if status.as_u16() >= 400 || slow {
        AccessLogLevel::Warn
    } else {
        AccessLogLevel::Info
    };
    let slow_mark = if slow { " SLOW" } else { "" };
    state.access_logger.log(
        level,
        &format!(
            "[access] {method} {uri} -> {} ({:.0}ms){slow_mark}",
            status.as_u16(),
            elapsed.as_secs_f64() * 1000.0
        ),
    );
    response
}

/// Compare two byte strings without short-circuiting on the first mismatch.
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

/// Desktop shared-secret auth (`X-Hive-Token`), skipped when no token is set.
pub async fn desktop_auth(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(expected) = state.desktop_token.as_deref() else {
        return next.run(request).await;
    };
    if request.uri().path().starts_with("/api/queen-mail/") {
        return next.run(request).await;
    }
    let provided = request
        .headers()
        .get("x-hive-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
        return ApiError::unauthorized("unauthorized").into_response();
    }
    next.run(request).await
}

/// Stamp `Cache-Control: no-store` on every `/api/` response.
pub async fn no_cache_api(request: Request, next: Next) -> Response {
    let is_api = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    if is_api {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// Panic boundary: log the panic server-side, answer the generic JSON 500.
pub async fn catch_panic(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    match AssertUnwindSafe(next.run(request)).catch_unwind().await {
        Ok(response) => response,
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic with a non-string payload".to_string());
            state.access_logger.log(
                AccessLogLevel::Warn,
                &format!("[error_middleware] {method} {path}: {message}"),
            );
            ApiError::internal().into_response()
        }
    }
}

/// Empty-body response helper used by the static fallback and tests.
pub fn empty_response(status: StatusCode) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cors_origin_rules_match_upstream() {
        assert!(is_cors_allowed("http://localhost"));
        assert!(is_cors_allowed("http://localhost:5173"));
        assert!(is_cors_allowed("http://127.0.0.1"));
        assert!(is_cors_allowed("http://127.0.0.1:8000"));
        assert!(!is_cors_allowed("https://localhost:5173"));
        assert!(!is_cors_allowed("http://example.com"));
        assert!(!is_cors_allowed("http://localhost.evil.com"));
        assert!(!is_cors_allowed(""));
    }

    #[test]
    fn request_id_validation() {
        assert!(valid_request_id("abc-123"));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("bad id"));
        assert!(!valid_request_id(&"x".repeat(129)));
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"secret2"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn access_log_redacts_sensitive_query_values() {
        let redacted = redact_query(
            "/api/config/callback?code=one-time&state=visible&access_token=secret-value&ok=1",
        );
        assert_eq!(
            redacted,
            "/api/config/callback?code=REDACTED&state=visible&access_token=REDACTED&ok=1"
        );
    }

    #[test]
    fn access_log_keeps_uri_without_query() {
        assert_eq!(redact_query("/api/health"), "/api/health");
    }

    #[test]
    fn sensitive_key_suffixes() {
        for key in [
            "token",
            "api_key",
            "client_secret",
            "refresh_token",
            "x-api-key",
        ] {
            assert!(sensitive_query_key(key), "{key}");
        }
        for key in ["state", "page", "q", "monkey"] {
            assert!(!sensitive_query_key(key), "{key}");
        }
    }
}
