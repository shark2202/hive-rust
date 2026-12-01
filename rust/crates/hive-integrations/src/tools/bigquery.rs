//! Google BigQuery read-only queries and dataset exploration.
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/bigquery_tool/bigquery_tool.py` (2 actions).
//! Credentials: `tools/src/aden_tools/credentials/bigquery.py`
//! (`bigquery` → `GOOGLE_APPLICATION_CREDENTIALS`,
//! `bigquery_project` → `BIGQUERY_PROJECT_ID`). Go structural reference:
//! `go_hive/go-hive/internal/tools/integrations/data/bigquery.go`. Contract:
//! `contracts/integration-tools.json` (`bigquery_tool`).
//!
//! Parity: the upstream module is backed by `google-cloud-bigquery`; this port
//! speaks the BigQuery v2 REST API through the injected HTTP client:
//! - queries: `POST /projects/{project}/queries` (bounded `queries/{job}`
//!   polling and page-token pagination),
//! - datasets: `GET /projects/{project}/datasets/{dataset}/tables[/{table}]`.
//!
//! Row typing follows the REST string encoding (`INTEGER`, `FLOAT` and
//! `BOOLEAN` are converted back to JSON numbers/booleans; `REPEATED` and
//! `RECORD` nesting is rebuilt), and the returned object keeps the upstream
//! `success`/`rows`/`total_rows`/`rows_returned`/`schema`/`bytes_processed`/
//! `query_truncated` (or `describe_dataset`) keys. Errors keep the upstream
//! `{"error", "help"}` dictionaries, including the write-keyword block, the
//! `max_rows` bounds and the authentication/permission/not-found messages.
//!
//! Authentication mirrors `google-cloud-bigquery`: the service-account JSON
//! from `GOOGLE_APPLICATION_CREDENTIALS` (a path, as upstream) or from the
//! `bigquery` credential key (inline JSON, or a path) is parsed, an RS256 JWT
//! (`iss`/`scope`/`aud`/`iat`/`exp`) is signed with `ring`, and the assertion
//! is exchanged at `token_uri` (default
//! `https://oauth2.googleapis.com/token`) with the JWT-bearer grant. The
//! access token is cached in-process until shortly before `expires_in`
//! elapses; the service-account `project_id` fills the same role as the
//! library's credential-inferred project (explicit `project_id`, then
//! `BIGQUERY_PROJECT_ID`, then the credential's `project_id`).
//!
//! Known differences: gcloud application-default `authorized_user` files are
//! not read (supply a service-account key, matching the Go reference); a
//! non-JSON `bigquery` credential value is still accepted as an already-minted
//! access token for compatibility. The token cache is process-local, keyed by
//! a SHA-256 fingerprint of the credential (never the secret itself), caps at
//! 32 entries, and refreshes 60 s before expiry (google-auth uses a 300 s
//! skew with a per-client credential object).

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use regex::Regex;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "bigquery_tool";
/// BigQuery REST v2 root.
pub const API_ROOT: &str = "https://bigquery.googleapis.com/bigquery/v2";
/// Upstream request timeout (google-cloud-bigquery default request budget).
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// Default token endpoint from a service-account JSON key.
pub const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// Scope requested by the JWT assertion (google-cloud-bigquery default).
pub const BIGQUERY_SCOPE: &str = "https://www.googleapis.com/auth/bigquery";
/// RFC 7523 JWT-bearer grant type.
pub const JWT_BEARER_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// Service-account assertion lifetime (`exp - iat`).
pub const JWT_LIFETIME: Duration = Duration::from_secs(3600);
/// Token-endpoint request timeout (Go reference uses 30 s).
pub const TOKEN_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_POLL_ATTEMPTS: usize = 30;
const MAX_PAGES: usize = 20;
const MAX_RESULT_BODY: usize = 500;
/// Refresh cached access tokens this long before they expire.
const TOKEN_REFRESH_SKEW: Duration = Duration::from_secs(60);
/// Bounded process-local token cache (one entry per distinct credential).
const TOKEN_CACHE_CAPACITY: usize = 32;
/// Assumed lifetime when the token endpoint omits `expires_in`.
const DEFAULT_EXPIRES_IN: u64 = 3600;

fn credential(ctx: &ToolContext, name: &str, env_name: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env_name)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

/// A parsed service-account JSON key.
///
/// `private_key` and `cache_key` are never logged or returned; errors are the
/// upstream generic authentication dictionary (R-018).
struct ServiceAccount {
    cache_key: String,
    client_email: String,
    private_key: String,
    private_key_id: Option<String>,
    token_uri: String,
    project_id: Option<String>,
}

/// Resolved credential: an already-minted access token, or a service account
/// whose assertion is exchanged for one.
enum AuthSource {
    AccessToken(String),
    ServiceAccount(ServiceAccount),
}

/// Resolve the `bigquery` credential (adapter override first, then
/// `GOOGLE_APPLICATION_CREDENTIALS`).
fn auth_source(ctx: &ToolContext) -> Option<AuthSource> {
    credential(ctx, "bigquery", "GOOGLE_APPLICATION_CREDENTIALS")
        .and_then(|value| parse_auth_value(&value))
}

/// Interpret a credential value as inline JSON, a file path, or a pre-minted
/// bearer token (compatibility with the previous port).
fn parse_auth_value(value: &str) -> Option<AuthSource> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        return parse_service_account(trimmed).map(AuthSource::ServiceAccount);
    }
    // `GOOGLE_APPLICATION_CREDENTIALS` and the upstream credential store both
    // hold a path; accept relative paths too by attempting the read first.
    if let Ok(text) = std::fs::read_to_string(trimmed) {
        return parse_service_account(&text).map(AuthSource::ServiceAccount);
    }
    if looks_like_path(trimmed) {
        // A configured path that cannot be read is a configuration error, not
        // a literal token.
        return None;
    }
    Some(AuthSource::AccessToken(trimmed.to_string()))
}

fn looks_like_path(value: &str) -> bool {
    value.ends_with(".json") || value.contains('/') || value.contains('\\')
}

/// Parse the service-account fields used by the JWT-bearer grant.
fn parse_service_account(text: &str) -> Option<ServiceAccount> {
    let value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let client_email = object.get("client_email")?.as_str()?.trim();
    let private_key = object.get("private_key")?.as_str()?;
    if client_email.is_empty() || private_key.trim().is_empty() {
        return None;
    }
    let token_uri = object
        .get("token_uri")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_TOKEN_URI)
        .to_string();
    let project_id = object
        .get("project_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let private_key_id = object
        .get("private_key_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let cache_key = credential_fingerprint(client_email, &token_uri, private_key);
    Some(ServiceAccount {
        cache_key,
        client_email: client_email.to_string(),
        private_key: private_key.to_string(),
        private_key_id,
        token_uri,
        project_id,
    })
}

/// SHA-256 fingerprint used as the cache key so secrets never enter the cache
/// keyspace or logs.
fn credential_fingerprint(client_email: &str, token_uri: &str, private_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(client_email.as_bytes());
    hasher.update(b"\n");
    hasher.update(token_uri.as_bytes());
    hasher.update(b"\n");
    hasher.update(private_key.as_bytes());
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // INFALLIBLE: writing to a String cannot fail.
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn base64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Extract the DER body from a PEM block (`PRIVATE KEY` or `RSA PRIVATE KEY`).
fn pem_der(pem: &str) -> Option<Vec<u8>> {
    let mut body = String::new();
    let mut inside = false;
    for line in pem.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN") {
            inside = true;
            continue;
        }
        if line.starts_with("-----END") {
            break;
        }
        if inside {
            body.push_str(line);
        }
    }
    if body.is_empty() {
        return None;
    }
    STANDARD.decode(body).ok()
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Sign the RS256 JWT for the Google service-account JWT-bearer grant.
fn signed_jwt(account: &ServiceAccount, now: i64) -> Option<String> {
    let der = pem_der(&account.private_key)?;
    let key = RsaKeyPair::from_pkcs8(&der)
        .or_else(|_| RsaKeyPair::from_der(&der))
        .ok()?;
    // Parity: google-auth writes `kid` when the service account has a
    // non-empty `private_key_id`; the header order is typ, alg, kid.
    let mut header_object = serde_json::Map::new();
    header_object.insert("typ".into(), json!("JWT"));
    header_object.insert("alg".into(), json!("RS256"));
    if let Some(key_id) = &account.private_key_id {
        header_object.insert("kid".into(), json!(key_id));
    }
    let header = base64url(&serde_json::to_vec(&Value::Object(header_object)).ok()?);
    let claims = json!({
        "iss": account.client_email,
        "scope": BIGQUERY_SCOPE,
        "aud": account.token_uri,
        "iat": now,
        "exp": now + JWT_LIFETIME.as_secs() as i64,
    });
    let payload = base64url(&serde_json::to_vec(&claims).ok()?);
    let signing_input = format!("{header}.{payload}");
    let mut signature = vec![0u8; key.public().modulus_len()];
    let random = SystemRandom::new();
    key.sign(
        &RSA_PKCS1_SHA256,
        &random,
        signing_input.as_bytes(),
        &mut signature,
    )
    .ok()?;
    Some(format!("{signing_input}.{}", base64url(&signature)))
}

/// One cached access token.
struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

fn token_cache() -> &'static Mutex<BTreeMap<String, CachedToken>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn cached_token(cache_key: &str) -> Option<String> {
    let mut cache = token_cache().lock().ok()?;
    match cache.get(cache_key) {
        Some(entry) if entry.expires_at > Instant::now() => Some(entry.access_token.clone()),
        Some(_) => {
            cache.remove(cache_key);
            None
        }
        None => None,
    }
}

fn store_token(cache_key: &str, access_token: String, expires_at: Instant) {
    let Ok(mut cache) = token_cache().lock() else {
        // A poisoned cache only disables reuse; the token is still returned.
        return;
    };
    if cache.len() >= TOKEN_CACHE_CAPACITY
        && !cache.contains_key(cache_key)
        && let Some(evicted) = cache.keys().next().cloned()
    {
        cache.remove(&evicted);
    }
    cache.insert(
        cache_key.to_string(),
        CachedToken {
            access_token,
            expires_at,
        },
    );
}

/// Exchange the signed assertion at `token_uri` and cache the access token.
async fn exchange_assertion(ctx: &ToolContext, account: &ServiceAccount) -> Result<String, Value> {
    let assertion = signed_jwt(account, now_unix()).ok_or_else(auth_error)?;
    // The assertion is base64url (`A-Za-z0-9-_.`), safe in a form value; the
    // grant type is sent verbatim, matching RFC 7523 examples.
    let body = format!("grant_type={JWT_BEARER_GRANT_TYPE}&assertion={assertion}");
    let headers = [(
        "Content-Type",
        "application/x-www-form-urlencoded".to_string(),
    )];
    let response = ctx
        .http
        .send(HttpRequest::post(
            account.token_uri.clone(),
            &headers,
            body,
            TOKEN_TIMEOUT,
        ))
        .await
        .map_err(|_| auth_error())?;
    if response.status >= 400 {
        return Err(auth_error());
    }
    let payload: Value = serde_json::from_str(&response.body).map_err(|_| auth_error())?;
    let access_token = payload
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(auth_error)?
        .to_string();
    let expires_in = payload
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_EXPIRES_IN);
    let ttl = Duration::from_secs(expires_in).saturating_sub(TOKEN_REFRESH_SKEW);
    store_token(
        &account.cache_key,
        access_token.clone(),
        Instant::now() + ttl,
    );
    Ok(access_token)
}

/// Resolve a bearer token, exchanging (and caching) a service-account
/// assertion when the credential is a JSON key.
async fn access_token(ctx: &ToolContext) -> Result<String, Value> {
    match auth_source(ctx) {
        None => Err(auth_error()),
        Some(AuthSource::AccessToken(token)) => Ok(token),
        Some(AuthSource::ServiceAccount(account)) => {
            if let Some(token) = cached_token(&account.cache_key) {
                return Ok(token);
            }
            exchange_assertion(ctx, &account).await
        }
    }
}

/// Resolve the project from the argument, the credential adapter, then the
/// upstream environment variable, then the service-account JSON.
fn project_id(ctx: &ToolContext, args: &Map<String, Value>) -> Option<String> {
    let argument = optional_str(args, "project_id", "");
    let argument = argument.trim();
    if !argument.is_empty() {
        return Some(argument.to_string());
    }
    let configured = credential(ctx, "bigquery_project", "BIGQUERY_PROJECT_ID")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if configured.is_some() {
        return configured;
    }
    match auth_source(ctx) {
        Some(AuthSource::ServiceAccount(account)) => account.project_id,
        _ => None,
    }
}

fn auth_error() -> Value {
    json!({
        "error": "BigQuery authentication failed",
        "help": "Set GOOGLE_APPLICATION_CREDENTIALS to your service account JSON path, or run 'gcloud auth application-default login' for local development.",
    })
}

fn project_error() -> Value {
    json!({
        "error": "project_id is required",
        "help": "Pass project_id or set BIGQUERY_PROJECT_ID.",
    })
}

fn write_error() -> Value {
    json!({
        "error": "Write operations are not allowed",
        "help": "Only SELECT queries are permitted. INSERT, UPDATE, DELETE, DROP, CREATE, ALTER, TRUNCATE, and MERGE are blocked.",
    })
}

/// Upstream `_is_read_only_query`: strip both comment styles, then look for a
/// write keyword.
fn is_read_only_query(sql: &str) -> bool {
    let line_comment = Regex::new(r"(?m)--.*$").expect("constant line-comment regex");
    let block_comment = Regex::new(r"(?s)/\*.*?\*/").expect("constant block-comment regex");
    let write_pattern =
        Regex::new(r"(?i)\b(?:INSERT|UPDATE|DELETE|DROP|CREATE|ALTER|TRUNCATE|MERGE|REPLACE)\b")
            .expect("constant write-keyword regex");
    let without_comments = line_comment.replace_all(sql, "");
    let without_comments = block_comment.replace_all(&without_comments, "");
    !write_pattern.is_match(&without_comments)
}

fn request_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
    ]
}

/// RFC 3986 path-segment encoding (Go `url.PathEscape` equivalent).
fn path_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                escaped.push(byte as char);
            }
            _ => escaped.push_str(&format!("%{byte:02X}")),
        }
    }
    escaped
}

/// Python `text[:500]` on a UTF-8 char boundary.
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn string_or(object: &Map<String, Value>, name: &str) -> String {
    object
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn int64_value(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn object_of(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// The `name` array inside a JSON value, or an empty slice.
fn value_array<'a>(value: Option<&'a Value>, name: &str) -> &'a [Value] {
    value
        .and_then(|value| value.get(name))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The `name` array inside a JSON object, or an empty slice.
fn object_array<'a>(object: Option<&'a Map<String, Value>>, name: &str) -> &'a [Value] {
    object
        .and_then(|object| object.get(name))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// BigQuery REST errors mapped to the upstream dictionaries.
fn classify_error(response: &HttpResponse, dataset_id: &str, describe: bool) -> Value {
    let mut message = truncate(&response.body, MAX_RESULT_BODY);
    if let Ok(payload) = serde_json::from_str::<Value>(&response.body)
        && let Some(inner) = payload.get("error").and_then(Value::as_object)
        && let Some(text) = inner.get("message").and_then(Value::as_str)
        && !text.is_empty()
    {
        message = text.to_string();
    }

    let lower = message.to_lowercase();
    if response.status == 401
        || message.contains("Could not automatically determine credentials")
        || lower.contains("default credentials were not found")
    {
        return auth_error();
    }
    if message.contains("Permission") && lower.contains("denied") {
        if describe {
            return json!({
                "error": format!("Permission denied for dataset: {dataset_id}"),
                "help": "Ensure your service account has the 'BigQuery Data Viewer' role.",
            });
        }
        return json!({
            "error": format!("BigQuery permission denied: {message}"),
            "help": "Ensure your service account has the 'BigQuery Data Viewer' and 'BigQuery Job User' roles.",
        });
    }
    if message.contains("Not found") || response.status == 404 {
        if describe {
            return json!({
                "error": format!("Dataset not found: {dataset_id}"),
                "help": format!("Check that the dataset exists and you have access to it. Full error: {message}"),
            });
        }
        return json!({
            "error": format!("BigQuery resource not found: {message}"),
            "help": "Check that the project, dataset, and table names are correct.",
        });
    }
    if describe {
        json!({"error": format!("Failed to describe dataset: {message}")})
    } else {
        json!({"error": format!("BigQuery query failed: {message}")})
    }
}

/// Map a transport failure onto the shared BigQuery error dictionary.
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to BigQuery timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("BigQuery request failed: {message}"))
        }
    }
}

async fn get_object(
    ctx: &ToolContext,
    token: &str,
    url: &str,
    query: &[(&str, String)],
    dataset_id: &str,
    describe: bool,
) -> Result<Value, Value> {
    let response = ctx
        .http
        .get(url, query, &request_headers(token), TIMEOUT)
        .await
        .map_err(transport_error)?;
    if response.status >= 400 {
        return Err(classify_error(&response, dataset_id, describe));
    }
    parse_object(&response.body)
}

fn parse_object(body: &str) -> Result<Value, Value> {
    match serde_json::from_str::<Value>(body) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err(error_object("BigQuery API error: invalid JSON response")),
    }
}

fn is_explicitly_incomplete(payload: &Value) -> bool {
    payload.get("jobComplete").and_then(Value::as_bool) == Some(false)
}

fn job_id(payload: &Value) -> Option<String> {
    payload
        .get("jobReference")
        .and_then(|reference| reference.get("jobId"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Convert one REST-encoded scalar by declared type (Go `bigQueryScalar`).
fn bigquery_scalar(value: &Value, field_type: &str) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    match field_type {
        "INTEGER" | "INT64" | "INT" | "SMALLINT" | "BIGINT" | "TINYINT" | "BYTEINT" => {
            if let Some(text) = value.as_str() {
                text.trim()
                    .parse::<i64>()
                    .map_or_else(|_| json!(text), |parsed| json!(parsed))
            } else {
                int64_value(Some(value)).map_or_else(|| value.clone(), |parsed| json!(parsed))
            }
        }
        "FLOAT" | "FLOAT64" => {
            if let Some(text) = value.as_str() {
                text.trim()
                    .parse::<f64>()
                    .map_or_else(|_| json!(text), |parsed| json!(parsed))
            } else {
                value.clone()
            }
        }
        "BOOLEAN" | "BOOL" => {
            if let Some(text) = value.as_str() {
                json!(matches!(text.trim().to_lowercase().as_str(), "true" | "1"))
            } else {
                json!(value.as_bool().unwrap_or(false))
            }
        }
        _ => value.as_str().map_or_else(|| json!(""), |text| json!(text)),
    }
}

fn bigquery_value(value: &Value, field: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    let field_object = field.as_object();
    let field_type = field_object
        .map(|object| string_or(object, "type"))
        .unwrap_or_default()
        .to_uppercase();
    let mode = field_object
        .map(|object| string_or(object, "mode"))
        .unwrap_or_default()
        .to_uppercase();

    if field_type == "RECORD" || field_type == "STRUCT" {
        let nested = value_array(Some(field), "fields");
        if mode == "REPEATED" {
            return Value::Array(
                value
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|item| {
                                bigquery_record(item.get("v").unwrap_or(&Value::Null), nested)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            );
        }
        return bigquery_record(value, nested);
    }
    if mode == "REPEATED" {
        return Value::Array(
            value
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            bigquery_scalar(item.get("v").unwrap_or(&Value::Null), &field_type)
                        })
                        .collect()
                })
                .unwrap_or_default(),
        );
    }
    bigquery_scalar(value, &field_type)
}

fn bigquery_record(value: &Value, fields: &[Value]) -> Value {
    let mut row = Map::new();
    let values = object_array(object_of(value), "f");
    for (index, field) in fields.iter().enumerate() {
        let name = field
            .as_object()
            .map(|object| string_or(object, "name"))
            .unwrap_or_default();
        if index >= values.len() {
            row.insert(name, Value::Null);
            continue;
        }
        row.insert(
            name,
            bigquery_value(values[index].get("v").unwrap_or(&Value::Null), field),
        );
    }
    Value::Object(row)
}

fn bigquery_rows(rows: &[Value], fields: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let values = object_array(object_of(row), "f");
            let mut projected = Map::new();
            for (index, field) in fields.iter().enumerate() {
                let name = field
                    .as_object()
                    .map(|object| string_or(object, "name"))
                    .unwrap_or_default();
                if index >= values.len() {
                    projected.insert(name, Value::Null);
                    continue;
                }
                projected.insert(
                    name,
                    bigquery_value(values[index].get("v").unwrap_or(&Value::Null), field),
                );
            }
            Value::Object(projected)
        })
        .collect()
}

fn bigquery_schema(fields: &[Value]) -> Vec<Value> {
    fields
        .iter()
        .map(|field| {
            let object = field.as_object();
            json!({
                "name": object.map(|value| string_or(value, "name")).unwrap_or_default(),
                "type": object.map(|value| string_or(value, "type")).unwrap_or_default(),
                "mode": object.and_then(|value| value.get("mode")).cloned().unwrap_or(Value::Null),
            })
        })
        .collect()
}

async fn run_query(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let Ok(sql) = required_str(args, "sql") else {
        return error_object("sql is required");
    };
    if !is_read_only_query(&sql) {
        return write_error();
    }
    let max_rows = optional_i64(args, "max_rows", 1000);
    if max_rows < 1 {
        return error_object("max_rows must be at least 1");
    }
    if max_rows > 10000 {
        return json!({
            "error": "max_rows cannot exceed 10000",
            "help": "For larger result sets, consider using pagination or exporting to Cloud Storage.",
        });
    }
    let token = match access_token(ctx).await {
        Ok(token) => token,
        Err(error) => return error,
    };
    let Some(project) = project_id(ctx, args) else {
        return project_error();
    };

    let base = format!("{API_ROOT}/projects/{}/queries", path_escape(&project));
    let body = json!({
        "query": sql,
        "useLegacySql": false,
        "maxResults": max_rows,
    });
    let response = match ctx
        .http
        .send(HttpRequest::post(
            base.clone(),
            &request_headers(&token),
            body.to_string(),
            TIMEOUT,
        ))
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status >= 400 {
        return classify_error(&response, "", false);
    }
    let mut payload = match parse_object(&response.body) {
        Ok(payload) => payload,
        Err(error) => return error,
    };

    let mut job = job_id(&payload);
    let mut attempts = 0;
    while is_explicitly_incomplete(&payload) {
        let Some(current_job) = job.clone() else {
            break;
        };
        if attempts >= MAX_POLL_ATTEMPTS {
            break;
        }
        attempts += 1;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let results_url = format!(
            "{API_ROOT}/projects/{}/queries/{}",
            path_escape(&project),
            path_escape(&current_job)
        );
        let query = vec![("maxResults", max_rows.to_string())];
        match get_object(ctx, &token, &results_url, &query, "", false).await {
            Ok(next) => {
                job = job_id(&next).or(job);
                payload = next;
            }
            Err(error) => return error,
        }
    }
    if is_explicitly_incomplete(&payload) {
        return error_object("BigQuery query did not complete within 30 seconds");
    }

    let mut schema_fields = value_array(payload.get("schema"), "fields").to_vec();
    let mut rows = payload
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total_rows = int64_value(payload.get("totalRows"));

    let mut page_token = string_or(payload.as_object().unwrap_or(&Map::new()), "pageToken");
    let mut pages = 0;
    while !page_token.is_empty() && rows.len() < max_rows as usize && pages < MAX_PAGES {
        pages += 1;
        let Some(current_job) = job.clone() else {
            break;
        };
        let results_url = format!(
            "{API_ROOT}/projects/{}/queries/{}",
            path_escape(&project),
            path_escape(&current_job)
        );
        let remaining = max_rows - rows.len() as i64;
        let query = vec![
            ("maxResults", remaining.to_string()),
            ("pageToken", page_token.clone()),
        ];
        let page = match get_object(ctx, &token, &results_url, &query, "", false).await {
            Ok(page) => page,
            Err(error) => return error,
        };
        if let Some(extra) = page.get("rows").and_then(Value::as_array) {
            rows.extend(extra.iter().cloned());
        }
        if schema_fields.is_empty() {
            schema_fields = value_array(page.get("schema"), "fields").to_vec();
        }
        page_token = string_or(page.as_object().unwrap_or(&Map::new()), "pageToken");
    }

    let mut converted = bigquery_rows(&rows, &schema_fields);
    if converted.len() > max_rows as usize {
        converted.truncate(max_rows as usize);
    }
    let returned = converted.len() as i64;
    let total = total_rows
        .filter(|total| *total > returned)
        .unwrap_or(returned);
    let bytes_processed = int64_value(payload.get("totalBytesProcessed")).unwrap_or(0);

    json!({
        "success": true,
        "rows": converted,
        "total_rows": total,
        "rows_returned": returned,
        "schema": bigquery_schema(&schema_fields),
        "bytes_processed": bytes_processed,
        "query_truncated": total > max_rows,
    })
}

async fn describe_dataset(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let dataset_id = optional_str(args, "dataset_id", "");
    if dataset_id.trim().is_empty() {
        return error_object("dataset_id is required");
    }
    let token = match access_token(ctx).await {
        Ok(token) => token,
        Err(error) => return error,
    };
    let Some(project) = project_id(ctx, args) else {
        return project_error();
    };

    let tables_url = format!(
        "{API_ROOT}/projects/{}/datasets/{}/tables",
        path_escape(&project),
        path_escape(&dataset_id)
    );
    let mut tables = Vec::new();
    let mut page_token = String::new();
    let mut pages = 0;
    loop {
        pages += 1;
        let mut query = vec![("maxResults", "1000".to_string())];
        if !page_token.is_empty() {
            query.push(("pageToken", page_token.clone()));
        }
        let page = match get_object(ctx, &token, &tables_url, &query, &dataset_id, true).await {
            Ok(page) => page,
            Err(error) => return error,
        };
        if let Some(items) = page.get("tables").and_then(Value::as_array) {
            tables.extend(items.iter().cloned());
        }
        page_token = string_or(page.as_object().unwrap_or(&Map::new()), "nextPageToken");
        if page_token.is_empty() || pages >= MAX_PAGES {
            break;
        }
    }

    let mut described = Vec::with_capacity(tables.len());
    for table in &tables {
        let table_id = table
            .get("tableReference")
            .and_then(|reference| reference.get("tableId"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if table_id.is_empty() {
            continue;
        }
        let detail_url = format!("{tables_url}/{}", path_escape(&table_id));
        let detail = match get_object(ctx, &token, &detail_url, &[], &dataset_id, true).await {
            Ok(detail) => detail,
            Err(error) => return error,
        };
        let row_count = if detail.get("numRows").is_some() {
            json!(int64_value(detail.get("numRows")).unwrap_or(0))
        } else {
            Value::Null
        };
        let size_bytes = if detail.get("numBytes").is_some() {
            json!(int64_value(detail.get("numBytes")).unwrap_or(0))
        } else {
            Value::Null
        };
        described.push(json!({
            "table_id": detail
                .get("tableReference")
                .and_then(|reference| reference.get("tableId"))
                .and_then(Value::as_str)
                .unwrap_or(&table_id),
            "type": detail.get("type").and_then(Value::as_str).unwrap_or_default(),
            "row_count": row_count,
            "size_bytes": size_bytes,
            "columns": bigquery_schema(value_array(detail.get("schema"), "fields")),
        }));
    }

    json!({
        "success": true,
        "dataset_id": dataset_id,
        "project_id": project,
        "tables": described,
    })
}

fn handler_run_query(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { run_query(&ctx, &args).await })
}

fn handler_describe_dataset(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { describe_dataset(&ctx, &args).await })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "run_bigquery_query",
                "Execute a read-only SQL query against Google BigQuery.",
                vec![
                    ParamDef::required("sql", "string"),
                    ParamDef::optional("project_id", "string", json!(null)),
                    ParamDef::optional("max_rows", "integer", json!(1000)),
                ],
            ),
            handler_run_query,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "describe_dataset",
                "Describe a BigQuery dataset, listing its tables and their schemas.",
                vec![
                    ParamDef::required("dataset_id", "string"),
                    ParamDef::optional("project_id", "string", json!(null)),
                ],
            ),
            handler_describe_dataset,
        ),
    ]
}
