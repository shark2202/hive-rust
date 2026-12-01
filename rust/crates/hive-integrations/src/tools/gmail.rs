//! Gmail messages, labels, signatures and drafts (10 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/gmail_tool/gmail_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/email.py` (`google` ->
//! `GOOGLE_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `gmail_tool`. Go reference: none (`go_hive` has no Gmail integration);
//! Python is the parity source.
//!
//! Parity: `https://gmail.googleapis.com/gmail/v1/users/me` with
//! `Authorization: Bearer <token>` and `Content-Type: application/json`, a
//! 30 s timeout, upstream query order (`q`, `maxResults`, optional
//! `pageToken`; `format`), upstream bodies (`ids`/`addLabelIds`/
//! `removeLabelIds`, `raw`/`threadId`, label visibility fields), the status
//! table (200/204 pass, 401/404 texts, `Gmail API error (HTTP <status>):
//! <body>`), path-parameter sanitisation, `_ensure_list` coercion, and the
//! upstream projections. Drafts reproduce Python's `email` serialisation for
//! ASCII content byte for byte (header order, `MIME-Version`,
//! `Content-Transfer-Encoding`, 7bit/base64 bodies) and encode the `raw`
//! field with URL-safe base64.
//!
//! Known differences: the `account` parameter is accepted but not routed —
//! the credential adapter exposes only `get(name)`, so the `google`
//! credential is always used (as in `google_docs_tool`). Multipart reply
//! drafts use a fixed boundary instead of Python's random one; non-ASCII
//! header folding and very long encoded words follow RFC 2047 but need not
//! match Python's exact folding (R-036). Invalid success JSON and transport
//! failures return `{"error": ...}` (R-021) with the token redacted (R-018).

use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "gmail_tool";
/// Gmail API root for the authenticated user.
pub const GMAIL_API_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
/// Upstream timeout (`httpx.request(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/email.py`.
pub const CREDENTIAL_NAME: &str = "google";
/// Environment variable backing the OAuth access token.
pub const ENV_VAR: &str = "GOOGLE_ACCESS_TOKEN";
/// Deterministic multipart boundary (upstream generates a random 19-digit
/// value for every call; Gmail accepts any boundary).
pub const MULTIPART_BOUNDARY: &str = "===============0000000000000000001==";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Gmail credentials not configured",
        "help": "Connect Gmail via hive.adenhq.com",
    })
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

/// Send a request and return `(status, body)`, or the redacted transport text.
async fn send_raw(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Result<(u16, String), String> {
    let request = HttpRequest {
        method,
        url: format!("{GMAIL_API_BASE}/{path}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => Ok((response.status, response.body)),
        Err(HttpError::Timeout) => Err("timed out".to_string()),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => {
            Err(message.replace(token, "[REDACTED]"))
        }
    }
}

fn transport_object(message: String) -> Value {
    error_object(format!("Request failed: {message}"))
}

async fn send(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Result<(u16, String), Value> {
    send_raw(ctx, token, method, path, query, body)
        .await
        .map_err(transport_object)
}

/// `_handle_error`: `None` for 200/204, else the upstream error object.
fn handle_error(status: u16, body: &str) -> Option<Value> {
    match status {
        200 | 204 => None,
        401 => Some(json!({
            "error": "Gmail token expired or invalid",
            "help": "Re-authorize via hive.adenhq.com",
        })),
        404 => Some(error_object("Message not found")),
        _ => Some(error_object(format!(
            "Gmail API error (HTTP {status}): {body}"
        ))),
    }
}

fn decode_json(body: &str) -> Result<Value, Value> {
    serde_json::from_str(body).map_err(|_| error_object(format!("Invalid JSON response: {body}")))
}

fn sanitize_path_param(value: &str, name: &str) -> Result<String, Value> {
    if value.contains('/') || value.contains("..") {
        Err(error_object(format!(
            "Invalid {name}: cannot contain '/' or '..'"
        )))
    } else {
        Ok(value.to_string())
    }
}

fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// Python truthiness for JSON values (`if value:`).
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)`.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => other.to_string(),
    }
}

/// Upstream `_ensure_list`: a bare string becomes a one-element list.
fn ensure_string_list(value: Option<&Value>) -> Option<Vec<String>> {
    match value {
        Some(Value::String(text)) => Some(vec![text.clone()]),
        Some(Value::Array(items)) => Some(items.iter().map(py_str).collect()),
        None | Some(Value::Null) => None,
        Some(other) => Some(vec![py_str(other)]),
    }
}

/// Python repr of a string (single quotes unless that needs escaping).
fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character == quote => {
                out.push('\\');
                out.push(character);
            }
            character => out.push(character),
        }
    }
    out.push(quote);
    out
}

/// Python repr of a string list (`None` when the list is absent).
fn python_repr_list(value: Option<&Vec<String>>) -> String {
    match value {
        None => "None".to_string(),
        Some(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|item| python_repr_str(item))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn labels_required_error(add: Option<&Vec<String>>, remove: Option<&Vec<String>>) -> Value {
    error_object(format!(
        "At least one of add_labels or remove_labels is required. Received \
         add_labels={}, remove_labels={}. Pass label IDs like \
         add_labels=[\"STARRED\"] or remove_labels=[\"INBOX\"].",
        python_repr_list(add),
        python_repr_list(remove),
    ))
}

// ---------------------------------------------------------------------------
// Message parsing
// ---------------------------------------------------------------------------

fn parse_headers(headers: &[Value]) -> Map<String, Value> {
    let mut result = Map::new();
    for header in headers {
        let name = header
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if matches!(name.as_str(), "subject" | "from" | "to" | "date" | "cc") {
            result.insert(name, get_or(header, "value", json!("")));
        }
    }
    result
}

/// Python `base64.urlsafe_b64decode(data).decode("utf-8")`, `None` on any
/// decoding failure.
fn decode_b64url(data: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(data)
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// `_extract_body`: direct payload body, then top-level `text/plain` and
/// `text/html` parts.
fn extract_body(payload: &Value) -> Option<String> {
    if let Some(data) = payload
        .get("body")
        .and_then(|body| body.get("data"))
        .and_then(Value::as_str)
        && !data.is_empty()
        && let Some(text) = decode_b64url(data)
    {
        return Some(text);
    }
    let parts = payload
        .get("parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for mime_type in ["text/plain", "text/html"] {
        for part in &parts {
            if part.get("mimeType").and_then(Value::as_str) != Some(mime_type) {
                continue;
            }
            if let Some(data) = part
                .get("body")
                .and_then(|body| body.get("data"))
                .and_then(Value::as_str)
                && !data.is_empty()
                && let Some(text) = decode_b64url(data)
            {
                return Some(text);
            }
        }
    }
    None
}

/// Recursive HTML/plain extraction used when quoting a reply (UTF-8
/// replacement on invalid bytes, like `errors="replace"`).
fn extract_body_recursive(payload: &Value, mime_type: &str) -> Option<String> {
    if payload.get("mimeType").and_then(Value::as_str) == Some(mime_type)
        && let Some(data) = payload
            .get("body")
            .and_then(|body| body.get("data"))
            .and_then(Value::as_str)
        && !data.is_empty()
        && let Ok(bytes) = base64::engine::general_purpose::URL_SAFE.decode(data)
    {
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    for part in payload
        .get("parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if let Some(found) = extract_body_recursive(&part, mime_type) {
            return Some(found);
        }
    }
    None
}

/// Project one message the way `gmail_get_message` does.
fn message_projection(data: &Value, format: &str) -> Value {
    let mut result = Map::new();
    result.insert("id".to_string(), get_or(data, "id", Value::Null));
    result.insert(
        "threadId".to_string(),
        get_or(data, "threadId", Value::Null),
    );
    result.insert("labels".to_string(), get_or(data, "labelIds", json!([])));
    result.insert("snippet".to_string(), get_or(data, "snippet", json!("")));

    let payload = data.get("payload").cloned().unwrap_or_else(|| json!({}));
    if let Some(headers) = payload.get("headers").and_then(Value::as_array)
        && !headers.is_empty()
    {
        for (name, value) in parse_headers(headers) {
            result.insert(name, value);
        }
    }

    if format == "full"
        && let Some(body) = extract_body(&payload)
        && !body.is_empty()
    {
        result.insert("body".to_string(), json!(body));
    }
    Value::Object(result)
}

// ---------------------------------------------------------------------------
// MIME construction (Python `email.mime.text` / `email.mime.multipart`)
// ---------------------------------------------------------------------------

struct EncodedBody {
    charset: &'static str,
    transfer: &'static str,
    payload: String,
}

/// Python `MIMEText(..., "html")` body encoding: us-ascii 7bit or utf-8
/// base64 wrapped at 76 characters with a trailing newline.
fn encode_body(text: &str) -> EncodedBody {
    if text.is_ascii() {
        EncodedBody {
            charset: "us-ascii",
            transfer: "7bit",
            payload: text.to_string(),
        }
    } else {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        let mut wrapped = String::new();
        for chunk in encoded.as_bytes().chunks(76) {
            wrapped.push_str(&String::from_utf8_lossy(chunk));
            wrapped.push('\n');
        }
        EncodedBody {
            charset: "utf-8",
            transfer: "base64",
            payload: wrapped,
        }
    }
}

/// RFC 2047 base64 encoded-word folding for non-ASCII header values.
fn encode_header(value: &str) -> String {
    if value.is_ascii() {
        return value.to_string();
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for character in value.chars() {
        let mut candidate = current.clone();
        candidate.push(character);
        if candidate.len() > 45 && !current.is_empty() {
            chunks.push(current);
            current = String::new();
        }
        current.push(character);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
        .iter()
        .map(|chunk| {
            format!(
                "=?utf-8?b?{}?=",
                base64::engine::general_purpose::STANDARD.encode(chunk.as_bytes())
            )
        })
        .collect::<Vec<_>>()
        .join("\n ")
}

fn subpart(text: &str) -> String {
    let body = encode_body(text);
    format!(
        "Content-Type: text/html; charset=\"{}\"\n\
         MIME-Version: 1.0\n\
         Content-Transfer-Encoding: {}\n\n\
         {}",
        body.charset, body.transfer, body.payload
    )
}

fn single_mime(html: &str, to: &str, subject: &str) -> Vec<u8> {
    let body = encode_body(html);
    format!(
        "Content-Type: text/html; charset=\"{}\"\n\
         MIME-Version: 1.0\n\
         Content-Transfer-Encoding: {}\n\
         To: {}\n\
         Subject: {}\n\n\
         {}",
        body.charset,
        body.transfer,
        encode_header(to),
        encode_header(subject),
        body.payload
    )
    .into_bytes()
}

fn multipart_mime(html: &str, to: &str, subject: &str, in_reply_to: &str) -> Vec<u8> {
    let part = subpart(html);
    let mut out = format!(
        "Content-Type: multipart/alternative;\n\
         \x20boundary=\"{MULTIPART_BOUNDARY}\"\n\
         MIME-Version: 1.0\n\
         To: {}\n\
         Subject: {}\n\
         In-Reply-To: {in_reply_to}\n\
         References: {in_reply_to}\n\n\
         --{MULTIPART_BOUNDARY}\n\
         {part}",
        encode_header(to),
        encode_header(subject),
    );
    if !part.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!("--{MULTIPART_BOUNDARY}--\n"));
    out.into_bytes()
}

/// Python `html.escape(text)` (quote=True).
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            character => out.push(character),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let max_results = optional_i64(&args, "max_results", 100).clamp(1, 500);
        let mut query = vec![
            ("q".to_string(), optional_str(&args, "query", "is:unread")),
            ("maxResults".to_string(), max_results.to_string()),
        ];
        let page_token = optional_str(&args, "page_token", "");
        if !page_token.is_empty() {
            query.push(("pageToken".to_string(), page_token));
        }
        let (status, body) =
            match send(&ctx, &token, HttpMethod::Get, "messages", query, None).await {
                Ok(response) => response,
                Err(error) => return error,
            };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };
        json!({
            "messages": get_or(&data, "messages", json!([])),
            "result_size_estimate": get_or(&data, "resultSizeEstimate", json!(0)),
            "next_page_token": get_or(&data, "nextPageToken", Value::Null),
        })
    })
}

fn handler_get_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let message_id = optional_str(&args, "message_id", "");
        if message_id.is_empty() {
            return error_object("message_id is required");
        }
        let message_id = match sanitize_path_param(&message_id, "message_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let format = optional_str(&args, "format", "metadata");
        let query = vec![("format".to_string(), format.clone())];
        let (status, body) = match send(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("messages/{message_id}"),
            query,
            None,
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };
        message_projection(&data, &format)
    })
}

fn handler_trash_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let message_id = optional_str(&args, "message_id", "");
        if message_id.is_empty() {
            return error_object("message_id is required");
        }
        let message_id = match sanitize_path_param(&message_id, "message_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let (status, body) = match send(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("messages/{message_id}/trash"),
            Vec::new(),
            None,
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        json!({"success": true, "message_id": message_id})
    })
}

fn handler_modify_message(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let add_labels = ensure_string_list(args.get("add_labels"));
        let remove_labels = ensure_string_list(args.get("remove_labels"));

        let message_id = optional_str(&args, "message_id", "");
        if message_id.is_empty() {
            return error_object("message_id is required");
        }
        let message_id = match sanitize_path_param(&message_id, "message_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let add_empty = add_labels.as_ref().is_none_or(Vec::is_empty);
        let remove_empty = remove_labels.as_ref().is_none_or(Vec::is_empty);
        if add_empty && remove_empty {
            return labels_required_error(add_labels.as_ref(), remove_labels.as_ref());
        }

        let mut body = Map::new();
        if let Some(add_labels) = add_labels.filter(|labels| !labels.is_empty()) {
            body.insert("addLabelIds".to_string(), json!(add_labels));
        }
        if let Some(remove_labels) = remove_labels.filter(|labels| !labels.is_empty()) {
            body.insert("removeLabelIds".to_string(), json!(remove_labels));
        }
        let (status, body) = match send(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("messages/{message_id}/modify"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };
        json!({
            "success": true,
            "message_id": message_id,
            "labels": get_or(&data, "labelIds", json!([])),
        })
    })
}

fn handler_batch_modify_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let message_ids = ensure_string_list(args.get("message_ids")).unwrap_or_default();
        let add_labels = ensure_string_list(args.get("add_labels"));
        let remove_labels = ensure_string_list(args.get("remove_labels"));
        if message_ids.is_empty() {
            return error_object("message_ids list is required and must not be empty");
        }
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let add_empty = add_labels.as_ref().is_none_or(Vec::is_empty);
        let remove_empty = remove_labels.as_ref().is_none_or(Vec::is_empty);
        if add_empty && remove_empty {
            return labels_required_error(add_labels.as_ref(), remove_labels.as_ref());
        }

        let mut body = Map::new();
        body.insert("ids".to_string(), json!(message_ids));
        if let Some(add_labels) = add_labels.filter(|labels| !labels.is_empty()) {
            body.insert("addLabelIds".to_string(), json!(add_labels));
        }
        if let Some(remove_labels) = remove_labels.filter(|labels| !labels.is_empty()) {
            body.insert("removeLabelIds".to_string(), json!(remove_labels));
        }
        let (status, body) = match send(
            &ctx,
            &token,
            HttpMethod::Post,
            "messages/batchModify",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        json!({"success": true, "count": message_ids.len()})
    })
}

fn merge_error(message_id: &str, error: &Value) -> Value {
    let mut merged = Map::new();
    merged.insert("message_id".to_string(), json!(message_id));
    if let Some(object) = error.as_object() {
        for (key, value) in object {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

fn handler_batch_get_messages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let message_ids = ensure_string_list(args.get("message_ids")).unwrap_or_default();
        if message_ids.is_empty() {
            return error_object("message_ids list is required and must not be empty");
        }
        if message_ids.len() > 50 {
            return error_object("Maximum 50 message IDs per call");
        }
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let format = optional_str(&args, "format", "metadata");

        let mut messages = Vec::new();
        let mut errors = Vec::new();
        for message_id in message_ids {
            let sanitized = match sanitize_path_param(&message_id, "message_id") {
                Ok(value) => value,
                Err(error) => {
                    errors.push(merge_error(&message_id, &error));
                    continue;
                }
            };
            let query = vec![("format".to_string(), format.clone())];
            let (status, body) = match send_raw(
                &ctx,
                &token,
                HttpMethod::Get,
                &format!("messages/{sanitized}"),
                query,
                None,
            )
            .await
            {
                Ok(response) => response,
                Err(message) => {
                    errors.push(json!({
                        "message_id": message_id,
                        "error": format!("Request failed: {message}"),
                    }));
                    continue;
                }
            };
            if let Some(error) = handle_error(status, &body) {
                errors.push(merge_error(&message_id, &error));
                continue;
            }
            let data = match decode_json(&body) {
                Ok(data) => data,
                Err(error) => {
                    errors.push(merge_error(&message_id, &error));
                    continue;
                }
            };
            messages.push(message_projection(&data, &format));
        }
        json!({
            "messages": messages,
            "count": messages.len(),
            "errors": errors,
        })
    })
}

fn handler_create_draft(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let html = optional_str(&args, "html", "");
        if html.is_empty() {
            return error_object("Email body (html) is required");
        }
        let Some(token) = token(&ctx) else {
            return auth_error();
        };

        let mut to = optional_str(&args, "to", "");
        let mut subject = optional_str(&args, "subject", "");
        let signature = optional_str(&args, "signature", "");
        let reply_to_message_id = optional_str(&args, "reply_to_message_id", "");
        let sig_block = if signature.is_empty() {
            String::new()
        } else {
            format!("<br><br>{signature}")
        };

        let (full_html, thread_id, in_reply_to);
        if reply_to_message_id.is_empty() {
            if to.trim().is_empty() {
                return error_object("Recipient email (to) is required");
            }
            if subject.trim().is_empty() {
                return error_object("Subject is required");
            }
            full_html = format!("{html}{sig_block}");
            thread_id = String::new();
            in_reply_to = String::new();
        } else {
            let reply_id = match sanitize_path_param(&reply_to_message_id, "reply_to_message_id") {
                Ok(value) => value,
                Err(error) => return error,
            };
            let (status, body) = match send_raw(
                &ctx,
                &token,
                HttpMethod::Get,
                &format!("messages/{reply_id}"),
                vec![("format".to_string(), "full".to_string())],
                None,
            )
            .await
            {
                Ok(response) => response,
                Err(message) => {
                    return error_object(format!("Failed to fetch original message: {message}"));
                }
            };
            if let Some(error) = handle_error(status, &body) {
                return error;
            }
            let data = match decode_json(&body) {
                Ok(data) => data,
                Err(error) => return error,
            };
            thread_id = data
                .get("threadId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let payload = data.get("payload").cloned().unwrap_or_else(|| json!({}));
            let mut original_headers = Map::new();
            for header in payload
                .get("headers")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                if let (Some(name), Some(value)) = (
                    header.get("name").and_then(Value::as_str),
                    header.get("value").and_then(Value::as_str),
                ) {
                    original_headers.insert(name.to_string(), json!(value));
                }
            }
            let message_id = original_headers
                .get("Message-ID")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .or_else(|| original_headers.get("Message-Id").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            let original_subject = original_headers
                .get("Subject")
                .and_then(Value::as_str)
                .unwrap_or("");
            let original_from = original_headers
                .get("From")
                .and_then(Value::as_str)
                .unwrap_or("");
            let original_date = original_headers
                .get("Date")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !original_from.is_empty() {
                to = original_from.to_string();
            }
            subject = if original_subject.to_lowercase().starts_with("re:") {
                original_subject.to_string()
            } else {
                format!("Re: {original_subject}")
            };

            let original_html =
                extract_body_recursive(&payload, "text/html").unwrap_or_else(|| {
                    let text = extract_body_recursive(&payload, "text/plain").unwrap_or_default();
                    format!("<pre>{}</pre>", html_escape(&text))
                });
            let quoted = format!(
                "<br><br><div class=\"gmail_quote\"><div>On {original_date}, {original_from} \
                 wrote:</div><blockquote style=\"margin:0 0 0 .8ex;border-left:1px #ccc \
                 solid;padding-left:1ex\">{original_html}</blockquote></div>"
            );
            full_html = format!("{html}{sig_block}{quoted}");
            in_reply_to = message_id;
        }

        let raw_bytes = if in_reply_to.is_empty() {
            single_mime(&full_html, &to, &subject)
        } else {
            multipart_mime(&full_html, &to, &subject, &in_reply_to)
        };
        let raw = base64::engine::general_purpose::URL_SAFE.encode(raw_bytes);

        let mut message = Map::new();
        message.insert("raw".to_string(), json!(raw));
        if !thread_id.is_empty() {
            message.insert("threadId".to_string(), json!(thread_id));
        }
        let (status, body) = match send(
            &ctx,
            &token,
            HttpMethod::Post,
            "drafts",
            Vec::new(),
            Some(json!({"message": message})),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };
        let mut result = Map::new();
        result.insert("success".to_string(), json!(true));
        result.insert("draft_id".to_string(), get_or(&data, "id", json!("")));
        result.insert(
            "message_id".to_string(),
            data.get("message")
                .and_then(|message| message.get("id"))
                .cloned()
                .unwrap_or_else(|| json!("")),
        );
        if !thread_id.is_empty() {
            result.insert("thread_id".to_string(), json!(thread_id));
        }
        Value::Object(result)
    })
}

fn handler_get_signature(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let send_as_email = optional_str(&args, "send_as_email", "");
        let path = if send_as_email.is_empty() {
            "settings/sendAs".to_string()
        } else {
            let send_as_email = match sanitize_path_param(&send_as_email, "send_as_email") {
                Ok(value) => value,
                Err(error) => return error,
            };
            format!("settings/sendAs/{send_as_email}")
        };
        let (status, body) =
            match send(&ctx, &token, HttpMethod::Get, &path, Vec::new(), None).await {
                Ok(response) => response,
                Err(error) => return error,
            };
        if status == 403 {
            return json!({
                "error": "Missing OAuth scope: gmail.settings.basic",
                "help": "Reading Gmail signatures requires the gmail.settings.basic scope. \
                         Reconnect Gmail via hive.adenhq.com to grant it, or pass the \
                         signature directly to gmail_create_draft.",
            });
        }
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };

        let alias = if !send_as_email.is_empty() {
            data
        } else {
            let aliases = data
                .get("sendAs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let primary = aliases
                .iter()
                .find(|alias| alias.get("isPrimary").is_some_and(is_truthy));
            match primary.or_else(|| aliases.first()) {
                Some(alias) => alias.clone(),
                None => return error_object("No send-as aliases found on this account"),
            }
        };

        let signature = alias
            .get("signature")
            .filter(|value| is_truthy(value))
            .cloned()
            .unwrap_or_else(|| json!(""));
        json!({
            "signature": signature,
            "send_as_email": get_or(&alias, "sendAsEmail", json!("")),
            "display_name": get_or(&alias, "displayName", json!("")),
            "is_primary": alias.get("isPrimary").is_some_and(is_truthy),
        })
    })
}

fn handler_list_labels(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let _ = &args;
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let (status, body) =
            match send(&ctx, &token, HttpMethod::Get, "labels", Vec::new(), None).await {
                Ok(response) => response,
                Err(error) => return error,
            };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };
        json!({"labels": get_or(&data, "labels", json!([]))})
    })
}

fn handler_create_label(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let name = optional_str(&args, "name", "");
        if name.trim().is_empty() {
            return error_object("Label name is required");
        }
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let body = json!({
            "name": name,
            "labelListVisibility": optional_str(
                &args,
                "label_list_visibility",
                "labelShow",
            ),
            "messageListVisibility": optional_str(&args, "message_list_visibility", "show"),
        });
        let (status, body) = match send(
            &ctx,
            &token,
            HttpMethod::Post,
            "labels",
            Vec::new(),
            Some(body),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => return error,
        };
        if let Some(error) = handle_error(status, &body) {
            return error;
        }
        let data = match decode_json(&body) {
            Ok(data) => data,
            Err(error) => return error,
        };
        json!({
            "success": true,
            "id": get_or(&data, "id", json!("")),
            "name": get_or(&data, "name", json!("")),
            "type": get_or(&data, "type", json!("user")),
        })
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
                "gmail_list_messages",
                "List Gmail messages matching a search query.",
                vec![
                    ParamDef::optional("query", "string", json!("is:unread")),
                    ParamDef::optional("max_results", "integer", json!(100)),
                    ParamDef::optional("page_token", "string", Value::Null),
                    account(),
                ],
            ),
            handler_list_messages,
        ),
        RegisteredTool::new(
            definition(
                "gmail_get_message",
                "Get a Gmail message by ID.",
                vec![
                    ParamDef::required("message_id", "string"),
                    ParamDef::optional("format", "string", json!("metadata")),
                    account(),
                ],
            ),
            handler_get_message,
        ),
        RegisteredTool::new(
            definition(
                "gmail_trash_message",
                "Move a Gmail message to trash.",
                vec![ParamDef::required("message_id", "string"), account()],
            ),
            handler_trash_message,
        ),
        RegisteredTool::new(
            definition(
                "gmail_modify_message",
                "Modify labels on a Gmail message.",
                vec![
                    ParamDef::required("message_id", "string"),
                    ParamDef::optional("add_labels", "string", Value::Null),
                    ParamDef::optional("remove_labels", "string", Value::Null),
                    account(),
                ],
            ),
            handler_modify_message,
        ),
        RegisteredTool::new(
            definition(
                "gmail_batch_modify_messages",
                "Modify labels on multiple Gmail messages at once.",
                vec![
                    ParamDef::required("message_ids", "string"),
                    ParamDef::optional("add_labels", "string", Value::Null),
                    ParamDef::optional("remove_labels", "string", Value::Null),
                    account(),
                ],
            ),
            handler_batch_modify_messages,
        ),
        RegisteredTool::new(
            definition(
                "gmail_batch_get_messages",
                "Fetch multiple Gmail messages by ID in a single call.",
                vec![
                    ParamDef::required("message_ids", "array"),
                    ParamDef::optional("format", "string", json!("metadata")),
                    account(),
                ],
            ),
            handler_batch_get_messages,
        ),
        RegisteredTool::new(
            definition(
                "gmail_create_draft",
                "Create a draft email in the user's Gmail Drafts folder.",
                vec![
                    ParamDef::required("html", "string"),
                    ParamDef::optional("to", "string", json!("")),
                    ParamDef::optional("subject", "string", json!("")),
                    account(),
                    ParamDef::optional("reply_to_message_id", "string", json!("")),
                    ParamDef::optional("signature", "string", json!("")),
                ],
            ),
            handler_create_draft,
        ),
        RegisteredTool::new(
            definition(
                "gmail_get_signature",
                "Get the user's Gmail signature from their account settings.",
                vec![
                    ParamDef::optional("send_as_email", "string", json!("")),
                    account(),
                ],
            ),
            handler_get_signature,
        ),
        RegisteredTool::new(
            definition(
                "gmail_list_labels",
                "List all Gmail labels for the user's account.",
                vec![account()],
            ),
            handler_list_labels,
        ),
        RegisteredTool::new(
            definition(
                "gmail_create_label",
                "Create a new Gmail label.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::optional("label_list_visibility", "string", json!("labelShow")),
                    ParamDef::optional("message_list_visibility", "string", json!("show")),
                    account(),
                ],
            ),
            handler_create_label,
        ),
    ]
}
