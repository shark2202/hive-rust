//! Native HTTP request construction, policy errors and bounded rendering.
//!
//! Trace: RT-22. Reference: `go_hive/go-hive/internal/nativehttp`
//! (`nativehttp.go`, `request.go`, `response.go`, `redact.go`, `config.go`).
//! Upstream has no Python module for this family, so the Go package is the
//! behavioural oracle.
//!
//! Scope: URL normalisation, body construction (raw/JSON/form/multipart),
//! auth headers, outbound header defaults, redaction, error classification and
//! inline response rendering (UTF-8/base64, charset, size cap).
//!
//! Deliberately not ported (they need a session root or extra dependencies):
//! response spill files, the on-disk/redirect cookie jar, proxy/TLS overrides,
//! retry loops and SHA-256 digests. An oversized body is surfaced as
//! `response_too_large` rather than silently truncated/spooled (R-021: no fake
//! success).
//!
//! All transport goes through [`HttpTransport`]; tests use a fake or a local
//! loopback server, never the public internet.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

/// Frozen tool names.
pub const TOOL_REQUEST: &str = "http_request";
pub const TOOL_DOWNLOAD: &str = "http_download";
pub const TOOL_UPLOAD: &str = "http_upload";

/// Closed error-kind set (callers must not invent values).
pub const ERR_INVALID_INPUT: &str = "invalid_input";
pub const ERR_PATH_NOT_ABSOLUTE: &str = "path_not_absolute";
pub const ERR_PATH_ESCAPE: &str = "path_escape";
pub const ERR_CONFIG_DISABLED: &str = "config_disabled";
pub const ERR_SSRF_BLOCKED: &str = "ssrf_blocked";
pub const ERR_DNS_FAILED: &str = "dns_failed";
pub const ERR_CONNECT_FAILED: &str = "connect_failed";
pub const ERR_TLS_FAILED: &str = "tls_failed";
pub const ERR_PROXY_FAILED: &str = "proxy_failed";
pub const ERR_TIMEOUT: &str = "timeout";
pub const ERR_TOO_MANY_REDIRECTS: &str = "too_many_redirects";
pub const ERR_HTTPS_DOWNGRADE: &str = "https_downgrade_blocked";
pub const ERR_RESPONSE_TOO_LARGE: &str = "response_too_large";
pub const ERR_REQUEST_TOO_LARGE: &str = "request_too_large";
pub const ERR_WRITE_FAILED: &str = "write_failed";
pub const ERR_READ_FAILED: &str = "read_failed";
pub const ERR_CHECKSUM_MISMATCH: &str = "checksum_mismatch";
pub const ERR_COOKIE_JAR_INVALID: &str = "cookie_jar_invalid";
pub const ERR_HTTP_STATUS: &str = "http_status";

/// Built-in policy limits.
pub const DEFAULT_MAX_INLINE_BYTES: i64 = 64 << 10;
pub const DEFAULT_MAX_RESPONSE_BYTES: i64 = 16 << 20;
pub const DEFAULT_MAX_UPLOAD_BYTES: i64 = 1 << 30;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Reference default user agent.
pub const DEFAULT_USER_AGENT: &str = "hive-go/1.0 (+https://github.com/shark2202/go_hive)";
const REDACTED: &str = "[redacted]";

/// Default query keys whose values are hidden in URLs.
pub const DEFAULT_REDACT_QUERY_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "api_key",
    "key",
    "secret",
    "password",
    "sig",
    "signature",
];

/// Errors raised while constructing or rendering a request.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum NativeHttpError {
    #[error("url is required")]
    UrlRequired,
    #[error("invalid URL: missing hostname")]
    MissingHostname,
    #[error("invalid URL: only http and https are allowed")]
    UnsupportedScheme,
    #[error("{0}")]
    InvalidUrl(String),
    #[error("{0}")]
    Body(String),
    #[error("request body {actual} bytes exceeds max_upload_bytes {max}")]
    RequestTooLarge { actual: i64, max: i64 },
    #[error("unsupported auth type {0:?}")]
    UnsupportedAuth(String),
    #[error("response exceeds max_bytes ({0})")]
    ResponseTooLarge(i64),
    /// Transport failure already classified by the transport.
    #[error("{message}")]
    Transport { kind: String, message: String },
    #[error("read response: {0}")]
    Read(String),
}

impl NativeHttpError {
    /// The closed error kind.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::UrlRequired
            | Self::MissingHostname
            | Self::UnsupportedScheme
            | Self::InvalidUrl(_)
            | Self::Body(_)
            | Self::UnsupportedAuth(_) => ERR_INVALID_INPUT,
            Self::RequestTooLarge { .. } => ERR_REQUEST_TOO_LARGE,
            Self::ResponseTooLarge(_) => ERR_RESPONSE_TOO_LARGE,
            Self::Transport { kind, .. } => match kind.as_str() {
                ERR_INVALID_INPUT => ERR_INVALID_INPUT,
                ERR_DNS_FAILED => ERR_DNS_FAILED,
                ERR_TLS_FAILED => ERR_TLS_FAILED,
                ERR_PROXY_FAILED => ERR_PROXY_FAILED,
                ERR_TIMEOUT => ERR_TIMEOUT,
                ERR_TOO_MANY_REDIRECTS => ERR_TOO_MANY_REDIRECTS,
                ERR_HTTPS_DOWNGRADE => ERR_HTTPS_DOWNGRADE,
                ERR_READ_FAILED => ERR_READ_FAILED,
                ERR_REQUEST_TOO_LARGE => ERR_REQUEST_TOO_LARGE,
                _ => ERR_CONNECT_FAILED,
            },
            Self::Read(_) => ERR_READ_FAILED,
        }
    }

    /// `(error_kind, message)` as rendered in the result envelope.
    pub fn kind_and_message(&self) -> (&'static str, String) {
        (self.kind(), self.to_string())
    }
}

/// One authorization helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    Basic { username: String, password: String },
    Bearer { token: String },
}

/// One in-memory multipart file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultipartFile {
    pub content: Vec<u8>,
    pub filename: String,
    pub content_type: String,
}

/// Inline multipart body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Multipart {
    pub fields: Vec<(String, String)>,
    pub files: Vec<(String, MultipartFile)>,
}

/// One outbound request.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub url: String,
    pub method: String,
    /// Query pairs merged into the URL.
    pub query: Vec<(String, String)>,
    /// Replace the URL's existing query instead of merging.
    pub replace_query: bool,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub json: Option<Value>,
    pub form: Option<Vec<(String, String)>>,
    pub multipart: Option<Multipart>,
    pub auth: Option<Auth>,
    pub timeout: Option<Duration>,
    pub fail_on_http_error: bool,
}

/// Inline-vs-error response handling. File spooling is out of scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResponseMode {
    #[default]
    Auto,
    Inline,
}

/// Response visibility and size controls.
#[derive(Clone, Debug)]
pub struct ResponseOptions {
    pub mode: ResponseMode,
    pub max_inline_bytes: i64,
    pub max_bytes: i64,
    pub include_headers: bool,
    pub include_body: bool,
    pub include_cookies: bool,
}

impl Default for ResponseOptions {
    fn default() -> Self {
        Self {
            mode: ResponseMode::Auto,
            max_inline_bytes: 0,
            max_bytes: 0,
            include_headers: false,
            include_body: true,
            include_cookies: false,
        }
    }
}

/// Shared result envelope (the subset this crate renders).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct HttpResponse {
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub final_url: String,
    pub method: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub http_version: String,
    pub status: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status_text: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_encoding: Option<String>,
    pub body_bytes: i64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, Vec<String>>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
}

impl HttpResponse {
    fn failure(kind: &str, message: String) -> Self {
        Self {
            ok: false,
            error: Some(message),
            error_kind: Some(kind.to_string()),
            ..Self::default()
        }
    }
}

/// A request ready for a transport.
#[derive(Clone, Debug)]
pub struct BuiltRequest {
    pub method: String,
    pub url: reqwest::Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

/// Raw reply from a transport.
#[derive(Clone, Debug, Default)]
pub struct HttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub http_version: String,
    pub final_url: String,
}

/// Transport failure with an optional pre-classified kind.
#[derive(Clone, Debug, Default)]
pub struct TransportFailure {
    pub kind: Option<String>,
    pub message: String,
}

impl TransportFailure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            kind: None,
            message: message.into(),
        }
    }

    pub fn classified(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: Some(kind.to_string()),
            message: message.into(),
        }
    }
}

/// Network seam.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn execute(&self, request: BuiltRequest) -> Result<HttpReply, TransportFailure>;
}

/// Production `reqwest` transport.
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn execute(&self, request: BuiltRequest) -> Result<HttpReply, TransportFailure> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|error| TransportFailure::classified(ERR_INVALID_INPUT, error.to_string()))?;
        let mut builder = self
            .client
            .request(method, request.url)
            .timeout(request.timeout);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let response = builder.send().await.map_err(|error| {
            let (kind, message) = classify_reqwest_error(&error);
            TransportFailure {
                kind: Some(kind.to_string()),
                message,
            }
        })?;
        let status = response.status().as_u16();
        let http_version = format!("{:?}", response.version());
        let final_url = response.url().to_string();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response
            .bytes()
            .await
            .map_err(|error| TransportFailure::classified(ERR_READ_FAILED, error.to_string()))?
            .to_vec();
        Ok(HttpReply {
            status,
            headers,
            body,
            http_version,
            final_url,
        })
    }
}

/// Normalise a URL: trim, default the scheme to https, require http(s), merge
/// query pairs.
///
/// Parity: `nativehttp/request.go::normalizeURL`.
pub fn normalize_url(
    raw: &str,
    query: &[(String, String)],
    replace_query: bool,
) -> Result<reqwest::Url, NativeHttpError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(NativeHttpError::UrlRequired);
    }
    // An explicit scheme is only accepted when it is http(s); otherwise a URL
    // like `ftp://host/file` would be rewritten to `https://ftp://host/file`
    // and silently treated as host "ftp".
    if let Some((scheme, _)) = raw.split_once("://")
        && is_explicit_scheme(scheme)
        && !scheme.eq_ignore_ascii_case("http")
        && !scheme.eq_ignore_ascii_case("https")
    {
        return Err(NativeHttpError::UnsupportedScheme);
    }
    let lower = raw.to_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    // `url` treats `https:///path` as host "path"; upstream's authority parser
    // reports a missing hostname instead.
    if let Some((_, authority)) = with_scheme.split_once("://")
        && (authority.is_empty() || authority.starts_with('/'))
    {
        return Err(NativeHttpError::MissingHostname);
    }
    let mut url = reqwest::Url::parse(&with_scheme)
        .map_err(|error| NativeHttpError::InvalidUrl(error.to_string()))?;
    if url.host_str().is_none_or(str::is_empty) {
        return Err(NativeHttpError::MissingHostname);
    }
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(NativeHttpError::UnsupportedScheme),
    }
    if !query.is_empty() {
        let mut pairs: Vec<(String, String)> = if replace_query {
            Vec::new()
        } else {
            url.query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        };
        pairs.extend(query.iter().cloned());
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    Ok(url)
}

fn is_explicit_scheme(candidate: &str) -> bool {
    let mut characters = candidate.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
}

struct BuiltBody {
    bytes: Option<Vec<u8>>,
    content_type: Option<String>,
}

/// Build exactly one body source; a conflict is `invalid_input`.
///
/// Parity: `nativehttp/request.go::buildBody`.
fn build_body(request: &Request) -> Result<BuiltBody, NativeHttpError> {
    let sources = usize::from(request.body.is_some())
        + usize::from(request.json.is_some())
        + usize::from(request.form.is_some())
        + usize::from(request.multipart.is_some());
    if sources > 1 {
        return Err(NativeHttpError::Body(
            "body, json, form and multipart are mutually exclusive".into(),
        ));
    }
    if let Some(json) = &request.json {
        let bytes = serde_json::to_vec(json)
            .map_err(|error| NativeHttpError::Body(format!("encode json body: {error}")))?;
        return Ok(BuiltBody {
            bytes: Some(bytes),
            content_type: Some("application/json".into()),
        });
    }
    if let Some(form) = &request.form {
        return Ok(BuiltBody {
            bytes: Some(form_encode(form).into_bytes()),
            content_type: Some("application/x-www-form-urlencoded".into()),
        });
    }
    if let Some(multipart) = &request.multipart {
        let boundary = format!("hive-{}", uuid::Uuid::new_v4().simple());
        let mut body = Vec::new();
        for (name, value) in &multipart.fields {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            );
            body.extend_from_slice(value.as_bytes());
            body.extend_from_slice(b"\r\n");
        }
        for (field, file) in &multipart.files {
            let filename = sanitize_filename(if file.filename.is_empty() {
                field
            } else {
                &file.filename
            });
            let content_type = if file.content_type.is_empty() {
                "application/octet-stream"
            } else {
                &file.content_type
            };
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
            body.extend_from_slice(&file.content);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        return Ok(BuiltBody {
            bytes: Some(body),
            content_type: Some(format!("multipart/form-data; boundary={boundary}")),
        });
    }
    Ok(BuiltBody {
        bytes: request.body.clone(),
        content_type: None,
    })
}

fn sanitize_filename(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let name = name.replace('\0', "");
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        "upload.bin".to_string()
    } else {
        name.to_string()
    }
}

fn form_encode(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", form_escape(key), form_escape(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn form_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Build the transport request: method, URL, headers, auth and body.
///
/// Parity: `nativehttp/request.go::buildHTTPRequest`.
pub fn build_request(
    request: &Request,
    user_agent: &str,
    max_upload_bytes: i64,
) -> Result<BuiltRequest, NativeHttpError> {
    let target = normalize_url(&request.url, &request.query, request.replace_query)?;
    let method = {
        let method = request.method.trim().to_uppercase();
        if method.is_empty() {
            "GET".to_string()
        } else {
            method
        }
    };
    let body = build_body(request)?;
    if let Some(bytes) = &body.bytes
        && bytes.len() as i64 > max_upload_bytes
    {
        return Err(NativeHttpError::RequestTooLarge {
            actual: bytes.len() as i64,
            max: max_upload_bytes,
        });
    }
    let mut headers = request.headers.clone();
    if !has_header(&headers, "user-agent") && !user_agent.is_empty() {
        headers.push(("User-Agent".into(), user_agent.to_string()));
    }
    if let Some(content_type) = &body.content_type
        && !has_header(&headers, "content-type")
    {
        headers.push(("Content-Type".into(), content_type.clone()));
    }
    if let Some(auth) = &request.auth
        && !has_header(&headers, "authorization")
    {
        match auth {
            Auth::Basic { username, password } => headers.push((
                "Authorization".into(),
                format!(
                    "Basic {}",
                    base64_encode(format!("{username}:{password}").as_bytes())
                ),
            )),
            Auth::Bearer { token } => {
                headers.push(("Authorization".into(), format!("Bearer {token}")));
            }
        }
    }
    let timeout = request.timeout.unwrap_or(DEFAULT_TIMEOUT).min(MAX_TIMEOUT);
    Ok(BuiltRequest {
        method,
        url: target,
        headers,
        body: body.bytes,
        timeout,
    })
}

fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers
        .iter()
        .any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
}

/// Strip userinfo and hide configured query values. For display/logs, not
/// replay.
///
/// Parity: `nativehttp/redact.go::RedactURL`.
pub fn redact_url(raw: &str, keys: &[String]) -> String {
    let Ok(mut url) = reqwest::Url::parse(raw.trim()) else {
        return raw.to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(key, value)| {
            if redact_key(&key, keys) {
                (key.into_owned(), REDACTED.to_string())
            } else {
                (key.into_owned(), value.into_owned())
            }
        })
        .collect();
    url.query_pairs_mut().clear().extend_pairs(pairs);
    url.to_string()
}

/// Copy response headers with sensitive values hidden. Set-Cookie is hidden
/// unless `include_cookies`; the copy is bounded.
///
/// Parity: `nativehttp/redact.go::RedactHeaders`.
pub fn redact_headers(
    headers: &[(String, String)],
    include_cookies: bool,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut total = 0usize;
    for (name, value) in headers {
        if out.len() >= 100 {
            out.insert("x-hive-headers-truncated".into(), vec!["true".into()]);
            break;
        }
        total += name.len() + value.len();
        if total > 64 << 10 {
            out.insert("x-hive-headers-truncated".into(), vec!["true".into()]);
            break;
        }
        let lower = name.to_lowercase();
        let stored = if lower == "set-cookie" && !include_cookies {
            REDACTED.to_string()
        } else {
            value.clone()
        };
        out.entry(lower).or_default().push(stored);
    }
    out
}

fn redact_key(key: &str, keys: &[String]) -> bool {
    let lower = key.trim().to_lowercase();
    keys.iter().any(|candidate| {
        let candidate = candidate.trim().to_lowercase();
        !candidate.is_empty() && (lower == candidate || lower.contains(&candidate))
    })
}

/// Extract the response charset (lowercased), defaulting `text/*` to utf-8.
///
/// Parity: `nativehttp/response.go::charsetOf`.
pub fn charset_of(content_type: &str) -> Option<String> {
    if content_type.trim().is_empty() {
        return None;
    }
    let lower = content_type.to_lowercase();
    for parameter in lower.split(';').skip(1) {
        let parameter = parameter.trim();
        if let Some(value) = parameter.strip_prefix("charset=") {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    if lower.starts_with("text/") {
        return Some("utf-8".into());
    }
    None
}

/// HTTP status text for the common codes; empty otherwise.
pub fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// Classify a transport error message into the closed kind set.
///
/// Parity: `nativehttp/client.go::classifyError` (text branches; typed error
/// inspection lives in [`classify_reqwest_error`]).
pub fn classify_error_text(message: &str) -> (&'static str, String) {
    let lower = message.to_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
        return (ERR_TIMEOUT, "Request timed out".into());
    }
    if lower.contains("max_bytes") {
        return (ERR_REQUEST_TOO_LARGE, message.to_string());
    }
    if lower.contains("too many redirects") {
        return (ERR_TOO_MANY_REDIRECTS, "Too many redirects".into());
    }
    if lower.contains("redirect loop") {
        return (ERR_TOO_MANY_REDIRECTS, "Redirect loop detected".into());
    }
    if lower.contains("https to http") {
        return (
            ERR_HTTPS_DOWNGRADE,
            "Refused redirect from https to http".into(),
        );
    }
    if lower.contains("proxy") {
        return (
            ERR_PROXY_FAILED,
            format!("Proxy connection failed: {message}"),
        );
    }
    if lower.contains("tls") || lower.contains("certificate") {
        return (ERR_TLS_FAILED, format!("TLS handshake failed: {message}"));
    }
    if lower.contains("dns")
        || lower.contains("no such host")
        || lower.contains("server misbehaving")
    {
        return (ERR_DNS_FAILED, format!("DNS resolution failed: {message}"));
    }
    (ERR_CONNECT_FAILED, format!("Request failed: {message}"))
}

fn classify_reqwest_error(error: &reqwest::Error) -> (&'static str, String) {
    if error.is_timeout() {
        return (ERR_TIMEOUT, "Request timed out".into());
    }
    if error.is_redirect() {
        return (ERR_TOO_MANY_REDIRECTS, "Too many redirects".into());
    }
    if error.is_decode() || error.is_body() {
        return (ERR_READ_FAILED, format!("read response: {error}"));
    }
    if error.is_builder() {
        return (ERR_INVALID_INPUT, error.to_string());
    }
    classify_error_text(&error.to_string())
}

/// Render a response body inline: UTF-8 text or base64 for binary data.
///
/// Parity: `nativehttp/response.go::readResponse` (inline subset).
pub fn read_response(
    status: u16,
    headers: &[(String, String)],
    body: Vec<u8>,
    options: &ResponseOptions,
    max_response_bytes: i64,
    max_inline_bytes: i64,
) -> Result<HttpResponse, NativeHttpError> {
    let content_type = header_value(headers, "content-type");
    let mut response = HttpResponse {
        status,
        status_text: status_text(status).to_string(),
        ok: (200..300).contains(&status),
        content_type: content_type.clone(),
        charset: content_type
            .as_deref()
            .and_then(charset_of)
            .filter(|value| !value.is_empty()),
        ..HttpResponse::default()
    };
    if options.include_headers {
        response.headers = redact_headers(headers, options.include_cookies);
    }
    if !options.include_body {
        return Ok(response);
    }
    let max_bytes = if options.max_bytes > 0 {
        options.max_bytes
    } else {
        max_response_bytes
    };
    if body.len() as i64 > max_bytes {
        return Err(NativeHttpError::ResponseTooLarge(max_bytes));
    }
    let inline = if options.max_inline_bytes > 0 {
        options.max_inline_bytes
    } else {
        max_inline_bytes
    };
    let binary = is_binary(&body, content_type.as_deref());
    let mut rendered = body.clone();
    let mut truncated = false;
    if body.len() as i64 > inline {
        if binary {
            // No spill file in this subset: report the cap rather than return a
            // silently truncated binary payload.
            return Err(NativeHttpError::ResponseTooLarge(inline));
        }
        let mut boundary = inline.max(0) as usize;
        while boundary > 0 && !is_char_boundary(&body, boundary) {
            boundary -= 1;
        }
        rendered.truncate(boundary);
        truncated = true;
    }
    response.body_bytes = body.len() as i64;
    response.truncated = truncated;
    if binary || std::str::from_utf8(&rendered).is_err() {
        response.body = Some(base64_encode(&rendered));
        response.body_encoding = Some("base64".into());
    } else {
        response.body = Some(String::from_utf8_lossy(&rendered).into_owned());
        response.body_encoding = Some("utf8".into());
    }
    Ok(response)
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

fn is_char_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || index >= bytes.len() || (bytes[index] & 0b1100_0000) != 0b1000_0000
}

/// Binary sniffing: NUL bytes, known magic numbers, or invalid UTF-8.
///
/// Parity: `nativehttp/response.go::isBinary` (magic sniff + UTF-8 check).
fn is_binary(data: &[u8], content_type: Option<&str>) -> bool {
    if data.is_empty() {
        return false;
    }
    if data.contains(&0) {
        return true;
    }
    let magic = [
        b"\x89PNG".as_slice(),
        b"\xFF\xD8\xFF".as_slice(),
        b"GIF8".as_slice(),
        b"%PDF".as_slice(),
        b"PK\x03\x04".as_slice(),
        b"\x1F\x8B".as_slice(),
    ];
    if magic.iter().any(|prefix| data.starts_with(prefix)) {
        return true;
    }
    let lower = content_type.unwrap_or("").to_lowercase();
    if lower.starts_with("text/") {
        return false;
    }
    for marker in [
        "json",
        "xml",
        "javascript",
        "x-www-form-urlencoded",
        "graphql",
        "svg",
    ] {
        if lower.contains(marker) {
            return false;
        }
    }
    for prefix in [
        "image/",
        "audio/",
        "video/",
        "application/pdf",
        "application/zip",
        "application/gzip",
        "application/x-tar",
        "application/wasm",
        "application/octet-stream",
        "application/x-binary",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    std::str::from_utf8(data).is_err()
}

/// Standard base64 with padding (no extra dependency).
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (a << 16) | (b << 8) | c;
        out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Native HTTP client: builds, sends (through the injected transport) and
/// renders one request.
pub struct NativeHttpClient {
    transport: Arc<dyn HttpTransport>,
    user_agent: String,
    max_upload_bytes: i64,
    max_response_bytes: i64,
    max_inline_bytes: i64,
    redact_query_keys: Vec<String>,
}

impl NativeHttpClient {
    pub fn new() -> Self {
        Self::with_transport(Arc::new(ReqwestTransport::new()))
    }

    pub fn with_transport(transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            user_agent: DEFAULT_USER_AGENT.to_string(),
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            max_inline_bytes: DEFAULT_MAX_INLINE_BYTES,
            redact_query_keys: DEFAULT_REDACT_QUERY_KEYS
                .iter()
                .map(|key| (*key).to_string())
                .collect(),
        }
    }

    pub fn with_max_upload_bytes(mut self, limit: i64) -> Self {
        self.max_upload_bytes = limit;
        self
    }

    pub fn with_max_response_bytes(mut self, limit: i64) -> Self {
        self.max_response_bytes = limit;
        self
    }

    /// Execute one request; construction/send/render failures become a result
    /// envelope with `ok=false` and an `error_kind`.
    pub async fn execute(&self, request: &Request, options: &ResponseOptions) -> HttpResponse {
        let built = match build_request(request, &self.user_agent, self.max_upload_bytes) {
            Ok(built) => built,
            Err(error) => {
                let (kind, message) = error.kind_and_message();
                return HttpResponse::failure(kind, message);
            }
        };
        let request_url = built.url.to_string();
        let method = built.method.clone();
        let reply = match self.transport.execute(built).await {
            Ok(reply) => reply,
            Err(failure) => {
                let (kind, message) = match failure.kind {
                    Some(kind) => {
                        let message = match kind.as_str() {
                            ERR_TIMEOUT => "Request timed out".to_string(),
                            _ => failure.message,
                        };
                        (kind, message)
                    }
                    None => {
                        let (kind, message) = classify_error_text(&failure.message);
                        (kind.to_string(), message)
                    }
                };
                let mut response = HttpResponse::failure(&kind, message);
                response.url = redact_url(&request_url, &self.redact_query_keys);
                response.method = method;
                return response;
            }
        };
        let mut response = match read_response(
            reply.status,
            &reply.headers,
            reply.body,
            options,
            self.max_response_bytes,
            self.max_inline_bytes,
        ) {
            Ok(response) => response,
            Err(error) => {
                let (kind, message) = error.kind_and_message();
                HttpResponse::failure(kind, message)
            }
        };
        response.url = redact_url(&request_url, &self.redact_query_keys);
        response.final_url = redact_url(&reply.final_url, &self.redact_query_keys);
        response.method = method;
        response.http_version = reply.http_version;
        if request.fail_on_http_error && !response.ok {
            response.error_kind = Some(ERR_HTTP_STATUS.to_string());
            response.error = Some(format!(
                "HTTP {}: {}",
                response.status, response.status_text
            ));
        }
        response
    }
}

impl Default for NativeHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ScriptedResponse, spawn_server};

    fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn normalises_scheme_and_merges_query() {
        let url =
            normalize_url("example.com/a?keep=1", &query(&[("add", "2")]), false).expect("url");
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("example.com"));
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("keep".to_string(), "1".to_string()),
                ("add".to_string(), "2".to_string())
            ]
        );

        let replaced = normalize_url(
            "https://example.com/a?keep=1",
            &query(&[("add", "2")]),
            true,
        )
        .expect("url");
        assert_eq!(replaced.query(), Some("add=2"));
    }

    #[test]
    fn rejects_empty_missing_and_unsupported_urls() {
        assert_eq!(
            normalize_url("  ", &[], false),
            Err(NativeHttpError::UrlRequired)
        );
        assert_eq!(
            normalize_url("https:///path", &[], false),
            Err(NativeHttpError::MissingHostname)
        );
        assert_eq!(
            normalize_url("ftp://example.com/file", &[], false),
            Err(NativeHttpError::UnsupportedScheme)
        );
    }

    #[test]
    fn body_sources_are_mutually_exclusive() {
        let request = Request {
            url: "https://example.com".into(),
            body: Some(b"raw".to_vec()),
            json: Some(serde_json::json!({"a": 1})),
            ..Request::default()
        };
        assert!(matches!(
            build_body(&request),
            Err(NativeHttpError::Body(_))
        ));
    }

    #[test]
    fn builds_json_and_form_bodies() {
        let request = Request {
            url: "https://example.com".into(),
            json: Some(serde_json::json!({"a": 1, "b": "x"})),
            ..Request::default()
        };
        let body = build_body(&request).expect("json");
        assert_eq!(body.content_type.as_deref(), Some("application/json"));
        assert_eq!(
            serde_json::from_slice::<Value>(body.bytes.as_deref().expect("bytes")).expect("json"),
            serde_json::json!({"a": 1, "b": "x"})
        );

        let request = Request {
            url: "https://example.com".into(),
            form: Some(query(&[("a b", "c&d"), ("e", "中")])),
            ..Request::default()
        };
        let body = build_body(&request).expect("form");
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            String::from_utf8(body.bytes.expect("bytes")).expect("utf8"),
            "a+b=c%26d&e=%E4%B8%AD"
        );
    }

    #[test]
    fn builds_a_multipart_body_and_sanitises_filenames() {
        let request = Request {
            url: "https://example.com".into(),
            multipart: Some(Multipart {
                fields: vec![("note".into(), "中文".into())],
                files: vec![(
                    "file".into(),
                    MultipartFile {
                        content: b"payload".to_vec(),
                        filename: "../../etc/passwd".into(),
                        content_type: String::new(),
                    },
                )],
            }),
            ..Request::default()
        };
        let body = build_body(&request).expect("multipart");
        let content_type = body.content_type.expect("content type");
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("boundary");
        let text = String::from_utf8(body.bytes.expect("bytes")).expect("utf8");
        assert!(text.contains("name=\"note\""));
        assert!(text.contains("中文"));
        assert!(text.contains("filename=\"passwd\""));
        assert!(!text.contains("../../"));
        assert!(text.contains("Content-Type: application/octet-stream"));
        assert!(text.contains(&format!("--{boundary}--")));
    }

    #[test]
    fn applies_default_headers_and_auth() {
        let request = Request {
            url: "https://example.com".into(),
            auth: Some(Auth::Basic {
                username: "user".into(),
                password: "pass".into(),
            }),
            ..Request::default()
        };
        let built = build_request(&request, "agent/1", DEFAULT_MAX_UPLOAD_BYTES).expect("built");
        let authorization = built
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.as_str());
        // base64("user:pass")
        assert_eq!(authorization, Some("Basic dXNlcjpwYXNz"));
        assert!(
            built
                .headers
                .iter()
                .any(|(name, value)| name == "User-Agent" && value == "agent/1")
        );

        let request = Request {
            url: "https://example.com".into(),
            headers: vec![("Authorization".into(), "Bearer existing".into())],
            auth: Some(Auth::Bearer {
                token: "new".into(),
            }),
            ..Request::default()
        };
        let built = build_request(&request, "agent/1", DEFAULT_MAX_UPLOAD_BYTES).expect("built");
        let authorization = built
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.as_str());
        assert_eq!(authorization, Some("Bearer existing"));
    }

    #[test]
    fn rejects_oversized_request_bodies() {
        let request = Request {
            url: "https://example.com".into(),
            body: Some(vec![0u8; 10]),
            ..Request::default()
        };
        assert_eq!(
            build_request(&request, "agent/1", 5).unwrap_err(),
            NativeHttpError::RequestTooLarge { actual: 10, max: 5 }
        );
    }

    #[test]
    fn redacts_urls_and_headers() {
        let keys = query(&[("token", ""), ("key", "")])
            .into_iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let redacted = redact_url(
            "https://user:pass@example.com/a?access_token=secret&ok=1",
            &keys,
        );
        assert!(!redacted.contains("user"));
        assert!(!redacted.contains("secret"));
        assert!(redacted.contains("ok=1"));
        // Query values are percent-encoded on serialisation (`[redacted]` →
        // `%5Bredacted%5D`), matching Go's `url.Values.Encode`.
        assert!(redacted.to_lowercase().contains("redacted"));

        let headers = redact_headers(
            &[
                ("Set-Cookie".into(), "session=abc".into()),
                ("Content-Type".into(), "text/plain".into()),
            ],
            false,
        );
        assert_eq!(headers.get("set-cookie"), Some(&vec![REDACTED.to_string()]));
        assert_eq!(
            headers.get("content-type"),
            Some(&vec!["text/plain".to_string()])
        );

        let visible = redact_headers(&[("Set-Cookie".into(), "session=abc".into())], true);
        assert_eq!(
            visible.get("set-cookie"),
            Some(&vec!["session=abc".to_string()])
        );
    }

    #[test]
    fn parses_charsets() {
        assert_eq!(
            charset_of("text/plain; charset=\"UTF-8\""),
            Some("utf-8".into())
        );
        assert_eq!(charset_of("text/html"), Some("utf-8".into()));
        assert_eq!(charset_of("application/json"), None);
        assert_eq!(charset_of(""), None);
    }

    #[test]
    fn renders_text_and_non_ascii_bodies() {
        let options = ResponseOptions::default();
        let response = read_response(
            200,
            &[("Content-Type".into(), "text/plain; charset=utf-8".into())],
            "你好, world".as_bytes().to_vec(),
            &options,
            DEFAULT_MAX_RESPONSE_BYTES,
            DEFAULT_MAX_INLINE_BYTES,
        )
        .expect("response");
        assert!(response.ok);
        assert_eq!(response.body.as_deref(), Some("你好, world"));
        assert_eq!(response.body_encoding.as_deref(), Some("utf8"));
        assert_eq!(response.charset.as_deref(), Some("utf-8"));
        assert_eq!(response.body_bytes, "你好, world".len() as i64);
    }

    // Parity: nativehttp/response.go::isBinary (PNG magic → base64)
    #[test]
    fn renders_binary_bodies_as_base64() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00".to_vec();
        let response = read_response(
            200,
            &[("Content-Type".into(), "image/png".into())],
            png,
            &ResponseOptions::default(),
            DEFAULT_MAX_RESPONSE_BYTES,
            DEFAULT_MAX_INLINE_BYTES,
        )
        .expect("response");
        assert_eq!(response.body_encoding.as_deref(), Some("base64"));
        assert!(
            response
                .body
                .as_deref()
                .is_some_and(|body| body.starts_with("iVBORw0KGgo"))
        );
    }

    #[test]
    fn rejects_oversized_responses() {
        let error = read_response(
            200,
            &[("Content-Type".into(), "text/plain".into())],
            b"0123456789".to_vec(),
            &ResponseOptions::default(),
            5,
            DEFAULT_MAX_INLINE_BYTES,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ERR_RESPONSE_TOO_LARGE);
    }

    #[test]
    fn truncates_text_at_the_inline_cap_without_splitting_utf8() {
        let response = read_response(
            200,
            &[("Content-Type".into(), "text/plain".into())],
            "你好".as_bytes().to_vec(),
            &ResponseOptions::default(),
            DEFAULT_MAX_RESPONSE_BYTES,
            4,
        )
        .expect("response");
        assert!(response.truncated);
        assert_eq!(response.body.as_deref(), Some("你"));
    }

    #[test]
    fn classifies_transport_messages() {
        assert_eq!(classify_error_text("operation timed out").0, ERR_TIMEOUT);
        assert_eq!(
            classify_error_text("proxyconnect tcp: dial").0,
            ERR_PROXY_FAILED
        );
        assert_eq!(
            classify_error_text("tls: failed to verify certificate").0,
            ERR_TLS_FAILED
        );
        assert_eq!(
            classify_error_text("lookup host: no such host").0,
            ERR_DNS_FAILED
        );
        assert_eq!(
            classify_error_text("connection refused").0,
            ERR_CONNECT_FAILED
        );
    }

    struct FailingTransport {
        kind: Option<&'static str>,
    }

    #[async_trait]
    impl HttpTransport for FailingTransport {
        async fn execute(&self, _request: BuiltRequest) -> Result<HttpReply, TransportFailure> {
            Err(TransportFailure {
                kind: self.kind.map(str::to_string),
                message: "proxyconnect tcp: dial tcp".into(),
            })
        }
    }

    #[tokio::test]
    async fn transport_failures_become_result_envelopes() {
        let client = NativeHttpClient::with_transport(Arc::new(FailingTransport {
            kind: Some(ERR_TLS_FAILED),
        }));
        let response = client
            .execute(
                &Request {
                    url: "https://example.com".into(),
                    ..Request::default()
                },
                &ResponseOptions::default(),
            )
            .await;
        assert!(!response.ok);
        assert_eq!(response.error_kind.as_deref(), Some(ERR_TLS_FAILED));

        let client = NativeHttpClient::with_transport(Arc::new(FailingTransport { kind: None }));
        let response = client
            .execute(
                &Request {
                    url: "https://example.com".into(),
                    ..Request::default()
                },
                &ResponseOptions::default(),
            )
            .await;
        assert_eq!(response.error_kind.as_deref(), Some(ERR_PROXY_FAILED));
    }

    #[tokio::test]
    async fn surfaces_http_errors_from_a_local_server() {
        let (base, recorded) =
            spawn_server(vec![ScriptedResponse::json(401, r#"{"error":"no"}"#)]).await;
        let client = NativeHttpClient::new();
        let response = client
            .execute(
                &Request {
                    url: format!("{base}/path?token=secret&ok=1"),
                    method: "post".into(),
                    json: Some(serde_json::json!({"q": "中"})),
                    fail_on_http_error: true,
                    ..Request::default()
                },
                &ResponseOptions::default(),
            )
            .await;
        assert_eq!(response.status, 401);
        assert!(!response.ok);
        assert_eq!(response.error_kind.as_deref(), Some(ERR_HTTP_STATUS));
        assert_eq!(response.error.as_deref(), Some("HTTP 401: Unauthorized"));
        assert!(response.url.to_lowercase().contains("redacted"));
        assert!(response.url.contains("ok=1"));
        let requests = recorded.lock().expect("lock");
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/path?token=secret&ok=1");
        assert!(
            requests[0]
                .headers
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("content-type")
                    && value == "application/json")
        );
    }

    #[tokio::test]
    async fn renders_a_non_ascii_body_from_a_local_server() {
        let (base, _) = spawn_server(vec![ScriptedResponse::plain(
            200,
            "服务器错误",
            "text/plain; charset=utf-8",
        )])
        .await;
        let response = NativeHttpClient::new()
            .execute(
                &Request {
                    url: base,
                    ..Request::default()
                },
                &ResponseOptions {
                    include_headers: true,
                    ..ResponseOptions::default()
                },
            )
            .await;
        assert!(response.ok);
        assert_eq!(response.body.as_deref(), Some("服务器错误"));
        assert_eq!(response.body_encoding.as_deref(), Some("utf8"));
        assert_eq!(
            response.headers.get("content-type"),
            Some(&vec!["text/plain; charset=utf-8".to_string()])
        );
    }

    #[test]
    fn base64_encoder_matches_standard_padding() {
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert_eq!(base64_encode(b"hiv"), "aGl2");
        assert_eq!(base64_encode(b""), "");
    }
}
