//! Google Docs documents, formatting and comments (11 actions).
//!
//! Trace: TOOL-08. Upstream:
//! `tools/src/aden_tools/tools/google_docs_tool/google_docs_tool.py`.
//! Credentials: `tools/src/aden_tools/credentials/email.py` (`google` →
//! `GOOGLE_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `google_docs_tool`.
//!
//! Parity: every action calls `https://docs.googleapis.com/v1` or the Drive
//! v3 comment/export endpoints with `Authorization: Bearer <token>`,
//! `Content-Type`/`Accept: application/json`, a 30 s timeout (batch updates
//! and exports use 60 s), the upstream query order (`fields`, `pageSize`,
//! `includeDeleted`, optional `pageToken`; `mimeType`), bodies in upstream
//! insertion order, and the upstream projections (`documentId`/`title` plus
//! the generated document URL; the summed `occurrencesChanged`; the comment
//! `comments`/`nextPageToken` pair; base64 export content).
//!
//! Errors keep the upstream dictionaries: 401/403/404/429 texts,
//! `Google Docs API error (HTTP <status>): <error.message|body>` for other
//! `status >= 400`, the image-URI validation messages, `find_text cannot be
//! empty`, `No formatting options specified`, `Invalid JSON: ...` /
//! `requests_json must be a JSON array of request objects`, and
//! `Request timed out` / `Network error: <message>` for transport failures
//! (the latter redacts the access token, R-018).
//!
//! Known differences: the `account` parameter is accepted but not routed —
//! the credential adapter exposes only `get(name)`, so the `google` credential
//! is used for every account (as in `github_tool`); an undecodable success
//! body returns `{"error": "Invalid JSON response: ..."}` instead of raising;
//! `requests_json` parse errors carry serde text after the upstream prefix
//! (ADR-003/R-036); and the image-scheme list is rendered in a fixed
//! `https, http` order because upstream joins a Python set whose iteration
//! order is hash-randomized.

use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine as _;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "google_docs_tool";
/// Google Docs API v1 root.
pub const DOCS_API_BASE: &str = "https://docs.googleapis.com/v1";
/// Google Drive API v3 root (comments and export).
pub const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
/// Upstream timeout for document calls.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream timeout for batch updates and exports.
pub const LONG_TIMEOUT: Duration = Duration::from_secs(60);
/// Credential-store key registered by `credentials/email.py`.
pub const CREDENTIAL_NAME: &str = "google";
/// Environment variable backing the OAuth access token.
pub const ENV_VAR: &str = "GOOGLE_ACCESS_TOKEN";
/// Allowed image schemes (upstream `ALLOWED_IMAGE_SCHEMES`).
pub const ALLOWED_IMAGE_SCHEMES: &[&str] = &["https", "http"];
/// Upstream `URL_PATTERN` (translated to the `regex` crate; `(?i)`).
pub const URL_PATTERN: &str = concat!(
    r"(?i)^https?://",
    r"(?:(?:[A-Z0-9](?:[A-Z0-9-]{0,61}[A-Z0-9])?\.)+[A-Z]{2,6}\.?|",
    r"localhost|",
    r"\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})",
    r"(?::\d+)?",
    r"(?:/?|[/?]\S+)$",
);

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Access token: credential adapter first, environment fallback.
fn access_token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_VAR),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Google Docs credentials not configured",
        "help": "Set GOOGLE_ACCESS_TOKEN environment variable or configure 'google' via credential store",
    })
}

fn client(ctx: &ToolContext) -> Result<String, Value> {
    access_token(ctx).ok_or_else(auth_error)
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn query_pairs(query: &[(&str, String)]) -> Vec<(String, String)> {
    query
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn build_get(token: &str, url: String, query: &[(&str, String)], timeout: Duration) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Get,
        url,
        query: query_pairs(query),
        headers: headers(token),
        body: None,
        timeout,
        follow_redirects: false,
    }
}

fn build_post(
    token: &str,
    url: String,
    query: &[(&str, String)],
    body: &Value,
    timeout: Duration,
) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Post,
        url,
        query: query_pairs(query),
        headers: headers(token),
        body: Some(body.to_string()),
        timeout,
        follow_redirects: false,
    }
}

/// Upstream `_handle_response`.
fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid or expired Google access token"),
        403 => error_object(
            "Insufficient permissions. Check your Google API scopes. Required scopes: \
             https://www.googleapis.com/auth/documents",
        ),
        404 => error_object("Document not found"),
        429 => error_object("Google API rate limit exceeded. Try again later."),
        status if status >= 400 => error_object(format!(
            "Google Docs API error (HTTP {status}): {}",
            error_detail(body)
        )),
        _ => match serde_json::from_str::<Value>(body) {
            Ok(value) => value,
            Err(_) => error_object(format!("Invalid JSON response: {body}")),
        },
    }
}

/// `error_data.get("error", {}).get("message", response.text)`.
fn error_detail(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(value) => value
            .get("error")
            .and_then(|error| error.get("message"))
            .map_or_else(|| body.to_string(), python_str),
        Err(_) => body.to_string(),
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// Map a transport failure with token redaction (R-018).
fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Network error: {message}"))
        }
    }
}

async fn send_value(ctx: &ToolContext, request: HttpRequest, token: &str) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

/// Python `value.get(key, default)`.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// Optional string forwarded only when Python's `if value:` holds.
fn optional_truthy_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        Some(Value::String(_)) | None | Some(Value::Null) => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Optional tri-state boolean: absent/null → `None`, booleans/strings → value.
fn optional_tristate_bool(args: &Map<String, Value>, name: &str) -> Option<bool> {
    match args.get(name) {
        Some(Value::Bool(flag)) => Some(*flag),
        Some(Value::String(text)) => Some(text.eq_ignore_ascii_case("true")),
        _ => None,
    }
}

/// Optional float that preserves `None` (`null`/absent) instead of a default.
fn optional_f64(args: &Map<String, Value>, name: &str) -> Option<f64> {
    match args.get(name) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Optional integer that preserves `None`.
fn optional_tristate_i64(args: &Map<String, Value>, name: &str) -> Option<i64> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Required integer argument.
fn required_i64(args: &Map<String, Value>, name: &str) -> Result<i64, Value> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .ok_or_else(|| error_object(format!("Invalid integer for '{name}'"))),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| error_object(format!("Invalid integer for '{name}'"))),
        Some(Value::Null) | None => {
            Err(error_object(format!("Missing required argument: '{name}'")))
        }
        Some(other) => Err(error_object(format!(
            "Invalid integer for '{name}': {}",
            other
        ))),
    }
}

// ---------------------------------------------------------------------------
// Image URI validation
// ---------------------------------------------------------------------------

static URL_PATTERN_REGEX: OnceLock<Option<Regex>> = OnceLock::new();

fn url_pattern() -> Option<&'static Regex> {
    URL_PATTERN_REGEX
        .get_or_init(|| Regex::new(URL_PATTERN).ok())
        .as_ref()
}

/// Python `urlparse(uri).scheme` (lowercased, empty when invalid).
fn uri_scheme(uri: &str) -> Option<String> {
    let (scheme, _) = uri.split_once(':')?;
    let mut characters = scheme.chars();
    let first = characters.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !characters
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

/// Python `urlparse(uri).netloc`.
fn uri_netloc(uri: &str) -> &str {
    let rest = match uri.split_once("://") {
        Some((_, rest)) => rest,
        None => return "",
    };
    match rest.find(['/', '?', '#']) {
        Some(index) => &rest[..index],
        None => rest,
    }
}

/// Upstream `_validate_image_uri`: `None` when valid, else the error object.
fn validate_image_uri(uri: &str) -> Option<Value> {
    if uri.trim().is_empty() {
        return Some(error_object("Image URI cannot be empty"));
    }

    let Some(scheme) = uri_scheme(uri) else {
        return Some(error_object(
            "Invalid image URI: missing scheme. Use https:// or http://",
        ));
    };

    if !ALLOWED_IMAGE_SCHEMES.contains(&scheme.as_str()) {
        return Some(error_object(format!(
            "Invalid image URI scheme: '{scheme}'. Only {} are allowed.",
            ALLOWED_IMAGE_SCHEMES.join(", ")
        )));
    }

    let matched = match url_pattern() {
        Some(pattern) => pattern.is_match(uri),
        None => false,
    };
    if !matched {
        return Some(error_object(format!("Invalid image URI format: '{uri}'")));
    }

    if uri_netloc(uri).is_empty() {
        return Some(error_object("Invalid image URI: missing domain"));
    }

    None
}

/// Upstream `_get_document_end_index`.
fn document_end_index(doc: &Value) -> i64 {
    let content = doc
        .get("body")
        .and_then(|body| body.get("content"))
        .and_then(Value::as_array);
    match content {
        Some(items) if !items.is_empty() => {
            let last = &items[items.len() - 1];
            let end_index = last.get("endIndex").and_then(Value::as_i64).unwrap_or(1);
            end_index - 1
        }
        _ => 1,
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_create_document(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("Missing required argument: 'title'");
        };
        let body = json!({"title": title});
        let result = send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents"),
                &[],
                &body,
                TIMEOUT,
            ),
            &token,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let document_id = get_or(&result, "documentId", Value::Null);
        json!({
            "document_id": document_id,
            "title": get_or(&result, "title", Value::Null),
            "document_url": format!(
                "https://docs.google.com/document/d/{}/edit",
                python_str(&document_id)
            ),
        })
    })
}

fn handler_get_document(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        send_value(
            &ctx,
            build_get(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}"),
                &[],
                TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_insert_text(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(text) = required_str(&args, "text") else {
            return error_object("Missing required argument: 'text'");
        };
        let index = optional_tristate_i64(&args, "index");
        let mut location = Map::new();
        match index {
            Some(index) => {
                location.insert("index".to_string(), json!(index));
            }
            None => {
                let doc = send_value(
                    &ctx,
                    build_get(
                        &token,
                        format!("{DOCS_API_BASE}/documents/{document_id}"),
                        &[],
                        TIMEOUT,
                    ),
                    &token,
                )
                .await;
                if doc.get("error").is_some() {
                    return doc;
                }
                location.insert("index".to_string(), json!(document_end_index(&doc)));
            }
        }
        let request = json!({
            "insertText": {
                "location": Value::Object(location),
                "text": text,
            }
        });
        let body = json!({"requests": [request]});
        send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}:batchUpdate"),
                &[],
                &body,
                LONG_TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_replace_all_text(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(find_text) = required_str(&args, "find_text") else {
            return error_object("Missing required argument: 'find_text'");
        };
        let Ok(replace_text) = required_str(&args, "replace_text") else {
            return error_object("Missing required argument: 'replace_text'");
        };
        if find_text.is_empty() {
            return error_object("find_text cannot be empty");
        }
        let match_case = optional_bool(&args, "match_case", true);
        let request = json!({
            "replaceAllText": {
                "containsText": {
                    "text": find_text,
                    "matchCase": match_case,
                },
                "replaceText": replace_text,
            }
        });
        let body = json!({"requests": [request]});
        let result = send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}:batchUpdate"),
                &[],
                &body,
                LONG_TIMEOUT,
            ),
            &token,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let occurrences = result
            .get("replies")
            .and_then(Value::as_array)
            .map_or(0, |replies| {
                replies.iter().fold(0i64, |total, reply| {
                    let changed = reply
                        .get("replaceAllText")
                        .and_then(|replace| replace.get("occurrencesChanged"))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    total + changed
                })
            });
        json!({
            "document_id": document_id,
            "find_text": find_text,
            "replace_text": replace_text,
            "occurrences_replaced": occurrences,
        })
    })
}

fn handler_insert_image(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(image_uri) = required_str(&args, "image_uri") else {
            return error_object("Missing required argument: 'image_uri'");
        };
        let Ok(index) = required_i64(&args, "index") else {
            return error_object("Missing required argument: 'index'");
        };
        if let Some(error) = validate_image_uri(&image_uri) {
            return error;
        }
        let width_pt = optional_f64(&args, "width_pt");
        let height_pt = optional_f64(&args, "height_pt");
        let mut insert = Map::new();
        insert.insert("location".to_string(), json!({"index": index}));
        insert.insert("uri".to_string(), json!(image_uri));
        if width_pt.is_some() || height_pt.is_some() {
            let mut object_size = Map::new();
            if let Some(width) = width_pt {
                object_size.insert(
                    "width".to_string(),
                    json!({"magnitude": width, "unit": "PT"}),
                );
            }
            if let Some(height) = height_pt {
                object_size.insert(
                    "height".to_string(),
                    json!({"magnitude": height, "unit": "PT"}),
                );
            }
            insert.insert("objectSize".to_string(), Value::Object(object_size));
        }
        let request = json!({"insertInlineImage": Value::Object(insert)});
        let body = json!({"requests": [request]});
        send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}:batchUpdate"),
                &[],
                &body,
                LONG_TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_format_text(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(start_index) = required_i64(&args, "start_index") else {
            return error_object("Missing required argument: 'start_index'");
        };
        let Ok(end_index) = required_i64(&args, "end_index") else {
            return error_object("Missing required argument: 'end_index'");
        };

        let mut text_style = Map::new();
        let mut fields: Vec<&str> = Vec::new();
        if let Some(bold) = optional_tristate_bool(&args, "bold") {
            text_style.insert("bold".to_string(), json!(bold));
            fields.push("bold");
        }
        if let Some(italic) = optional_tristate_bool(&args, "italic") {
            text_style.insert("italic".to_string(), json!(italic));
            fields.push("italic");
        }
        if let Some(underline) = optional_tristate_bool(&args, "underline") {
            text_style.insert("underline".to_string(), json!(underline));
            fields.push("underline");
        }
        if let Some(font_size) = optional_f64(&args, "font_size_pt") {
            text_style.insert(
                "fontSize".to_string(),
                json!({"magnitude": font_size, "unit": "PT"}),
            );
            fields.push("fontSize");
        }
        let red = optional_f64(&args, "foreground_color_red");
        let green = optional_f64(&args, "foreground_color_green");
        let blue = optional_f64(&args, "foreground_color_blue");
        if red.is_some() || green.is_some() || blue.is_some() {
            text_style.insert(
                "foregroundColor".to_string(),
                json!({
                    "color": {
                        "rgbColor": {
                            "red": red.unwrap_or(0.0),
                            "green": green.unwrap_or(0.0),
                            "blue": blue.unwrap_or(0.0),
                        }
                    }
                }),
            );
            fields.push("foregroundColor");
        }

        if fields.is_empty() {
            return error_object("No formatting options specified");
        }

        let request = json!({
            "updateTextStyle": {
                "range": {
                    "startIndex": start_index,
                    "endIndex": end_index,
                },
                "textStyle": Value::Object(text_style),
                "fields": fields.join(","),
            }
        });
        let body = json!({"requests": [request]});
        send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}:batchUpdate"),
                &[],
                &body,
                LONG_TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_batch_update(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(requests_json) = required_str(&args, "requests_json") else {
            return error_object("Missing required argument: 'requests_json'");
        };
        let requests = match serde_json::from_str::<Value>(&requests_json) {
            Ok(Value::Array(requests)) => requests,
            Ok(_) => return error_object("requests_json must be a JSON array of request objects"),
            Err(error) => return error_object(format!("Invalid JSON: {error}")),
        };
        let body = json!({"requests": requests});
        send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}:batchUpdate"),
                &[],
                &body,
                LONG_TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_create_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(start_index) = required_i64(&args, "start_index") else {
            return error_object("Missing required argument: 'start_index'");
        };
        let Ok(end_index) = required_i64(&args, "end_index") else {
            return error_object("Missing required argument: 'end_index'");
        };
        let list_type = optional_str(&args, "list_type", "bullet");
        let preset = match list_type.to_lowercase().as_str() {
            "numbered" => "NUMBERED_DECIMAL_ALPHA_ROMAN",
            _ => "BULLET_DISC_CIRCLE_SQUARE",
        };
        let request = json!({
            "createParagraphBullets": {
                "range": {
                    "startIndex": start_index,
                    "endIndex": end_index,
                },
                "bulletPreset": preset,
            }
        });
        let body = json!({"requests": [request]});
        send_value(
            &ctx,
            build_post(
                &token,
                format!("{DOCS_API_BASE}/documents/{document_id}:batchUpdate"),
                &[],
                &body,
                LONG_TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_add_comment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let Ok(content) = required_str(&args, "content") else {
            return error_object("Missing required argument: 'content'");
        };
        let mut body = Map::new();
        body.insert("content".to_string(), json!(content));
        if let Some(quoted_text) = optional_truthy_string(&args, "quoted_text") {
            body.insert(
                "quotedFileContent".to_string(),
                json!({"value": quoted_text}),
            );
        }
        let body = Value::Object(body);
        send_value(
            &ctx,
            build_post(
                &token,
                format!("{DRIVE_API_BASE}/files/{document_id}/comments"),
                &[("fields", "*".to_string())],
                &body,
                TIMEOUT,
            ),
            &token,
        )
        .await
    })
}

fn handler_list_comments(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let page_size = optional_i64(&args, "page_size", 20).clamp(1, 100);
        let page_token = optional_str(&args, "page_token", "");
        let include_deleted = optional_bool(&args, "include_deleted", false);
        let mut query: Vec<(&str, String)> = vec![
            ("fields", "comments(*),nextPageToken".to_string()),
            ("pageSize", page_size.to_string()),
            (
                "includeDeleted",
                if include_deleted { "true" } else { "false" }.to_string(),
            ),
        ];
        if !page_token.is_empty() {
            query.push(("pageToken", page_token));
        }
        let result = send_value(
            &ctx,
            build_get(
                &token,
                format!("{DRIVE_API_BASE}/files/{document_id}/comments"),
                &query,
                TIMEOUT,
            ),
            &token,
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        json!({
            "document_id": document_id,
            "comments": get_or(&result, "comments", json!([])),
            "next_page_token": get_or(&result, "nextPageToken", Value::Null),
        })
    })
}

fn handler_export_content(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(document_id) = required_str(&args, "document_id") else {
            return error_object("Missing required argument: 'document_id'");
        };
        let format = optional_str(&args, "format", "pdf");
        let mime_type = match format.to_lowercase().as_str() {
            "pdf" => "application/pdf",
            "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "txt" => "text/plain",
            "html" => "text/html",
            "odt" => "application/vnd.oasis.opendocument.text",
            "rtf" => "application/rtf",
            "epub" => "application/epub+zip",
            _ => "application/pdf",
        };
        let request = build_get(
            &token,
            format!("{DRIVE_API_BASE}/files/{document_id}/export"),
            &[("mimeType", mime_type.to_string())],
            LONG_TIMEOUT,
        );
        let response = match ctx.http.send_bytes(request).await {
            Ok(response) => response,
            Err(error) => return transport_error(error, &token),
        };
        if response.status == 200 {
            return json!({
                "document_id": document_id,
                "mime_type": mime_type,
                "content_base64": base64::engine::general_purpose::STANDARD.encode(&response.body),
                "size_bytes": response.body.len(),
            });
        }
        handle_response(response.status, &String::from_utf8_lossy(&response.body))
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn account() -> ParamDef {
    ParamDef::optional("account", "string", json!(""))
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "google_docs_create_document",
                "Create a new blank Google Docs document with a specified title.",
                vec![ParamDef::required("title", "string"), account()],
            ),
            handler_create_document,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_get_document",
                "Retrieve the full structural content, metadata, and elements of a document.",
                vec![ParamDef::required("document_id", "string"), account()],
            ),
            handler_get_document,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_insert_text",
                "Insert text at a specific index or at the end of the document.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("text", "string"),
                    ParamDef::optional("index", "integer", json!(null)),
                    account(),
                ],
            ),
            handler_insert_text,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_replace_all_text",
                "Global find-and-replace (ideal for populating templates with dynamic data).",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("find_text", "string"),
                    ParamDef::required("replace_text", "string"),
                    ParamDef::optional("match_case", "boolean", json!(true)),
                    account(),
                ],
            ),
            handler_replace_all_text,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_insert_image",
                "Insert an image into the document body via URI.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("image_uri", "string"),
                    ParamDef::required("index", "integer"),
                    ParamDef::optional("width_pt", "number", json!(null)),
                    ParamDef::optional("height_pt", "number", json!(null)),
                    account(),
                ],
            ),
            handler_insert_image,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_format_text",
                "Apply styling (bold, italic, font size, colors) to specific text ranges.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("start_index", "integer"),
                    ParamDef::required("end_index", "integer"),
                    ParamDef::optional("bold", "boolean", json!(null)),
                    ParamDef::optional("italic", "boolean", json!(null)),
                    ParamDef::optional("underline", "boolean", json!(null)),
                    ParamDef::optional("font_size_pt", "number", json!(null)),
                    ParamDef::optional("foreground_color_red", "number", json!(null)),
                    ParamDef::optional("foreground_color_green", "number", json!(null)),
                    ParamDef::optional("foreground_color_blue", "number", json!(null)),
                    account(),
                ],
            ),
            handler_format_text,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_batch_update",
                "Execute multiple requests (inserts, deletes, formatting) in a single atomic operation.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("requests_json", "string"),
                    account(),
                ],
            ),
            handler_batch_update,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_create_list",
                "Create or modify bulleted and numbered lists within the document.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("start_index", "integer"),
                    ParamDef::required("end_index", "integer"),
                    ParamDef::optional("list_type", "string", json!("bullet")),
                    account(),
                ],
            ),
            handler_create_list,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_add_comment",
                "Create a comment or anchor a discussion thread to a specific text segment.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::required("content", "string"),
                    ParamDef::optional("quoted_text", "string", json!(null)),
                    account(),
                ],
            ),
            handler_add_comment,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_list_comments",
                "Retrieve comments for a document, with pagination support.",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::optional("page_size", "integer", json!(20)),
                    ParamDef::optional("page_token", "string", json!(null)),
                    ParamDef::optional("include_deleted", "boolean", json!(false)),
                    account(),
                ],
            ),
            handler_list_comments,
        ),
        RegisteredTool::new(
            definition(
                "google_docs_export_content",
                "Export the document to different formats (PDF, DOCX, TXT).",
                vec![
                    ParamDef::required("document_id", "string"),
                    ParamDef::optional("format", "string", json!("pdf")),
                    account(),
                ],
            ),
            handler_export_content,
        ),
    ]
}
