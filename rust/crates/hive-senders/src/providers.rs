//! Per-provider single-email send.
//!
//! Trace: TOOL-07 (GAP-05). Upstream:
//! `tools/src/aden_tools/senders/providers.py`. Reference:
//! `go_hive/go-hive/internal/senders/provider.go` (adapter seam only; the
//! Python functions are the semantic source).
//!
//! Every provider function returns the upstream normalized dictionary:
//! `{"success": True, "provider": ..., "id": ...}` or `{"error": ...}`.
//! Transport failures are mapped by [`send_one`] onto `Request timed out` /
//! `Network error: {e}`; JSON decoding failures propagate as
//! [`SendError::Json`], mirroring Python's uncaught `ValueError`.
//!
//! Provider asymmetry (surfaced, not hidden):
//! - google/mailjet/sendgrid/smtp take raw subject + HTML plus an optional
//!   plain-text alternative;
//! - hubspot sends a pre-built marketing email keyed by `emailId`;
//!   subject/HTML are ignored and `hubspot_email_id` is required.
//!
//! Upstream `smtplib` has no Rust equivalent in the workspace dependency set,
//! so [`SmtpTransport`] is the delivery seam. The message is fully built here
//! (RFC 5322 headers, threading, plain-before-HTML ordering) and a production
//! caller supplies the protocol implementation.

use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value};
use thiserror::Error;

use crate::pyjson;
use crate::registry::{SenderConfig, SenderRegistry};

/// httpx request timeout (`_TIMEOUT = 30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Gmail send endpoint.
pub const GMAIL_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/send";
/// SendGrid v3 mail-send endpoint.
pub const SENDGRID_URL: &str = "https://api.sendgrid.com/v3/mail/send";
/// Mailjet v3.1 send endpoint.
pub const MAILJET_URL: &str = "https://api.mailjet.com/v3.1/send";
/// HubSpot marketing single-send endpoint.
pub const HUBSPOT_URL: &str = "https://api.hubapi.com/marketing/v3/email/single-send";
/// Plain-text fallback used by the SMTP provider when the caller supplies no
/// `text` (`msg.set_content(text or "...")`).
pub const SMTP_TEXT_FALLBACK: &str = "This message requires an HTML-capable email client.";

/// One HTTP request built by a provider function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// Absolute URL.
    pub url: String,
    /// Headers in call order.
    pub headers: Vec<(String, String)>,
    /// Optional HTTP Basic credentials (Mailjet).
    pub basic_auth: Option<(String, String)>,
    /// JSON request body.
    pub body: String,
    /// Per-request timeout.
    pub timeout: Duration,
}

/// One HTTP response (status, headers, UTF-8 body).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers in wire order.
    pub headers: Vec<(String, String)>,
    /// Response body.
    pub body: String,
}

impl HttpResponse {
    /// Case-insensitive header lookup (`httpx.Headers.get`).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Transport-level failure.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum HttpError {
    /// Request exceeded its timeout (`httpx.TimeoutException`).
    #[error("timeout")]
    Timeout,
    /// Connection/read error (`httpx.RequestError`).
    #[error("network error: {0}")]
    Network(String),
    /// Any other request failure.
    #[error("request error: {0}")]
    Other(String),
}

/// Synchronous HTTP seam (the Rust counterpart of `httpx.post(..., json=...)`).
pub trait HttpTransport: Send + Sync {
    /// POST one JSON request and return the response.
    fn post_json(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError>;
}

/// Production transport backed by `reqwest` (rustls, blocking API).
pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTransport {
    /// Build the production client.
    pub fn new() -> Result<Self, HttpError> {
        reqwest::blocking::Client::builder()
            .build()
            .map(|client| Self { client })
            .map_err(|error| HttpError::Other(error.to_string()))
    }
}

impl HttpTransport for ReqwestTransport {
    fn post_json(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut builder = self.client.post(&request.url).timeout(request.timeout);
        // Provider builders always carry `Content-Type: application/json`;
        // adding it here too would send a duplicate header.
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        if let Some((username, password)) = &request.basic_auth {
            builder = builder.basic_auth(username, Some(password));
        }
        let response = builder
            .body(request.body.clone())
            .send()
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        let body = response
            .text()
            .map_err(|error| HttpError::Network(error.to_string()))?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn map_reqwest_error(error: reqwest::Error) -> HttpError {
    if error.is_timeout() {
        HttpError::Timeout
    } else if error.is_connect() {
        HttpError::Network(error.to_string())
    } else {
        HttpError::Other(error.to_string())
    }
}

/// One SMTP message, fully built (headers, alternatives, threading).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmtpMessage {
    /// Mail host.
    pub host: String,
    /// Mail port (default 587).
    pub port: u16,
    /// `starttls` (default), `tls` (implicit TLS) or `none`.
    pub security: String,
    /// SMTP username.
    pub username: String,
    /// SMTP password.
    pub password: String,
    /// Envelope recipient.
    pub to: String,
    /// Subject header.
    pub subject: String,
    /// From header, already formatted with the optional display name.
    pub from: String,
    /// RFC 5322 Message-ID minted by the caller.
    pub message_id: Option<String>,
    /// Reply threading header.
    pub in_reply_to: Option<String>,
    /// Reply threading chain.
    pub references: Option<String>,
    /// text/plain alternative (the fallback is already applied).
    pub text: String,
    /// text/html alternative.
    pub html: String,
}

impl SmtpMessage {
    /// `security == "tls" or port == 465`.
    pub fn uses_implicit_tls(&self) -> bool {
        self.security == "tls" || self.port == 465
    }

    /// Whether STARTTLS should be issued on a plain connection.
    pub fn uses_starttls(&self) -> bool {
        !self.uses_implicit_tls() && self.security != "none"
    }
}

/// SMTP failure categories matching the `smtplib` exceptions upstream maps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmtpFailure {
    /// `SMTPAuthenticationError`.
    Authentication {
        /// `e.smtp_code`.
        smtp_code: String,
        /// `repr(e.smtp_error)` (Python bytes repr).
        error_repr: String,
    },
    /// `SMTPRecipientsRefused`.
    RecipientsRefused,
    /// `SMTPException`.
    Exception(String),
    /// `OSError`.
    Io(String),
}

/// SMTP delivery seam (`smtplib.SMTP` / `SMTP_SSL`).
pub trait SmtpTransport: Send + Sync {
    /// Deliver one fully built message.
    fn send(&self, message: &SmtpMessage) -> Result<(), SmtpFailure>;
}

/// The two transports [`send_one`] needs.
#[derive(Clone, Copy)]
pub struct Transports<'a> {
    /// ESP/OAuth HTTP transport.
    pub http: &'a dyn HttpTransport,
    /// Mailbox transport.
    pub smtp: &'a dyn SmtpTransport,
}

/// Errors that are not converted into an `{"error": ...}` dictionary.
#[derive(Debug, Error)]
pub enum SendError {
    /// Timeout (`send_one` converts this to `Request timed out`).
    #[error("timeout")]
    Timeout,
    /// Network failure (`send_one` converts this to `Network error: ...`).
    #[error("network error: {0}")]
    Network(String),
    /// Other request failure (`send_one` converts this to `Network error: ...`).
    #[error("request error: {0}")]
    Other(String),
    /// JSON response decoding failure (upstream raises).
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A successful status with a non-object JSON body (upstream
    /// `AttributeError`).
    #[error("response is not a JSON object")]
    JsonShape,
    /// Python `ValueError`/`TypeError` while coercing provider fields.
    #[error("{0}")]
    ValueError(String),
    /// A sender-store error surfaced during dispatch.
    #[error(transparent)]
    Sender(#[from] crate::SenderError),
}

fn error_dict(message: impl Into<String>) -> Value {
    let mut map = Map::new();
    map.insert("error".into(), Value::String(message.into()));
    Value::Object(map)
}

fn success_dict(provider: &str, id: Value) -> Value {
    let mut map = Map::new();
    map.insert("success".into(), Value::Bool(true));
    map.insert("provider".into(), Value::String(provider.to_string()));
    map.insert("id".into(), id);
    Value::Object(map)
}

fn secret_text(secret: &Map<String, Value>, key: &str) -> Option<String> {
    secret
        .get(key)
        .filter(|value| pyjson::truthy(value))
        .map(pyjson::py_str)
}

fn post_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".into(), format!("Bearer {token}")),
        ("Content-Type".into(), "application/json".into()),
    ]
}

/// `_mime_raw`: a `multipart/alternative` message, plain text before HTML, then
/// URL-safe base64 (Gmail's `raw` field).
pub fn mime_raw(to: &str, subject: &str, html: &str, from_header: &str, text: &str) -> String {
    let boundary = format!("==============={}== ", random_hex(12));
    let boundary = boundary.trim_end().to_string();
    let mut message = String::new();
    message.push_str(&format!("To: {to}\n"));
    message.push_str(&format!("Subject: {subject}\n"));
    message.push_str(&format!("From: {from_header}\n"));
    message.push_str("MIME-Version: 1.0\n");
    message.push_str(&format!(
        "Content-Type: multipart/alternative; boundary=\"{boundary}\"\n\n"
    ));
    // Worst-to-best ordering: a client that understands both shows the HTML.
    if !text.is_empty() {
        push_mime_part(&mut message, &boundary, "plain", text);
    }
    push_mime_part(&mut message, &boundary, "html", html);
    message.push_str(&format!("--{boundary}--\n"));
    base64::engine::general_purpose::URL_SAFE.encode(message.as_bytes())
}

fn push_mime_part(message: &mut String, boundary: &str, subtype: &str, body: &str) {
    message.push_str(&format!("--{boundary}\n"));
    message.push_str(&format!(
        "Content-Type: text/{subtype}; charset=\"utf-8\"\n"
    ));
    message.push_str("Content-Transfer-Encoding: base64\n\n");
    let encoded = base64::engine::general_purpose::STANDARD.encode(body.as_bytes());
    for chunk in encoded.as_bytes().chunks(76) {
        // INFALLIBLE: base64 output is ASCII.
        message.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        message.push('\n');
    }
}

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    if getrandom::getrandom(&mut buffer).is_err() {
        // INFALLIBLE: a failed OS RNG must not panic on the send path; the
        // boundary only needs to be unlikely, not secret.
        return "000000000000000000000000".to_string();
    }
    let mut out = String::with_capacity(bytes * 2);
    for byte in buffer {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// `_from_header`.
pub fn from_header(from_email: &str, from_name: Option<&str>) -> String {
    match from_name {
        Some(name) if !name.is_empty() => format!("{name} <{from_email}>"),
        _ => from_email.to_string(),
    }
}

fn request(url: &str, headers: Vec<(String, String)>, body: &Value) -> HttpRequest {
    HttpRequest {
        url: url.to_string(),
        headers,
        basic_auth: None,
        body: body.to_string(),
        timeout: TIMEOUT,
    }
}

fn transport_error(error: HttpError) -> SendError {
    match error {
        HttpError::Timeout => SendError::Timeout,
        HttpError::Network(message) => SendError::Network(message),
        HttpError::Other(message) => SendError::Other(message),
    }
}

fn json_object(body: &str) -> Result<Map<String, Value>, SendError> {
    let value: Value = serde_json::from_str(body)?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(SendError::JsonShape),
    }
}

/// `send_via_gmail`.
#[allow(clippy::too_many_arguments)]
pub fn send_via_gmail(
    http: &dyn HttpTransport,
    access_token: &str,
    from_email: &str,
    from_name: Option<&str>,
    to_email: &str,
    subject: &str,
    html: &str,
    text: &str,
) -> Result<Value, SendError> {
    let raw = mime_raw(
        to_email,
        subject,
        html,
        &from_header(from_email, from_name),
        text,
    );
    let body = Value::Object(Map::from_iter([("raw".to_string(), Value::String(raw))]));
    let response = http
        .post_json(&request(GMAIL_URL, post_headers(access_token), &body))
        .map_err(transport_error)?;
    if response.status == 401 {
        return Ok(error_dict(
            "Gmail token expired or invalid; reconnect the Google sender",
        ));
    }
    if response.status != 200 {
        return Ok(error_dict(format!(
            "Gmail API error (HTTP {}): {}",
            response.status, response.body
        )));
    }
    let data = json_object(&response.body)?;
    Ok(success_dict(
        "google",
        data.get("id")
            .cloned()
            .unwrap_or(Value::String(String::new())),
    ))
}

/// `send_via_sendgrid`.
#[allow(clippy::too_many_arguments)]
pub fn send_via_sendgrid(
    http: &dyn HttpTransport,
    api_key: &str,
    from_email: &str,
    from_name: Option<&str>,
    to_email: &str,
    subject: &str,
    html: &str,
    text: &str,
) -> Result<Value, SendError> {
    // SendGrid requires content[] ordered by increasing preference.
    let mut content: Vec<Value> = Vec::new();
    if !text.is_empty() {
        content.push(serde_json::json!({"type": "text/plain", "value": text}));
    }
    content.push(serde_json::json!({"type": "text/html", "value": html}));

    let mut from = Map::new();
    from.insert("email".into(), Value::String(from_email.to_string()));
    if let Some(name) = from_name.filter(|name| !name.is_empty()) {
        from.insert("name".into(), Value::String(name.to_string()));
    }
    let body = serde_json::json!({
        "personalizations": [{"to": [{"email": to_email}]}],
        "from": Value::Object(from),
        "subject": subject,
        "content": content,
    });
    let response = http
        .post_json(&request(SENDGRID_URL, post_headers(api_key), &body))
        .map_err(transport_error)?;
    if response.status == 200 || response.status == 202 {
        let id = response
            .header("X-Message-Id")
            .map(|value| Value::String(value.to_string()))
            .unwrap_or(Value::String(String::new()));
        return Ok(success_dict("sendgrid", id));
    }
    if response.status == 401 {
        return Ok(error_dict("SendGrid rejected the API key"));
    }
    Ok(error_dict(format!(
        "SendGrid API error (HTTP {}): {}",
        response.status, response.body
    )))
}

/// `send_via_mailjet`.
#[allow(clippy::too_many_arguments)]
pub fn send_via_mailjet(
    http: &dyn HttpTransport,
    api_key: &str,
    secret_key: &str,
    from_email: &str,
    from_name: Option<&str>,
    to_email: &str,
    subject: &str,
    html: &str,
    text: &str,
) -> Result<Value, SendError> {
    let mut from = Map::new();
    from.insert("Email".into(), Value::String(from_email.to_string()));
    if let Some(name) = from_name.filter(|name| !name.is_empty()) {
        from.insert("Name".into(), Value::String(name.to_string()));
    }
    let mut message = Map::new();
    message.insert("From".into(), Value::Object(from));
    message.insert("To".into(), serde_json::json!([{"Email": to_email}]));
    message.insert("Subject".into(), Value::String(subject.to_string()));
    message.insert("HTMLPart".into(), Value::String(html.to_string()));
    if !text.is_empty() {
        message.insert("TextPart".into(), Value::String(text.to_string()));
    }
    let body = serde_json::json!({"Messages": [Value::Object(message)]});
    // Mailjet authenticates with HTTP Basic, not a Bearer header; `httpx` still
    // adds `Content-Type: application/json` because the body is passed as JSON.
    let mut http_request = request(
        MAILJET_URL,
        vec![("Content-Type".into(), "application/json".into())],
        &body,
    );
    http_request.basic_auth = Some((api_key.to_string(), secret_key.to_string()));
    let response = http.post_json(&http_request).map_err(transport_error)?;

    if response.status == 200 || response.status == 201 {
        let data: Value = serde_json::from_str(&response.body)?;
        let object = data.as_object().ok_or(SendError::JsonShape)?;
        let empty: Vec<Value> = Vec::new();
        let messages = object
            .get("Messages")
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let mut message_id = Value::String(String::new());
        let mut status: Option<&Value> = None;
        if let Some(first) = messages.first() {
            let first = first.as_object().ok_or(SendError::JsonShape)?;
            if first.get("To").is_some_and(pyjson::truthy) {
                let to = first
                    .get("To")
                    .and_then(Value::as_array)
                    .ok_or(SendError::JsonShape)?;
                if let Some(recipient) = to.first() {
                    let recipient = recipient.as_object().ok_or(SendError::JsonShape)?;
                    message_id = recipient
                        .get("MessageID")
                        .map(pyjson::py_string_value)
                        .unwrap_or_else(|| Value::String(String::new()));
                }
            }
            status = first.get("Status");
        }
        if let Some(status) = status.filter(|status| pyjson::truthy(status))
            && pyjson::py_str(status) != "success"
        {
            return Ok(error_dict(format!(
                "Mailjet did not accept the message: {}",
                pyjson::repr(&data)
            )));
        }
        return Ok(success_dict("mailjet", message_id));
    }
    if response.status == 401 {
        return Ok(error_dict("Mailjet rejected the API key/secret"));
    }
    Ok(error_dict(format!(
        "Mailjet API error (HTTP {}): {}",
        response.status, response.body
    )))
}

/// `send_via_hubspot_marketing`.
pub fn send_via_hubspot_marketing(
    http: &dyn HttpTransport,
    access_token: &str,
    email_id: i64,
    to_email: &str,
    custom_properties: Option<&Map<String, Value>>,
    contact_properties: Option<&Map<String, Value>>,
) -> Result<Value, SendError> {
    let mut body = Map::new();
    body.insert("emailId".into(), Value::from(email_id));
    body.insert("message".into(), serde_json::json!({"to": to_email}));
    if let Some(properties) = contact_properties {
        body.insert(
            "contactProperties".into(),
            Value::Object(properties.clone()),
        );
    }
    if let Some(properties) = custom_properties {
        body.insert("customProperties".into(), Value::Object(properties.clone()));
    }
    let body = Value::Object(body);
    let response = http
        .post_json(&request(HUBSPOT_URL, post_headers(access_token), &body))
        .map_err(transport_error)?;
    if response.status == 200 || response.status == 201 {
        let data = json_object(&response.body)?;
        let id = data
            .get("requestedAt")
            .map(pyjson::py_string_value)
            .unwrap_or_else(|| Value::String(String::new()));
        return Ok(success_dict("hubspot", id));
    }
    if response.status == 401 {
        return Ok(error_dict(
            "HubSpot token expired or invalid; reconnect the HubSpot sender",
        ));
    }
    if response.status == 403 {
        return Ok(error_dict(
            "HubSpot rejected the request (missing marketing single-send scope?)",
        ));
    }
    Ok(error_dict(format!(
        "HubSpot API error (HTTP {}): {}",
        response.status, response.body
    )))
}

/// `send_via_smtp`: build the message and hand it to the mailbox transport.
#[allow(clippy::too_many_arguments)]
pub fn send_via_smtp(
    smtp: &dyn SmtpTransport,
    secret: &Map<String, Value>,
    from_email: &str,
    from_name: Option<&str>,
    to_email: &str,
    subject: &str,
    html: &str,
    text: &str,
    message_id: Option<&str>,
    in_reply_to: Option<&str>,
    references: Option<&str>,
) -> Result<Value, SendError> {
    let host = secret_text(secret, "host").unwrap_or_default();
    let username = secret_text(secret, "username").unwrap_or_default();
    let password = secret_text(secret, "password").unwrap_or_default();
    if host.is_empty() || username.is_empty() || password.is_empty() {
        return Ok(error_dict("SMTP sender is missing host/username/password"));
    }
    let port = match secret.get("port") {
        Some(value) if pyjson::truthy(value) => {
            let integer = pyjson::int_of(value).ok_or_else(|| {
                SendError::ValueError(format!(
                    "invalid literal for int() with base 10: {}",
                    pyjson::repr(value)
                ))
            })?;
            u16::try_from(integer)
                .map_err(|_| SendError::ValueError(format!("port out of range: {integer}")))?
        }
        _ => 587,
    };
    let security = secret
        .get("security")
        .filter(|value| pyjson::truthy(value))
        .map(pyjson::py_str)
        .unwrap_or_else(|| "starttls".to_string())
        .to_lowercase();

    let message = SmtpMessage {
        host: host.clone(),
        port,
        security,
        username: username.clone(),
        password,
        to: to_email.to_string(),
        subject: subject.to_string(),
        from: from_header(from_email, from_name),
        message_id: message_id
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        in_reply_to: in_reply_to
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        references: references
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        text: if text.is_empty() {
            SMTP_TEXT_FALLBACK.to_string()
        } else {
            text.to_string()
        },
        html: html.to_string(),
    };
    match smtp.send(&message) {
        Ok(()) => Ok(success_dict(
            "smtp",
            Value::String(message_id.unwrap_or("").to_string()),
        )),
        Err(SmtpFailure::Authentication {
            smtp_code,
            error_repr,
        }) => Ok(error_dict(format!(
            "{host} rejected the login for {username} ({smtp_code}). {error_repr}"
        ))),
        Err(SmtpFailure::RecipientsRefused) => Ok(error_dict(format!(
            "{host} refused the recipient {to_email}"
        ))),
        Err(SmtpFailure::Exception(message)) => {
            Ok(error_dict(format!("SMTP error from {host}: {message}")))
        }
        Err(SmtpFailure::Io(message)) => Ok(error_dict(format!(
            "Could not reach {host}:{port} — {message}"
        ))),
    }
}

/// One dispatch request (`send_one` arguments).
#[derive(Clone, Copy, Debug)]
pub struct SendRequest<'a> {
    /// Recipient.
    pub to_email: &'a str,
    /// Subject.
    pub subject: &'a str,
    /// HTML alternative.
    pub html: &'a str,
    /// Plain-text alternative.
    pub text: &'a str,
    /// HubSpot marketing email id (required for `hubspot`).
    pub hubspot_email_id: Option<i64>,
    /// HubSpot custom properties.
    pub custom_properties: Option<&'a Map<String, Value>>,
    /// RFC 5322 Message-ID for SMTP.
    pub message_id: Option<&'a str>,
    /// Reply threading header for SMTP.
    pub in_reply_to: Option<&'a str>,
    /// Reply threading chain for SMTP.
    pub references: Option<&'a str>,
}

impl<'a> SendRequest<'a> {
    /// A non-threaded message with no HubSpot-specific fields.
    pub fn new(to_email: &'a str, subject: &'a str, html: &'a str, text: &'a str) -> Self {
        Self {
            to_email,
            subject,
            html,
            text,
            hubspot_email_id: None,
            custom_properties: None,
            message_id: None,
            in_reply_to: None,
            references: None,
        }
    }
}

fn normalize_transport(result: Result<Value, SendError>) -> Result<Value, SendError> {
    match result {
        Err(SendError::Timeout) => Ok(error_dict("Request timed out")),
        Err(SendError::Network(message)) | Err(SendError::Other(message)) => {
            Ok(error_dict(format!("Network error: {message}")))
        }
        other => other,
    }
}

/// Dispatch one send to the sender's provider.
pub fn send_one(
    registry: &SenderRegistry,
    transports: Transports<'_>,
    sender: &SenderConfig,
    request: &SendRequest<'_>,
) -> Result<Value, SendError> {
    match sender.provider.as_str() {
        "smtp" => {
            let empty = Map::new();
            let secret = sender.secret.as_ref().unwrap_or(&empty);
            send_via_smtp(
                transports.smtp,
                secret,
                &sender.from_email,
                sender.from_name.as_deref(),
                request.to_email,
                request.subject,
                request.html,
                request.text,
                request.message_id,
                request.in_reply_to,
                request.references,
            )
        }
        "google" => {
            let Some(token) = registry.resolve_oauth_token(sender) else {
                return Ok(error_dict(format!(
                    "Could not resolve Google token for sender '{}'",
                    sender.name
                )));
            };
            normalize_transport(send_via_gmail(
                transports.http,
                &token,
                &sender.from_email,
                sender.from_name.as_deref(),
                request.to_email,
                request.subject,
                request.html,
                request.text,
            ))
        }
        "sendgrid" => {
            let empty = Map::new();
            let secret = sender.secret.as_ref().unwrap_or(&empty);
            let Some(api_key) = secret_text(secret, "api_key") else {
                return Ok(error_dict(format!(
                    "SendGrid sender '{}' has no api_key",
                    sender.name
                )));
            };
            normalize_transport(send_via_sendgrid(
                transports.http,
                &api_key,
                &sender.from_email,
                sender.from_name.as_deref(),
                request.to_email,
                request.subject,
                request.html,
                request.text,
            ))
        }
        "mailjet" => {
            let empty = Map::new();
            let secret = sender.secret.as_ref().unwrap_or(&empty);
            let (Some(api_key), Some(secret_key)) = (
                secret_text(secret, "api_key"),
                secret_text(secret, "secret_key"),
            ) else {
                return Ok(error_dict(format!(
                    "Mailjet sender '{}' is missing api_key/secret_key",
                    sender.name
                )));
            };
            normalize_transport(send_via_mailjet(
                transports.http,
                &api_key,
                &secret_key,
                &sender.from_email,
                sender.from_name.as_deref(),
                request.to_email,
                request.subject,
                request.html,
                request.text,
            ))
        }
        "hubspot" => {
            let Some(email_id) = request.hubspot_email_id else {
                return Ok(error_dict(format!(
                    "HubSpot sender '{}' needs hubspot_email_id (the id of a marketing email built in HubSpot); subject/html are ignored.",
                    sender.name
                )));
            };
            let Some(token) = registry.resolve_oauth_token(sender) else {
                return Ok(error_dict(format!(
                    "Could not resolve HubSpot token for sender '{}'",
                    sender.name
                )));
            };
            normalize_transport(send_via_hubspot_marketing(
                transports.http,
                &token,
                email_id,
                request.to_email,
                request.custom_properties,
                None,
            ))
        }
        other => Ok(error_dict(format!("Unsupported sender provider: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        HttpError, SendRequest, Transports, from_header, mime_raw, send_one, send_via_gmail,
        send_via_hubspot_marketing, send_via_mailjet, send_via_sendgrid, send_via_smtp,
    };
    use crate::test_support::{FakeHttp, FakeSmtp};
    use crate::{
        CloudCredential, SenderConfig, SenderRegistry, SmtpFailure, test_support::FakeCloud,
    };

    fn secret(value: Value) -> serde_json::Map<String, Value> {
        value.as_object().expect("object").clone()
    }

    fn sender(provider: &str, secret_value: Value) -> SenderConfig {
        SenderConfig {
            id: "s1".into(),
            name: "Sender One".into(),
            provider: provider.into(),
            auth_type: if provider == "google" || provider == "hubspot" {
                "oauth".into()
            } else {
                "api_key".into()
            },
            from_email: "from@example.com".into(),
            from_name: Some("From Name".into()),
            integration_id: Some("int-1".into()),
            secret: Some(secret(secret_value)),
            weight: 1,
            daily_limit: None,
            enabled: true,
            tags: Vec::new(),
            can_receive: false,
        }
    }

    fn error_text(value: &Value) -> &str {
        value
            .get("error")
            .and_then(Value::as_str)
            .expect("error key")
    }

    #[test]
    fn mime_raw_orders_plain_before_html_and_wraps_headers() {
        use base64::Engine as _;
        let encoded = mime_raw("to@example.com", "Hi", "<b>Hi</b>", "A <a@x.com>", "plain");
        let raw = String::from_utf8(
            base64::engine::general_purpose::URL_SAFE
                .decode(encoded)
                .expect("base64"),
        )
        .expect("utf8");
        assert!(raw.starts_with("To: to@example.com\nSubject: Hi\nFrom: A <a@x.com>\n"));
        assert!(raw.contains("Content-Type: multipart/alternative; boundary="));
        let plain_at = raw.find("Content-Type: text/plain").expect("plain part");
        let html_at = raw.find("Content-Type: text/html").expect("html part");
        assert!(plain_at < html_at, "plain text must precede HTML");
        assert_eq!(from_header("a@x.com", None), "a@x.com");
        assert_eq!(from_header("a@x.com", Some("")), "a@x.com");
    }

    #[test]
    fn gmail_maps_status_and_reads_id() {
        let http = FakeHttp::default().with_response(200, r#"{"id":"m1"}"#);
        let result = send_via_gmail(
            &http,
            "tok",
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "<b>Hi</b>",
            "",
        )
        .expect("send");
        assert_eq!(
            result,
            json!({"success": true, "provider": "google", "id": "m1"})
        );
        let request = &http.requests()[0];
        assert_eq!(request.url, super::GMAIL_URL);
        assert_eq!(request.timeout, super::TIMEOUT);
        assert!(request.body.contains("\"raw\""));

        let unauthorized = FakeHttp::default().with_response(401, "nope");
        let result = send_via_gmail(
            &unauthorized,
            "tok",
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "x",
            "",
        )
        .expect("send");
        assert_eq!(
            error_text(&result),
            "Gmail token expired or invalid; reconnect the Google sender"
        );

        let malformed = FakeHttp::default().with_response(200, "not-json");
        assert!(matches!(
            send_via_gmail(&malformed, "tok", "a@x.com", None, "b@x.com", "Hi", "x", ""),
            Err(super::SendError::Json(_))
        ));
    }

    #[test]
    fn sendgrid_orders_content_and_reads_message_header() {
        let http = FakeHttp::default().with_response_headers(
            202,
            vec![("X-Message-Id".into(), "sg-1".into())],
            "",
        );
        let result = send_via_sendgrid(
            &http,
            "key",
            "a@x.com",
            Some("A"),
            "b@x.com",
            "Hi",
            "<b>x</b>",
            "plain",
        )
        .expect("send");
        assert_eq!(
            result,
            json!({"success": true, "provider": "sendgrid", "id": "sg-1"})
        );
        let body: Value = serde_json::from_str(&http.requests()[0].body).expect("json");
        assert_eq!(body["content"][0]["type"], json!("text/plain"));
        assert_eq!(body["content"][1]["type"], json!("text/html"));
        assert_eq!(body["from"]["name"], json!("A"));

        let unauthorized = FakeHttp::default().with_response(401, "");
        let result = send_via_sendgrid(
            &unauthorized,
            "key",
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "x",
            "",
        )
        .expect("send");
        assert_eq!(error_text(&result), "SendGrid rejected the API key");
    }

    #[test]
    fn mailjet_handles_success_rejection_and_basic_auth() {
        let http = FakeHttp::default().with_response(
            200,
            r#"{"Messages":[{"Status":"success","To":[{"MessageID":42}]}]}"#,
        );
        let result = send_via_mailjet(
            &http, "k", "s", "a@x.com", None, "b@x.com", "Hi", "x", "plain",
        )
        .expect("send");
        assert_eq!(
            result,
            json!({"success": true, "provider": "mailjet", "id": "42"})
        );
        assert_eq!(
            http.requests()[0].basic_auth,
            Some(("k".to_string(), "s".to_string()))
        );

        let rejected = FakeHttp::default().with_response(
            200,
            r#"{"Messages":[{"Status":"error","To":[{"MessageID":1}]}]}"#,
        );
        let result = send_via_mailjet(
            &rejected, "k", "s", "a@x.com", None, "b@x.com", "Hi", "x", "",
        )
        .expect("send");
        assert_eq!(
            error_text(&result),
            "Mailjet did not accept the message: {'Messages': [{'Status': 'error', 'To': [{'MessageID': 1}]}]}"
        );

        let unauthorized = FakeHttp::default().with_response(401, "");
        let result = send_via_mailjet(
            &unauthorized,
            "k",
            "s",
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "x",
            "",
        )
        .expect("send");
        assert_eq!(error_text(&result), "Mailjet rejected the API key/secret");
    }

    #[test]
    fn hubspot_body_and_status_mapping() {
        let http =
            FakeHttp::default().with_response(201, r#"{"requestedAt":"2026-11-30T00:00:00Z"}"#);
        let mut custom = serde_json::Map::new();
        custom.insert("a".into(), json!(1));
        let result = send_via_hubspot_marketing(&http, "tok", 99, "b@x.com", Some(&custom), None)
            .expect("send");
        assert_eq!(
            result,
            json!({"success": true, "provider": "hubspot", "id": "2026-11-30T00:00:00Z"})
        );
        let body: Value = serde_json::from_str(&http.requests()[0].body).expect("json");
        assert_eq!(body["emailId"], json!(99));
        assert_eq!(body["message"]["to"], json!("b@x.com"));
        assert_eq!(body["customProperties"]["a"], json!(1));
        assert!(body.get("contactProperties").is_none());

        let forbidden = FakeHttp::default().with_response(403, "");
        let result =
            send_via_hubspot_marketing(&forbidden, "tok", 1, "b@x.com", None, None).expect("send");
        assert_eq!(
            error_text(&result),
            "HubSpot rejected the request (missing marketing single-send scope?)"
        );
    }

    #[test]
    fn smtp_maps_missing_secret_and_transport_failures() {
        let smtp = FakeSmtp::default();
        let result = send_via_smtp(
            &smtp,
            &serde_json::Map::new(),
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "<b>x</b>",
            "",
            Some("<id@x>"),
            None,
            None,
        )
        .expect("send");
        assert_eq!(
            error_text(&result),
            "SMTP sender is missing host/username/password"
        );

        let secret = secret(json!({
            "host": "smtp.example.com",
            "port": 465,
            "username": "u",
            "password": "p",
        }));
        let result = send_via_smtp(
            &smtp,
            &secret,
            "a@x.com",
            Some("A"),
            "b@x.com",
            "Hi",
            "<b>x</b>",
            "",
            Some("<id@x>"),
            None,
            None,
        )
        .expect("send");
        assert_eq!(
            result,
            json!({"success": true, "provider": "smtp", "id": "<id@x>"})
        );
        let message = &smtp.messages()[0];
        assert!(message.uses_implicit_tls());
        assert!(message.security == "starttls");
        assert_eq!(message.text, super::SMTP_TEXT_FALLBACK);
        assert_eq!(message.from, "A <a@x.com>");

        // Empty threading values are omitted, matching upstream truthiness.
        let result = send_via_smtp(
            &smtp,
            &secret,
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "x",
            "",
            Some(""),
            Some(""),
            Some(""),
        )
        .expect("send");
        assert_eq!(result["id"], json!(""));
        let empty_headers = &smtp.messages()[1];
        assert!(empty_headers.message_id.is_none());
        assert!(empty_headers.in_reply_to.is_none());
        assert!(empty_headers.references.is_none());

        let failing = FakeSmtp::default().with_failure(SmtpFailure::Authentication {
            smtp_code: "535".into(),
            error_repr: "b'bad'".into(),
        });
        let result = send_via_smtp(
            &failing, &secret, "a@x.com", None, "b@x.com", "Hi", "x", "", None, None, None,
        )
        .expect("send");
        assert_eq!(
            error_text(&result),
            "smtp.example.com rejected the login for u (535). b'bad'"
        );

        let unreachable = FakeSmtp::default().with_failure(SmtpFailure::Io("boom".into()));
        let result = send_via_smtp(
            &unreachable,
            &secret,
            "a@x.com",
            None,
            "b@x.com",
            "Hi",
            "x",
            "",
            None,
            None,
            None,
        )
        .expect("send");
        assert_eq!(
            error_text(&result),
            "Could not reach smtp.example.com:465 — boom"
        );
    }

    #[test]
    fn send_one_dispatches_and_normalizes_transport_errors() {
        let cloud = FakeCloud::default();
        cloud.set_credential(
            "int-1",
            Ok(Some(CloudCredential {
                access_token: Some("tok".into()),
            })),
        );
        let registry = SenderRegistry::with_cloud(std::sync::Arc::new(cloud));

        let http = FakeHttp::default().with_error(HttpError::Timeout);
        let smtp = FakeSmtp::default();
        let transports = Transports {
            http: &http,
            smtp: &smtp,
        };
        let request = SendRequest::new("b@x.com", "Hi", "<b>x</b>", "");
        let result = send_one(
            &registry,
            transports,
            &sender("google", json!({})),
            &request,
        )
        .expect("send");
        assert_eq!(error_text(&result), "Request timed out");

        let http = FakeHttp::default().with_error(HttpError::Network("down".into()));
        let transports = Transports {
            http: &http,
            smtp: &smtp,
        };
        let result = send_one(
            &registry,
            transports,
            &sender("sendgrid", json!({"api_key":"k"})),
            &request,
        )
        .expect("send");
        assert_eq!(error_text(&result), "Network error: down");

        let missing_key = sender("sendgrid", json!({}));
        let transports = Transports {
            http: &http,
            smtp: &smtp,
        };
        let result = send_one(&registry, transports, &missing_key, &request).expect("send");
        assert_eq!(
            error_text(&result),
            "SendGrid sender 'Sender One' has no api_key"
        );

        let result = send_one(
            &registry,
            transports,
            &sender("unknown", json!({})),
            &request,
        )
        .expect("send");
        assert_eq!(error_text(&result), "Unsupported sender provider: unknown");
    }

    #[test]
    fn send_one_requires_hubspot_email_id_and_resolved_token() {
        let cloud = FakeCloud::default();
        cloud.set_credential(
            "int-1",
            Ok(Some(CloudCredential {
                access_token: Some("tok".into()),
            })),
        );
        let registry = SenderRegistry::with_cloud(std::sync::Arc::new(cloud));
        let http = FakeHttp::default().with_response(200, r#"{"requestedAt":"now"}"#);
        let smtp = FakeSmtp::default();
        let transports = Transports {
            http: &http,
            smtp: &smtp,
        };
        let request = SendRequest::new("b@x.com", "Hi", "x", "");
        let result = send_one(
            &registry,
            transports,
            &sender("hubspot", json!({})),
            &request,
        )
        .expect("send");
        assert!(error_text(&result).contains("needs hubspot_email_id"));

        let request = SendRequest {
            hubspot_email_id: Some(5),
            ..request
        };
        let result = send_one(
            &registry,
            transports,
            &sender("hubspot", json!({})),
            &request,
        )
        .expect("send");
        assert_eq!(
            result,
            json!({"success": true, "provider": "hubspot", "id": "now"})
        );
    }

    #[test]
    fn smtp_secret_port_coercion_rejects_bad_values() {
        let smtp = FakeSmtp::default();
        let secret = secret(json!({
            "host": "smtp.example.com",
            "port": "nope",
            "username": "u",
            "password": "p",
        }));
        let result = send_via_smtp(
            &smtp, &secret, "a@x.com", None, "b@x.com", "Hi", "x", "", None, None, None,
        );
        assert!(matches!(result, Err(super::SendError::ValueError(_))));
    }
}
