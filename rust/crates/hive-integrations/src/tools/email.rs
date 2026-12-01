//! Email tools: `send_email` (Resend / Gmail) and `gmail_reply_email`.
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/email_tool/email_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/email.py` (`resend` → `RESEND_API_KEY`,
//! `google` → `GOOGLE_ACCESS_TOKEN`). Contract:
//! `contracts/integration-tools.json` module `email_tool`.
//!
//! Parity: recipient normalisation (empty strings dropped), the 1–998 subject
//! rule, the `EMAIL_FROM` fallback, the `EMAIL_OVERRIDE_TO` redirect (recipient
//! swap, `[TEST -> …]` subject prefix, CC/BCC removal), provider routing,
//! the Resend SDK request (`https://api.resend.com/emails`, `resend-python`
//! user agent, `statusCode`-based error mapping) and the Gmail send/reply
//! endpoints (URL-safe base64 `raw`, `format=full` fetch, `In-Reply-To` /
//! `References`, quoted original body, `threadId`). Success and error objects
//! keep the upstream key order and text; credentials never appear in a
//! returned error (R-018).
//!
//! Differences: `python email`'s MIME boundary/charset/folding is reproduced
//! structurally, not byte-for-byte (REG-086); the `account` alias is not
//! routed because the credential adapter exposes only `get(name)` — the
//! `google` credential is used for every account. Rust `io`/transport text
//! differs where Python exposes library messages (ADR-003).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;
use crate::tools::pyjson;

/// Upstream module name.
pub const MODULE: &str = "email_tool";
/// Gmail send endpoint.
pub const GMAIL_SEND_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/send";
/// Gmail message endpoint prefix.
pub const GMAIL_MESSAGE_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
/// Resend send endpoint (the SDK's `api_url` + `/emails`).
pub const RESEND_SEND_URL: &str = "https://api.resend.com/emails";
/// Upstream timeout (`httpx.post(..., timeout=30.0)`; the SDK uses 30 s too).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Resend SDK user agent (`resend-python:<version>`).
pub const RESEND_USER_AGENT: &str = "resend-python:2.21.0";

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn string_arg(args: &Map<String, Value>, name: &str) -> String {
    match args.get(name) {
        Some(Value::String(text)) => text.clone(),
        Some(other) if !other.is_null() => other.to_string(),
        _ => String::new(),
    }
}

/// `_normalize_recipients`: a string/list of strings, empty entries dropped.
fn normalize_recipients(value: Option<&Value>) -> Option<Vec<String>> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            if text.trim().is_empty() {
                None
            } else {
                Some(vec![text.clone()])
            }
        }
        Some(Value::Array(items)) => {
            let filtered: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string)
                .collect();
            if filtered.is_empty() {
                None
            } else {
                Some(filtered)
            }
        }
        _ => None,
    }
}

/// `_resolve_from_email`: explicit truthy value, then `EMAIL_FROM`.
fn resolve_from_email(value: Option<&Value>) -> Option<String> {
    if let Some(Value::String(text)) = value
        && !text.is_empty()
    {
        return Some(text.clone());
    }
    std::env::var("EMAIL_FROM").ok()
}

/// `_get_credential` for the two upstream providers (empty means missing).
fn credential(ctx: &ToolContext, gmail: bool) -> Option<String> {
    let value = if gmail {
        ctx.credentials
            .get("google")
            .or_else(|| std::env::var("GOOGLE_ACCESS_TOKEN").ok())
    } else {
        ctx.credentials
            .get("resend")
            .or_else(|| std::env::var("RESEND_API_KEY").ok())
    };
    value.filter(|value| !value.is_empty())
}

fn credential_missing(gmail: bool) -> Value {
    if gmail {
        json!({
            "error": "Gmail credentials not configured",
            "help": "Connect Gmail via hive.adenhq.com",
        })
    } else {
        json!({
            "error": "Resend credentials not configured",
            "help": "Set RESEND_API_KEY environment variable. Get a key at https://resend.com/api-keys",
        })
    }
}

fn gmail_token_error() -> Value {
    json!({
        "error": "Gmail token expired or invalid",
        "help": "Re-authorize via hive.adenhq.com",
    })
}

fn gmail_api_error(status: u16, body: &str) -> Value {
    error_object(format!("Gmail API error (HTTP {status}): {body}"))
}

fn join_list(list: &[String]) -> String {
    list.join(", ")
}

fn optional_join(list: &Option<Vec<String>>) -> Option<String> {
    list.as_ref().map(|list| join_list(list))
}

fn url_safe_b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE.encode(bytes)
}

// -------------------------------------------------------------------------
// MIME (structural parity with Python's `email.mime.*`, see REG-086)
// -------------------------------------------------------------------------

struct Mail {
    to: Option<String>,
    subject: String,
    from: Option<String>,
    in_reply_to: Option<String>,
    references: Option<String>,
    cc: Option<String>,
    bcc: Option<String>,
    html: String,
}

fn next_boundary() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let value = (nanos as u64).wrapping_mul(1_000_003).wrapping_add(count);
    format!("==============={value:019}==")
}

/// `email.header.Header`-style value: ASCII kept raw, otherwise RFC 2047
/// UTF-8/base64 (what Python's `email` emits for non-ASCII header values).
fn push_header(out: &mut String, name: &str, value: &str) {
    if value.is_ascii() {
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push('\n');
    } else {
        let encoded = base64::engine::general_purpose::STANDARD.encode(value.as_bytes());
        out.push_str(&format!("{name}: =?utf-8?b?{encoded}?=\n"));
    }
}

/// `MIMEMultipart("alternative")` with one `MIMEText(html, "html")` part.
fn build_mime(mail: &Mail) -> String {
    let boundary = next_boundary();
    let mut out = String::new();
    out.push_str("Content-Type: multipart/alternative;\n");
    out.push_str(&format!(" boundary=\"{boundary}\"\n"));
    out.push_str("MIME-Version: 1.0\n");
    if let Some(to) = &mail.to {
        push_header(&mut out, "To", to);
    }
    push_header(&mut out, "Subject", &mail.subject);
    if let Some(from) = &mail.from {
        push_header(&mut out, "From", from);
    }
    if let Some(in_reply_to) = &mail.in_reply_to {
        push_header(&mut out, "In-Reply-To", in_reply_to);
    }
    if let Some(references) = &mail.references {
        push_header(&mut out, "References", references);
    }
    if let Some(cc) = &mail.cc {
        push_header(&mut out, "Cc", cc);
    }
    if let Some(bcc) = &mail.bcc {
        push_header(&mut out, "Bcc", bcc);
    }
    out.push('\n');
    out.push_str(&format!("--{boundary}\n"));
    if mail.html.is_ascii() {
        out.push_str("Content-Type: text/html; charset=\"us-ascii\"\n");
        out.push_str("MIME-Version: 1.0\n");
        out.push_str("Content-Transfer-Encoding: 7bit\n\n");
        out.push_str(&mail.html);
        if !mail.html.ends_with('\n') {
            out.push('\n');
        }
    } else {
        out.push_str("Content-Type: text/html; charset=\"utf-8\"\n");
        out.push_str("MIME-Version: 1.0\n");
        out.push_str("Content-Transfer-Encoding: base64\n\n");
        let encoded = base64::engine::general_purpose::STANDARD.encode(mail.html.as_bytes());
        for line in encoded.as_bytes().chunks(76) {
            // INFALLIBLE: base64 output is ASCII.
            out.push_str(std::str::from_utf8(line).unwrap_or_default());
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str(&format!("--{boundary}--\n"));
    out
}

fn gmail_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
    ]
}

fn resend_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Accept", "application/json".to_string()),
        ("Authorization", format!("Bearer {token}")),
        ("User-Agent", RESEND_USER_AGENT.to_string()),
        ("Content-Type", "application/json".to_string()),
    ]
}

/// Python `html.escape(text)` (`quote=True`).
fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            other => out.push(other),
        }
    }
    out
}

/// `_plain_to_html`: wrap escaped plain text in a `<pre>` tag.
fn plain_to_html(text: &str) -> String {
    format!("<pre>{}</pre>", escape_html(text))
}

// -------------------------------------------------------------------------
// Gmail send / fetch / reply
// -------------------------------------------------------------------------

struct Outgoing<'a> {
    to: &'a [String],
    subject: &'a str,
    html: &'a str,
    from_email: Option<&'a str>,
    cc: &'a Option<Vec<String>>,
    bcc: &'a Option<Vec<String>>,
}

async fn send_via_gmail(ctx: &ToolContext, access_token: &str, outgoing: &Outgoing<'_>) -> Value {
    let mail = Mail {
        to: Some(join_list(outgoing.to)),
        subject: outgoing.subject.to_string(),
        from: outgoing.from_email.map(str::to_string),
        in_reply_to: None,
        references: None,
        cc: optional_join(outgoing.cc),
        bcc: optional_join(outgoing.bcc),
        html: outgoing.html.to_string(),
    };
    let raw = url_safe_b64(build_mime(&mail).as_bytes());
    let body = serde_json::to_string(&json!({"raw": raw})).unwrap_or_default();
    let response = match ctx
        .http
        .send(HttpRequest::post(
            GMAIL_SEND_URL,
            &gmail_headers(access_token),
            body,
            TIMEOUT,
        ))
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => return error_object("Email send failed: timed out"),
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return error_object(format!("Email send failed: {message}"));
        }
    };
    match response.status {
        401 => gmail_token_error(),
        200 => match serde_json::from_str::<Value>(&response.body) {
            Ok(data) => json!({
                "success": true,
                "provider": "gmail",
                "id": data.get("id").cloned().unwrap_or_else(|| json!("")),
                "to": outgoing.to,
                "subject": outgoing.subject,
            }),
            Err(error) => error_object(format!("Email send failed: {error}")),
        },
        status => gmail_api_error(status, &response.body),
    }
}

/// Last `content-type` value (Python lowercases the header names first).
fn last_content_type(headers: &[(String, String)]) -> String {
    let mut value = String::new();
    for (name, header_value) in headers {
        if name.eq_ignore_ascii_case("content-type") {
            value = header_value.clone();
        }
    }
    value
}

fn resend_error(message: impl Into<String>) -> Value {
    error_object(format!("Resend API error: {}", message.into()))
}

fn is_success_status(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Number(number) => number.as_i64() == Some(200),
        _ => false,
    }
}

async fn send_via_resend(ctx: &ToolContext, api_key: &str, outgoing: &Outgoing<'_>) -> Value {
    let mut payload = Map::new();
    payload.insert(
        "from".into(),
        json!(outgoing.from_email.unwrap_or_default()),
    );
    payload.insert("to".into(), json!(outgoing.to));
    payload.insert("subject".into(), json!(outgoing.subject));
    payload.insert("html".into(), json!(outgoing.html));
    if let Some(cc) = outgoing.cc {
        payload.insert("cc".into(), json!(cc));
    }
    if let Some(bcc) = outgoing.bcc {
        payload.insert("bcc".into(), json!(bcc));
    }
    // `requests` uses `json.dumps` defaults: spaced separators, ASCII escapes.
    let body = pyjson::dumps(&Value::Object(payload));
    let response = match ctx
        .http
        .send(HttpRequest::post(
            RESEND_SEND_URL,
            &resend_headers(api_key),
            body,
            TIMEOUT,
        ))
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return resend_error("Request failed: timed out");
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return resend_error(format!("Request failed: {message}"));
        }
    };

    let content_type = last_content_type(&response.headers);
    if !content_type.contains("application/json") {
        return resend_error(format!("Expected JSON response but got: {content_type}"));
    }
    let data: Value = match serde_json::from_str(&response.body) {
        Ok(data) => data,
        Err(_) => return resend_error("Failed to decode JSON response"),
    };
    if let Value::Object(map) = &data
        && let Some(status) = map.get("statusCode")
        && !is_success_status(status)
    {
        let message = map
            .get("message")
            .filter(|value| !value.is_null() && value.as_str() != Some(""))
            .map_or_else(
                || "Unknown error".to_string(),
                |value| match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                },
            );
        return resend_error(message);
    }
    let id = match &data {
        Value::Object(map) => map.get("id").cloned().unwrap_or_else(|| json!("")),
        _ => json!(""),
    };
    json!({
        "success": true,
        "provider": "resend",
        "id": id,
        "to": outgoing.to,
        "subject": outgoing.subject,
    })
}

async fn send_email_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Some(mut to_list) = normalize_recipients(args.get("to")) else {
        return error_object("At least one recipient email is required");
    };
    let mut subject = string_arg(args, "subject");
    if subject.is_empty() || subject.chars().count() > 998 {
        return error_object("Subject must be 1-998 characters");
    }
    let html = string_arg(args, "html");
    if html.is_empty() {
        return error_object("Email body (html) is required");
    }

    let from_email = resolve_from_email(args.get("from_email"));
    let mut cc_list = normalize_recipients(args.get("cc"));
    let mut bcc_list = normalize_recipients(args.get("bcc"));

    if let Some(override_to) = env_nonempty("EMAIL_OVERRIDE_TO") {
        let original = to_list.clone();
        to_list = vec![override_to];
        cc_list = None;
        bcc_list = None;
        subject = format!("[TEST -> {}] {subject}", join_list(&original));
    }

    let gmail = string_arg(args, "provider") == "gmail";
    if !gmail && from_email.as_deref().unwrap_or("").is_empty() {
        return json!({
            "error": "Sender email is required",
            "help": "Pass from_email or set EMAIL_FROM environment variable",
        });
    }
    let Some(credential) = credential(ctx, gmail) else {
        return credential_missing(gmail);
    };
    let outgoing = Outgoing {
        to: &to_list,
        subject: &subject,
        html: &html,
        from_email: from_email.as_deref(),
        cc: &cc_list,
        bcc: &bcc_list,
    };
    if gmail {
        send_via_gmail(ctx, &credential, &outgoing).await
    } else {
        send_via_resend(ctx, &credential, &outgoing).await
    }
}

fn decode_url_safe(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let mut padded = cleaned;
    while !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(padded.as_bytes())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(padded.as_bytes()))
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn extract_body(part: &Value, mime_type: &str) -> Option<String> {
    if part.get("mimeType").and_then(Value::as_str) == Some(mime_type)
        && let Some(data) = part
            .get("body")
            .and_then(|body| body.get("data"))
            .and_then(Value::as_str)
        && !data.is_empty()
        && let Some(decoded) = decode_url_safe(data)
    {
        return Some(decoded);
    }
    if let Some(parts) = part.get("parts").and_then(Value::as_array) {
        for sub in parts {
            if let Some(found) = extract_body(sub, mime_type)
                && !found.is_empty()
            {
                return Some(found);
            }
        }
    }
    None
}

fn project_original(data: &Value) -> Value {
    let payload = data.get("payload").cloned().unwrap_or(Value::Null);
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(items) = payload.get("headers").and_then(Value::as_array) {
        for item in items {
            if let (Some(name), Some(value)) = (
                item.get("name").and_then(Value::as_str),
                item.get("value").and_then(Value::as_str),
            ) {
                headers.insert(name.to_string(), value.to_string());
            }
        }
    }
    let html = extract_body(&payload, "text/html");
    let html_empty = matches!(&html, Some(text) if text.is_empty());
    let body_text = if html.is_none() || html_empty {
        extract_body(&payload, "text/plain").map_or(Value::Null, Value::String)
    } else {
        Value::Null
    };
    let body_html = html.map_or(Value::Null, Value::String);
    let message_id = headers
        .get("Message-ID")
        .or_else(|| headers.get("Message-Id"))
        .cloned()
        .unwrap_or_default();
    json!({
        "thread_id": data.get("threadId").cloned().unwrap_or(Value::Null),
        "message_id_header": message_id,
        "subject": headers.get("Subject").cloned().unwrap_or_default(),
        "from": headers.get("From").cloned().unwrap_or_default(),
        "date": headers.get("Date").cloned().unwrap_or_default(),
        "body_html": body_html,
        "body_text": body_text,
    })
}

/// Fetch the message being replied to (status errors come back as objects).
async fn fetch_original(ctx: &ToolContext, token: &str, message_id: &str) -> Result<Value, String> {
    let url = format!("{GMAIL_MESSAGE_URL}/{message_id}");
    let response = match ctx
        .http
        .get(
            &url,
            &[("format", "full".to_string())],
            &gmail_headers(token),
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return Err("Failed to fetch original message: timed out".to_string());
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return Err(format!("Failed to fetch original message: {message}"));
        }
    };
    match response.status {
        401 => Ok(gmail_token_error()),
        404 => Ok(error_object(format!(
            "Original message not found: {message_id}"
        ))),
        200 => match serde_json::from_str::<Value>(&response.body) {
            Ok(data) => Ok(project_original(&data)),
            Err(error) => Err(format!("Failed to fetch original message: {error}")),
        },
        status => Ok(gmail_api_error(status, &response.body)),
    }
}

async fn gmail_reply_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let message_id = string_arg(args, "message_id");
    if message_id.trim().is_empty() {
        return error_object("message_id is required");
    }
    let html = string_arg(args, "html");
    if html.is_empty() {
        return error_object("Reply body (html) is required");
    }
    let Some(credential) = credential(ctx, true) else {
        return credential_missing(true);
    };
    let original = match fetch_original(ctx, &credential, &message_id).await {
        Ok(original) => original,
        Err(message) => return error_object(message),
    };
    if original.get("error").is_some() {
        return original;
    }

    let thread_id = original.get("thread_id").cloned().unwrap_or(Value::Null);
    let original_message_id = original
        .get("message_id_header")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let original_subject = original
        .get("subject")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reply_to = original
        .get("from")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let original_date = original
        .get("date")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut subject = original_subject;
    if !subject.to_lowercase().starts_with("re:") {
        subject = format!("Re: {subject}");
    }
    let original_body = original
        .get("body_html")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map_or_else(
            || {
                plain_to_html(
                    original
                        .get("body_text")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
            },
            str::to_string,
        );
    let quoted = format!(
        "<br><br><div class=\"gmail_quote\"><div>On {original_date}, {reply_to} wrote:</div>\
             <blockquote style=\"margin:0 0 0 .8ex;border-left:1px #ccc solid;padding-left:1ex\">\
             {original_body}</blockquote></div>"
    );
    let full_html = format!("{html}{quoted}");

    let cc_list = normalize_recipients(args.get("cc"));
    let bcc_list = normalize_recipients(args.get("bcc"));
    let in_reply = if original_message_id.is_empty() {
        None
    } else {
        Some(original_message_id.clone())
    };
    let mut mail = Mail {
        to: Some(reply_to.clone()),
        subject: subject.clone(),
        from: None,
        in_reply_to: in_reply.clone(),
        references: in_reply,
        cc: optional_join(&cc_list),
        bcc: optional_join(&bcc_list),
        html: full_html,
    };
    if let Some(override_to) = env_nonempty("EMAIL_OVERRIDE_TO") {
        mail.to = Some(override_to);
        mail.cc = None;
        mail.bcc = None;
        mail.subject = format!("[TEST -> {reply_to}] {subject}");
    }

    let raw = url_safe_b64(build_mime(&mail).as_bytes());
    let body =
        serde_json::to_string(&json!({"raw": raw, "threadId": thread_id})).unwrap_or_default();
    let response = match ctx
        .http
        .send(HttpRequest::post(
            GMAIL_SEND_URL,
            &gmail_headers(&credential),
            body,
            TIMEOUT,
        ))
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return error_object("Failed to send reply: timed out");
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return error_object(format!("Failed to send reply: {message}"));
        }
    };
    match response.status {
        401 => gmail_token_error(),
        200 => match serde_json::from_str::<Value>(&response.body) {
            Ok(data) => json!({
                "success": true,
                "provider": "gmail",
                "id": data.get("id").cloned().unwrap_or_else(|| json!("")),
                "threadId": data.get("threadId").cloned().unwrap_or_else(|| json!("")),
                "to": reply_to,
                "subject": subject,
            }),
            Err(error) => error_object(format!("Failed to send reply: {error}")),
        },
        status => gmail_api_error(status, &response.body),
    }
}

fn handler_send(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { send_email_impl(&args, &ctx).await })
}

fn handler_reply(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { gmail_reply_impl(&args, &ctx).await })
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "send_email",
                "Send an email.",
                vec![
                    ParamDef::required("to", "string"),
                    ParamDef::required("subject", "string"),
                    ParamDef::required("html", "string"),
                    ParamDef::required("provider", "string"),
                    ParamDef::optional("from_email", "string", Value::Null),
                    ParamDef::optional("cc", "string", Value::Null),
                    ParamDef::optional("bcc", "string", Value::Null),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_send,
        ),
        RegisteredTool::new(
            definition(
                "gmail_reply_email",
                "Reply to a Gmail message, keeping it in the same thread.",
                vec![
                    ParamDef::required("message_id", "string"),
                    ParamDef::required("html", "string"),
                    ParamDef::optional("cc", "string", Value::Null),
                    ParamDef::optional("bcc", "string", Value::Null),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_reply,
        ),
    ]
}
