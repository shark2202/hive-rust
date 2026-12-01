//! AWS S3 REST API with native SigV4 signing (8 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/aws_s3_tool/aws_s3_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/aws_s3.py` (`aws_access_key` ->
//! `AWS_ACCESS_KEY_ID`, `aws_secret_key` -> `AWS_SECRET_ACCESS_KEY`; region
//! from `AWS_REGION`, default `us-east-1`). Contract:
//! `contracts/integration-tools.json` module `aws_s3_tool`. Python is the
//! parity source.
//!
//! Parity: bucket requests go to `https://{bucket}.s3.{region}.amazonaws.com`,
//! account requests to `https://s3.amazonaws.com`; every request is signed
//! with AWS SigV4 (SHA-256 + HMAC, implemented with the existing `sha2`
//! dependency and a pure-std HMAC, no new crates) using upstream's canonical
//! request construction and header `Authorization` text. XML list responses
//! are parsed with a small pure-std reader that strips the S3 namespace and
//! decodes entities. HTTP `>= 400` returns `HTTP <status>: <body[:500]>`
//! (`HTTP <status>` for the HEAD metadata action, `Object not found` for 404).
//!
//! Known differences: transport failures return `Request timed out` /
//! `Network error: <message>` instead of propagating (R-036); the SigV4 clock
//! is `chrono::Utc::now()`. Secrets are redacted from surfaced transport
//! messages (R-018).

use std::time::Duration;

use chrono::Utc;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "aws_s3_tool";
/// SigV4 service name.
pub const SERVICE: &str = "s3";
/// Upstream request timeout (`httpx.*(..., timeout=30)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key for the access key id.
pub const ACCESS_KEY_CREDENTIAL: &str = "aws_access_key";
/// Credential-store key for the secret access key.
pub const SECRET_KEY_CREDENTIAL: &str = "aws_secret_key";
/// Environment variable for the access key id.
pub const ACCESS_KEY_ENV: &str = "AWS_ACCESS_KEY_ID";
/// Environment variable for the secret access key.
pub const SECRET_KEY_ENV: &str = "AWS_SECRET_ACCESS_KEY";
/// Environment variable for the region.
pub const REGION_ENV: &str = "AWS_REGION";
/// S3 XML namespace.
pub const S3_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";
const MAX_BODY: usize = 500;

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn credential(ctx: &ToolContext, name: &str, env_name: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env_name)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

struct Config {
    access_key: String,
    secret_key: String,
    region: String,
}

fn config(ctx: &ToolContext) -> Result<Config, Value> {
    let access_key = credential(ctx, ACCESS_KEY_CREDENTIAL, ACCESS_KEY_ENV);
    let secret_key = credential(ctx, SECRET_KEY_CREDENTIAL, SECRET_KEY_ENV);
    let (Some(access_key), Some(secret_key)) = (access_key, secret_key) else {
        return Err(json!({
            "error": "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY are required",
            "help": "Set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment variables",
        }));
    };
    let region = std::env::var(REGION_ENV).unwrap_or_else(|_| "us-east-1".to_string());
    Ok(Config {
        access_key,
        secret_key,
        region,
    })
}

// ---------------------------------------------------------------------------
// SigV4
// ---------------------------------------------------------------------------

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|byte| byte ^ 0x36));
    inner.update(message);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(block.map(|byte| byte ^ 0x5c));
    outer.update(inner_hash);
    let output = outer.finalize();
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&output);
    digest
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

fn sha256_hex(message: &[u8]) -> String {
    hex(&Sha256::digest(message))
}

fn signing_key(secret_key: &str, datestamp: &str, region: &str) -> [u8; 32] {
    let date_key = hmac_sha256(format!("AWS4{secret_key}").as_bytes(), datestamp.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, SERVICE.as_bytes());
    hmac_sha256(&service_key, b"aws4_request")
}

/// `urllib.parse.quote(value, safe="")`.
fn uri_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            encoded.push(*byte as char);
        } else {
            use std::fmt::Write as _;
            // INFALLIBLE: writing to a String cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn canonical_query(query: &[(String, String)]) -> String {
    let mut pairs = query.to_vec();
    pairs.sort();
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", uri_encode(key), uri_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Sign one request and return headers in upstream insertion order:
/// extra headers, `host`, `x-amz-date`, `x-amz-content-sha256`,
/// `Authorization`.
#[allow(clippy::too_many_arguments)] // SigV4 needs every canonical-request input explicit.
fn sign_headers(
    method: &str,
    host: &str,
    path: &str,
    query: &[(String, String)],
    extra: Vec<(String, String)>,
    body: &[u8],
    config: &Config,
    datestamp: &str,
    amz_date: &str,
) -> Vec<(String, String)> {
    let payload_hash = sha256_hex(body);
    let mut headers = extra;
    headers.push(("host".to_string(), host.to_string()));
    headers.push(("x-amz-date".to_string(), amz_date.to_string()));
    headers.push(("x-amz-content-sha256".to_string(), payload_hash.clone()));

    // A BTreeMap reproduces Python's `sorted(headers.keys())`.
    let mut signed: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    for (name, value) in &headers {
        signed.insert(name.as_str(), value.as_str());
    }
    let mut canonical_headers = String::new();
    for (name, value) in &signed {
        use std::fmt::Write as _;
        // INFALLIBLE: writing to a String cannot fail.
        let _ = writeln!(canonical_headers, "{name}:{}", value.trim());
    }
    let signed_header_names = signed.keys().copied().collect::<Vec<_>>().join(";");

    let canonical_request = format!(
        "{method}\n{path}\n{}\n{canonical_headers}\n{signed_header_names}\n{payload_hash}",
        canonical_query(query)
    );
    let credential_scope = format!("{datestamp}/{}/{SERVICE}/aws4_request", config.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex(&hmac_sha256(
        &signing_key(&config.secret_key, datestamp, &config.region),
        string_to_sign.as_bytes(),
    ));
    headers.push((
        "Authorization".to_string(),
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{credential_scope},SignedHeaders={signed_header_names},Signature={signature}",
            config.access_key
        ),
    ));
    headers
}

fn host_for(bucket: &str, region: &str) -> String {
    if bucket.is_empty() {
        "s3.amazonaws.com".to_string()
    } else {
        format!("{bucket}.s3.{region}.amazonaws.com")
    }
}

fn now_stamps() -> (String, String) {
    let now = Utc::now();
    (
        now.format("%Y%m%d").to_string(),
        now.format("%Y%m%dT%H%M%SZ").to_string(),
    )
}

struct SignedRequest {
    method: HttpMethod,
    url: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

#[allow(clippy::too_many_arguments)] // Upstream `_s3_request` takes the same parts.
fn build_request(
    config: &Config,
    http_method: HttpMethod,
    bucket: &str,
    key: &str,
    query: Vec<(String, String)>,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
) -> SignedRequest {
    let host = host_for(bucket, &config.region);
    let path = if key.is_empty() {
        "/".to_string()
    } else {
        format!("/{key}")
    };
    let method = http_method.as_str();
    let (datestamp, amz_date) = now_stamps();
    let headers = sign_headers(
        method,
        &host,
        &path,
        &query,
        extra_headers,
        &body,
        config,
        &datestamp,
        &amz_date,
    );
    SignedRequest {
        method: http_method,
        url: format!("https://{host}{path}"),
        query,
        headers,
        body: if body.is_empty() {
            None
        } else {
            Some(String::from_utf8(body).unwrap_or_default())
        },
    }
}

async fn send(ctx: &ToolContext, config: &Config, request: SignedRequest) -> Result<Value, Value> {
    let http_request = HttpRequest {
        method: request.method,
        url: request.url,
        query: request.query,
        headers: request.headers,
        body: request.body,
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(http_request).await {
        Ok(response) => Ok(json!({
            "status": response.status,
            "body": response.body,
            "headers": response.headers,
        })),
        Err(HttpError::Timeout) => Err(error_object("Request timed out")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => {
            Err(error_object(format!(
                "Network error: {}",
                message
                    .replace(&config.secret_key, "[REDACTED]")
                    .replace(&config.access_key, "[REDACTED]")
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// Response helpers
// ---------------------------------------------------------------------------

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn http_error(status: u16, body: &str) -> Value {
    error_object(format!("HTTP {status}: {}", truncate(body, MAX_BODY)))
}

fn response_from(value: &Value) -> (u16, String, Vec<(String, String)>) {
    let status = value.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
    let body = value
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let headers = value
        .get("headers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let pair = item.as_array()?;
                    Some((
                        pair.first()?.as_str()?.to_string(),
                        pair.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    (status, body, headers)
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

// ---------------------------------------------------------------------------
// Minimal XML reader (S3 list responses)
// ---------------------------------------------------------------------------

/// Decode the XML entities S3 emits in text nodes.
fn decode_entities(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        decoded.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(end) = rest.find(';') else {
            decoded.push_str(rest);
            return decoded;
        };
        let entity = &rest[1..end];
        let replacement = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|digits| u32::from_str_radix(digits, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|digits| digits.parse::<u32>().ok())
                })
                .and_then(char::from_u32),
        };
        match replacement {
            Some(character) => decoded.push(character),
            None => decoded.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    decoded.push_str(rest);
    decoded
}

/// Inner text of every `<tag ...>...</tag>` element, in document order.
fn elements<'a>(text: &'a str, tag: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find(&open) {
        let start = cursor + offset;
        let after_name = start + open.len();
        let next = text[after_name..].chars().next();
        let is_element = matches!(next, Some('>' | '/' | ' ' | '\t' | '\n' | '\r'));
        if !is_element {
            cursor = after_name;
            continue;
        }
        let Some(open_end) = text[after_name..].find('>').map(|index| after_name + index) else {
            break;
        };
        // Self-closing empty element.
        if text[..=open_end].ends_with("/>") {
            found.push("");
            cursor = open_end + 1;
            continue;
        }
        let content_start = open_end + 1;
        let Some(close_offset) = text[content_start..].find(&close) else {
            break;
        };
        found.push(&text[content_start..content_start + close_offset]);
        cursor = content_start + close_offset + close.len();
    }
    found
}

fn element_text(block: &str, tag: &str) -> Option<String> {
    elements(block, tag)
        .first()
        .map(|value| decode_entities(value))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_buckets(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let request = build_request(
            &config,
            HttpMethod::Get,
            "",
            "",
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, body, _) = response_from(&result);
        if status >= 400 {
            return http_error(status, &body);
        }
        let buckets: Vec<Value> = elements(&body, "Bucket")
            .iter()
            .map(|bucket| {
                json!({
                    "name": element_text(bucket, "Name"),
                    "creation_date": element_text(bucket, "CreationDate"),
                })
            })
            .collect();
        json!({"count": buckets.len(), "buckets": buckets})
    })
}

fn handler_list_objects(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let bucket = optional_str(&args, "bucket", "");
        if bucket.is_empty() {
            return error_object("bucket is required");
        }
        let prefix = optional_str(&args, "prefix", "");
        let delimiter = optional_str(&args, "delimiter", "/");
        let max_keys = optional_i64(&args, "max_keys", 100);

        let mut query = vec![
            ("list-type".to_string(), "2".to_string()),
            ("max-keys".to_string(), max_keys.to_string()),
        ];
        if !prefix.is_empty() {
            query.push(("prefix".to_string(), prefix));
        }
        if !delimiter.is_empty() {
            query.push(("delimiter".to_string(), delimiter));
        }

        let request = build_request(
            &config,
            HttpMethod::Get,
            &bucket,
            "",
            query,
            Vec::new(),
            Vec::new(),
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, body, _) = response_from(&result);
        if status >= 400 {
            return http_error(status, &body);
        }

        let objects: Vec<Value> = elements(&body, "Contents")
            .iter()
            .map(|content| {
                let size = element_text(content, "Size")
                    .and_then(|value| value.trim().parse::<i64>().ok())
                    .unwrap_or(0);
                json!({
                    "key": element_text(content, "Key"),
                    "size": size,
                    "last_modified": element_text(content, "LastModified"),
                })
            })
            .collect();
        let prefixes: Vec<Value> = elements(&body, "CommonPrefixes")
            .iter()
            .filter_map(|block| element_text(block, "Prefix"))
            .map(Value::String)
            .collect();
        let is_truncated = element_text(&body, "IsTruncated").is_some_and(|value| value == "true");

        let mut output = json!({"count": objects.len(), "objects": objects});
        if !prefixes.is_empty() {
            output["common_prefixes"] = Value::Array(prefixes);
        }
        if is_truncated && let Some(token) = element_text(&body, "NextContinuationToken") {
            output["next_continuation_token"] = Value::String(token);
        }
        output
    })
}

fn handler_get_object(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let bucket = optional_str(&args, "bucket", "");
        let key = optional_str(&args, "key", "");
        if bucket.is_empty() || key.is_empty() {
            return error_object("bucket and key are required");
        }
        let max_bytes = optional_i64(&args, "max_bytes", 10000);

        let mut extra = Vec::new();
        if max_bytes > 0 {
            extra.push(("Range".to_string(), format!("bytes=0-{}", max_bytes - 1)));
        }
        let request = build_request(
            &config,
            HttpMethod::Get,
            &bucket,
            &key,
            Vec::new(),
            extra,
            Vec::new(),
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, body, headers) = response_from(&result);
        if status >= 400 {
            return http_error(status, &body);
        }

        let content_type = header_value(&headers, "content-type").unwrap_or_default();
        let mut output = json!({
            "key": key,
            "content_type": content_type,
            "size": header_value(&headers, "content-length"),
            "last_modified": header_value(&headers, "last-modified"),
            "etag": header_value(&headers, "etag"),
        });
        if content_type.contains("text")
            || content_type.contains("json")
            || content_type.contains("xml")
        {
            output["content"] = Value::String(body);
        } else {
            output["content_preview"] =
                Value::String(format!("[binary data, {} bytes]", body.len()));
        }
        output
    })
}

fn handler_put_object(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let bucket = optional_str(&args, "bucket", "");
        let key = optional_str(&args, "key", "");
        if bucket.is_empty() || key.is_empty() {
            return error_object("bucket and key are required");
        }
        let content = optional_str(&args, "content", "");
        if content.is_empty() {
            return error_object("content is required");
        }
        let content_type = optional_str(&args, "content_type", "text/plain");

        let body = content.into_bytes();
        let size = body.len();
        let extra = vec![("content-type".to_string(), content_type)];
        let request = build_request(
            &config,
            HttpMethod::Put,
            &bucket,
            &key,
            Vec::new(),
            extra,
            body,
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, response_body, headers) = response_from(&result);
        if status >= 400 {
            return http_error(status, &response_body);
        }
        json!({
            "result": "uploaded",
            "key": key,
            "etag": header_value(&headers, "etag"),
            "size": size,
        })
    })
}

fn handler_delete_object(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let bucket = optional_str(&args, "bucket", "");
        let key = optional_str(&args, "key", "");
        if bucket.is_empty() || key.is_empty() {
            return error_object("bucket and key are required");
        }
        let request = build_request(
            &config,
            HttpMethod::Delete,
            &bucket,
            &key,
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, body, _) = response_from(&result);
        if status >= 400 {
            return http_error(status, &body);
        }
        json!({"result": "deleted", "key": key})
    })
}

fn handler_copy_object(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let source_bucket = optional_str(&args, "source_bucket", "");
        let source_key = optional_str(&args, "source_key", "");
        let dest_bucket = optional_str(&args, "dest_bucket", "");
        let dest_key = optional_str(&args, "dest_key", "");
        if source_bucket.is_empty()
            || source_key.is_empty()
            || dest_bucket.is_empty()
            || dest_key.is_empty()
        {
            return error_object(
                "source_bucket, source_key, dest_bucket, and dest_key are required",
            );
        }
        let extra = vec![(
            "x-amz-copy-source".to_string(),
            format!("/{source_bucket}/{source_key}"),
        )];
        let request = build_request(
            &config,
            HttpMethod::Put,
            &dest_bucket,
            &dest_key,
            Vec::new(),
            extra,
            Vec::new(),
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, body, _) = response_from(&result);
        if status >= 400 {
            return http_error(status, &body);
        }
        json!({
            "result": "copied",
            "source": format!("{source_bucket}/{source_key}"),
            "destination": format!("{dest_bucket}/{dest_key}"),
        })
    })
}

fn handler_get_object_metadata(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let bucket = optional_str(&args, "bucket", "");
        let key = optional_str(&args, "key", "");
        if bucket.is_empty() || key.is_empty() {
            return error_object("bucket and key are required");
        }
        let request = build_request(
            &config,
            HttpMethod::Head,
            &bucket,
            &key,
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let result = match send(&ctx, &config, request).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let (status, _, headers) = response_from(&result);
        if status == 404 {
            return error_object("Object not found");
        }
        if status >= 400 {
            return error_object(format!("HTTP {status}"));
        }

        let mut metadata = Map::new();
        metadata.insert("key".to_string(), json!(key));
        metadata.insert(
            "content_type".to_string(),
            json!(header_value(&headers, "content-type").unwrap_or_default()),
        );
        metadata.insert(
            "content_length".to_string(),
            json!(header_value(&headers, "content-length")),
        );
        metadata.insert(
            "last_modified".to_string(),
            json!(header_value(&headers, "last-modified")),
        );
        metadata.insert("etag".to_string(), json!(header_value(&headers, "etag")));
        metadata.insert(
            "storage_class".to_string(),
            json!(
                header_value(&headers, "x-amz-storage-class").unwrap_or_else(|| "STANDARD".into())
            ),
        );
        for (name, value) in &headers {
            let lower = name.to_ascii_lowercase();
            if let Some(suffix) = lower.strip_prefix("x-amz-meta-") {
                metadata.insert(format!("meta_{suffix}"), json!(value));
            }
        }
        Value::Object(metadata)
    })
}

fn handler_generate_presigned_url(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let config = match config(&ctx) {
            Ok(config) => config,
            Err(error) => return error,
        };
        let bucket = optional_str(&args, "bucket", "");
        let key = optional_str(&args, "key", "");
        if bucket.is_empty() || key.is_empty() {
            return error_object("bucket and key are required");
        }
        let expires_in = optional_i64(&args, "expires_in", 3600).clamp(1, 604800);

        let (datestamp, amz_date) = now_stamps();
        let credential_scope = format!("{datestamp}/{}/{SERVICE}/aws4_request", config.region);
        let credential = format!("{}/{credential_scope}", config.access_key);
        let host = host_for(&bucket, &config.region);
        let path = format!("/{key}");

        let query = vec![
            (
                "X-Amz-Algorithm".to_string(),
                "AWS4-HMAC-SHA256".to_string(),
            ),
            ("X-Amz-Credential".to_string(), credential),
            ("X-Amz-Date".to_string(), amz_date.clone()),
            ("X-Amz-Expires".to_string(), expires_in.to_string()),
            ("X-Amz-SignedHeaders".to_string(), "host".to_string()),
        ];
        let canonical_qs = canonical_query(&query);
        let canonical_request =
            format!("GET\n{path}\n{canonical_qs}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD");
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );
        let signature = hex(&hmac_sha256(
            &signing_key(&config.secret_key, &datestamp, &config.region),
            string_to_sign.as_bytes(),
        ));
        json!({
            "url": format!("https://{host}{path}?{canonical_qs}&X-Amz-Signature={signature}"),
            "expires_in": expires_in,
            "key": key,
            "bucket": bucket,
        })
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

/// Every tool in this module, in contract order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "s3_copy_object",
                "Copy an object within or between S3 buckets.",
                vec![
                    ParamDef::required("source_bucket", "string"),
                    ParamDef::required("source_key", "string"),
                    ParamDef::required("dest_bucket", "string"),
                    ParamDef::required("dest_key", "string"),
                ],
            ),
            handler_copy_object,
        ),
        RegisteredTool::new(
            definition(
                "s3_delete_object",
                "Delete an object from S3.",
                vec![
                    ParamDef::required("bucket", "string"),
                    ParamDef::required("key", "string"),
                ],
            ),
            handler_delete_object,
        ),
        RegisteredTool::new(
            definition(
                "s3_generate_presigned_url",
                "Generate a pre-signed URL for temporary access to an S3 object.",
                vec![
                    ParamDef::required("bucket", "string"),
                    ParamDef::required("key", "string"),
                    optional("expires_in", "integer", json!(3600)),
                ],
            ),
            handler_generate_presigned_url,
        ),
        RegisteredTool::new(
            definition(
                "s3_get_object",
                "Get an object from S3. Returns text content for small objects.",
                vec![
                    ParamDef::required("bucket", "string"),
                    ParamDef::required("key", "string"),
                    optional("max_bytes", "integer", json!(10000)),
                ],
            ),
            handler_get_object,
        ),
        RegisteredTool::new(
            definition(
                "s3_get_object_metadata",
                "Get object metadata without downloading content (HEAD request).",
                vec![
                    ParamDef::required("bucket", "string"),
                    ParamDef::required("key", "string"),
                ],
            ),
            handler_get_object_metadata,
        ),
        RegisteredTool::new(
            definition(
                "s3_list_buckets",
                "List all S3 buckets in the account.",
                vec![],
            ),
            handler_list_buckets,
        ),
        RegisteredTool::new(
            definition(
                "s3_list_objects",
                "List objects in an S3 bucket.",
                vec![
                    ParamDef::required("bucket", "string"),
                    optional("prefix", "string", json!("")),
                    optional("delimiter", "string", json!("/")),
                    optional("max_keys", "integer", json!(100)),
                ],
            ),
            handler_list_objects,
        ),
        RegisteredTool::new(
            definition(
                "s3_put_object",
                "Upload a text object to S3.",
                vec![
                    ParamDef::required("bucket", "string"),
                    ParamDef::required("key", "string"),
                    ParamDef::required("content", "string"),
                    optional("content_type", "string", json!("text/plain")),
                ],
            ),
            handler_put_object,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            access_key: "AKIDEXAMPLE".to_string(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
            region: "us-east-1".to_string(),
        }
    }

    #[test]
    fn sigv4_matches_a_fixed_vector() {
        let headers = sign_headers(
            "GET",
            "examplebucket.s3.us-east-1.amazonaws.com",
            "/",
            &[
                ("list-type".to_string(), "2".to_string()),
                ("max-keys".to_string(), "100".to_string()),
            ],
            Vec::new(),
            b"",
            &config(),
            "20250101",
            "20250101T000000Z",
        );
        let authorization = headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        assert!(
            authorization.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250101/us-east-1/s3/aws4_request,SignedHeaders=host;x-amz-content-sha256;x-amz-date,Signature="
            ),
            "{authorization}"
        );
        let signature = authorization
            .rsplit("Signature=")
            .next()
            .unwrap_or_default();
        assert_eq!(
            signature,
            "630356e905c23b26d2dd389bc406bd3a01286006ac1074971ae539feeeb1c921"
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20250101/us-east-1/s3/aws4_request,SignedHeaders=host;x-amz-content-sha256;x-amz-date,Signature=630356e905c23b26d2dd389bc406bd3a01286006ac1074971ae539feeeb1c921"
        );
    }

    #[test]
    fn uri_encoding_matches_python_quote() {
        assert_eq!(uri_encode("a b/c+d"), "a%20b%2Fc%2Bd");
        assert_eq!(uri_encode("A-z_0.9~"), "A-z_0.9~");
        assert_eq!(uri_encode("é"), "%C3%A9");
    }

    #[test]
    fn xml_elements_decode_namespaces_and_entities() {
        let body = r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
            <Contents><Key>a&amp;b.txt</Key><Size>3</Size></Contents>
            <CommonPrefixes><Prefix>photos/</Prefix></CommonPrefixes>
            <IsTruncated>true</IsTruncated>
            <NextContinuationToken>tok</NextContinuationToken>
        </ListBucketResult>"#;
        let contents = elements(body, "Contents");
        assert_eq!(contents.len(), 1);
        assert_eq!(element_text(contents[0], "Key").as_deref(), Some("a&b.txt"));
        assert_eq!(element_text(contents[0], "Size").as_deref(), Some("3"));
        assert_eq!(
            elements(body, "CommonPrefixes")
                .first()
                .and_then(|block| element_text(block, "Prefix"))
                .as_deref(),
            Some("photos/")
        );
    }
}
