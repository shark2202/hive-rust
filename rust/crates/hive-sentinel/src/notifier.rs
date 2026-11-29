//! Outbound messaging for Sentinel — Telegram, Slack and the first-party Hive
//! Inbox.
//!
//! A deliberately thin sender: the MCP tools live above core in the dependency
//! graph, so core cannot import them. Tokens are never logged and all I/O goes
//! through an injectable [`HttpTransport`], so tests never touch the network
//! (ADR-012).
//!
//! Parity: `framework/sentinel/notifier.py`.

use std::sync::Arc;

#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::sync::Mutex;

use serde_json::{Map, Value};

use crate::classifier::BoxFuture;
use crate::pycompat::{py_str, py_truthy};

/// Telegram.
pub const CHANNEL_TELEGRAM: &str = "telegram";
/// Slack.
pub const CHANNEL_SLACK: &str = "slack";
/// Hive Inbox — the first-party, account-bound channel served by hive-backend.
/// It needs no per-channel token: it rides the account's cloud JWT.
pub const CHANNEL_HIVE: &str = "hive";

const DEFAULT_TELEGRAM_API: &str = "https://api.telegram.org";
const DEFAULT_SLACK_API: &str = "https://slack.com/api";

/// The outcome of one outbound send.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NotifierResult {
    /// Whether the channel accepted the message.
    pub ok: bool,
    /// Slack `ts` / Telegram `message_id` / Hive row id (as `str`).
    pub message_id: Option<String>,
    /// Human-readable failure reason.
    pub error: Option<String>,
}

impl NotifierResult {
    /// A failed send.
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            message_id: None,
            error: Some(error.into()),
        }
    }

    /// A successful send.
    pub fn sent(message_id: Option<String>) -> Self {
        Self {
            ok: true,
            message_id,
            error: None,
        }
    }
}

/// One HTTP request the notifier/listeners need done.
#[derive(Clone, Debug, PartialEq)]
pub struct HttpRequest {
    /// `GET` / `POST`.
    pub method: String,
    /// Absolute URL.
    pub url: String,
    /// Request headers.
    pub headers: Vec<(String, String)>,
    /// JSON body, when present.
    pub body: Option<Vec<u8>>,
}

/// One HTTP response.
#[derive(Clone, Debug, PartialEq)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Raw body bytes.
    pub body: Vec<u8>,
}

/// The HTTP seam. Hosts inject a real client (e.g. reqwest or a tokio-based
/// client); tests inject a scripted fake. A missing transport is a clean
/// failure, never a fabricated success.
pub trait HttpTransport: Send + Sync {
    /// Perform `request`.
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>>;
}

type EnvFn = Arc<dyn Fn(&str) -> String + Send + Sync>;
type ResolveTokenFn = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// The default Notifier over the Telegram/Slack/Hive REST APIs.
pub struct HttpNotifier {
    transport: Option<Arc<dyn HttpTransport>>,
    env: EnvFn,
    resolve_token: Option<ResolveTokenFn>,
    telegram_api_base: String,
    slack_api_base: String,
}

impl std::fmt::Debug for HttpNotifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpNotifier")
            .field("transport", &self.transport.is_some())
            .field("telegram_api_base", &self.telegram_api_base)
            .field("slack_api_base", &self.slack_api_base)
            .finish_non_exhaustive()
    }
}

impl HttpNotifier {
    /// A notifier over `transport` (or a clean "not configured" failure when
    /// `None`) reading environment variables with the process environment.
    pub fn new(transport: Option<Arc<dyn HttpTransport>>) -> Self {
        Self {
            transport,
            env: Arc::new(|name| std::env::var(name).unwrap_or_default()),
            resolve_token: None,
            telegram_api_base: DEFAULT_TELEGRAM_API.to_string(),
            slack_api_base: DEFAULT_SLACK_API.to_string(),
        }
    }

    /// Replace the environment lookup (tests).
    pub fn with_env(mut self, env: EnvFn) -> Self {
        self.env = env;
        self
    }

    /// Read channel tokens from a credential store before the env var.
    pub fn with_token_resolver(mut self, resolver: ResolveTokenFn) -> Self {
        self.resolve_token = Some(resolver);
        self
    }

    /// Override the API bases (tests).
    pub fn with_api_bases(mut self, telegram: impl Into<String>, slack: impl Into<String>) -> Self {
        self.telegram_api_base = telegram.into();
        self.slack_api_base = slack.into();
        self
    }

    fn getenv(&self, name: &str) -> String {
        (self.env)(name)
    }

    fn credential(&self, credential_id: &str, env_var: &str) -> Option<String> {
        if let Some(resolver) = &self.resolve_token
            && let Some(value) = resolver(credential_id, env_var).filter(|value| !value.is_empty())
        {
            return Some(value);
        }
        Some(self.getenv(env_var)).filter(|value| !value.is_empty())
    }

    /// The Telegram bot token.
    pub fn telegram_token(&self) -> Option<String> {
        self.credential("telegram", "TELEGRAM_BOT_TOKEN")
    }

    /// The Slack bot token.
    pub fn slack_bot_token(&self) -> Option<String> {
        self.credential("slack", "SLACK_BOT_TOKEN")
    }

    /// The Slack Socket Mode app-level token (`xapp-…`).
    pub fn slack_app_token(&self) -> Option<String> {
        self.credential("slack_app", "SLACK_APP_TOKEN")
    }

    /// The hive-backend base URL, trimmed, or `None`.
    pub fn hive_backend_base(&self) -> Option<String> {
        let value = self.getenv("HIVE_CLOUD_BASE");
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// The account cloud JWT, trimmed, or `None`.
    pub fn hive_jwt(&self) -> Option<String> {
        let value = self.getenv("HIVE_CLOUD_JWT");
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// Whether the runtime is signed in (Hive Inbox usable without a channel
    /// token).
    pub fn hive_connected(&self) -> bool {
        self.hive_backend_base().is_some() && self.hive_jwt().is_some()
    }

    fn telegram_base(&self) -> &str {
        if self.telegram_api_base.is_empty() {
            DEFAULT_TELEGRAM_API
        } else {
            &self.telegram_api_base
        }
    }

    fn slack_base(&self) -> &str {
        if self.slack_api_base.is_empty() {
            DEFAULT_SLACK_API
        } else {
            &self.slack_api_base
        }
    }

    async fn post_json(
        &self,
        url: String,
        payload: &Value,
        headers: &[(String, String)],
        secret: &str,
    ) -> Result<(u16, Map<String, Value>), String> {
        let Some(transport) = &self.transport else {
            return Err("http transport not configured".to_string());
        };
        let body = serde_json::to_vec(payload).map_err(|error| error.to_string())?;
        let mut request_headers = vec![(
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        )];
        request_headers.extend_from_slice(headers);
        let response = transport
            .send(HttpRequest {
                method: "POST".to_string(),
                url,
                headers: request_headers,
                body: Some(body),
            })
            .await
            .map_err(|error| redact_secret(&error, secret))?;
        let data = if response.body.iter().all(u8::is_ascii_whitespace) {
            Map::new()
        } else {
            match serde_json::from_slice::<Value>(&response.body) {
                Ok(Value::Object(map)) => map,
                Ok(_) => Map::new(),
                Err(error) => return Err(redact_secret(&error.to_string(), secret)),
            }
        };
        Ok((response.status, data))
    }

    /// Send `text` to `channel`, optionally threaded under `thread_ref`.
    ///
    /// `target` carries the destination (`chat_id` for Telegram, `channel` for
    /// Slack, ignored for Hive). `meta` carries the structured Hive fields and
    /// is ignored by telegram/slack.
    pub async fn send(
        &self,
        channel: &str,
        target: &Map<String, Value>,
        text: &str,
        thread_ref: Option<&Map<String, Value>>,
        meta: Option<&Map<String, Value>>,
    ) -> NotifierResult {
        match channel {
            CHANNEL_TELEGRAM => self.send_telegram(target, text, thread_ref).await,
            CHANNEL_SLACK => self.send_slack(target, text, thread_ref).await,
            CHANNEL_HIVE => self.send_hive(text, meta.unwrap_or(&Map::new())).await,
            _ => NotifierResult::failed(format!("unknown channel {channel:?}")),
        }
    }

    async fn send_telegram(
        &self,
        target: &Map<String, Value>,
        text: &str,
        thread_ref: Option<&Map<String, Value>>,
    ) -> NotifierResult {
        let Some(token) = self.telegram_token() else {
            return NotifierResult::failed("telegram token not configured");
        };
        let chat_id = match target.get("chat_id") {
            Some(value) if py_truthy(value) => value.clone(),
            _ => return NotifierResult::failed("telegram target missing chat_id"),
        };
        let mut payload = Map::new();
        payload.insert("chat_id".to_string(), chat_id);
        payload.insert("text".to_string(), Value::String(text.to_string()));
        if let Some(message_id) = thread_ref.and_then(|thread| thread.get("message_id"))
            && py_truthy(message_id)
        {
            payload.insert("reply_to_message_id".to_string(), message_id.clone());
        }
        let url = format!("{}/bot{token}/sendMessage", self.telegram_base());
        let response = match self
            .post_json(url, &Value::Object(payload), &[], &token)
            .await
        {
            Ok(response) => response,
            Err(error) => {
                eprintln!("sentinel: telegram send failed: {error}");
                return NotifierResult::failed(error);
            }
        };
        let (_, data) = response;
        if !data.get("ok").is_some_and(py_truthy) {
            let description = data
                .get("description")
                .map_or_else(|| "telegram error".to_string(), py_str);
            return NotifierResult::failed(description);
        }
        let message_id = data
            .get("result")
            .and_then(Value::as_object)
            .and_then(|result| result.get("message_id"))
            .filter(|value| !value.is_null())
            .map(py_str);
        NotifierResult::sent(message_id)
    }

    async fn send_slack(
        &self,
        target: &Map<String, Value>,
        text: &str,
        thread_ref: Option<&Map<String, Value>>,
    ) -> NotifierResult {
        let Some(token) = self.slack_bot_token() else {
            return NotifierResult::failed("slack token not configured");
        };
        let channel = match target.get("channel") {
            Some(value) if py_truthy(value) => value.clone(),
            _ => return NotifierResult::failed("slack target missing channel"),
        };
        let mut payload = Map::new();
        payload.insert("channel".to_string(), channel);
        payload.insert("text".to_string(), Value::String(text.to_string()));
        if let Some(ts) = thread_ref.and_then(|thread| thread.get("ts"))
            && py_truthy(ts)
        {
            payload.insert("thread_ts".to_string(), ts.clone());
        }
        let url = format!("{}/chat.postMessage", self.slack_base());
        let headers = vec![("Authorization".to_string(), format!("Bearer {token}"))];
        let (_, data) = match self
            .post_json(url, &Value::Object(payload), &headers, &token)
            .await
        {
            Ok(response) => response,
            Err(error) => {
                eprintln!("sentinel: slack send failed: {error}");
                return NotifierResult::failed(error);
            }
        };
        if !data.get("ok").is_some_and(py_truthy) {
            let message = data
                .get("error")
                .map_or_else(|| "slack error".to_string(), py_str);
            return NotifierResult::failed(message);
        }
        let message_id = data.get("ts").filter(|value| !value.is_null()).map(py_str);
        NotifierResult::sent(message_id)
    }

    async fn send_hive(&self, body: &str, meta: &Map<String, Value>) -> NotifierResult {
        let (Some(base), Some(jwt)) = (self.hive_backend_base(), self.hive_jwt()) else {
            return NotifierResult::failed("hive not connected (no cloud JWT/base)");
        };
        let kind = match meta.get("kind") {
            Some(value) if !value.is_null() && !py_str(value).is_empty() => py_str(value),
            _ => "blocker".to_string(),
        };
        let title = meta
            .get("title")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, py_str);
        let mut payload = Map::new();
        for key in ["runtime_id", "session_id", "colony_id"] {
            payload.insert(
                key.to_string(),
                meta.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        payload.insert("kind".to_string(), Value::String(kind));
        payload.insert("title".to_string(), Value::String(title));
        payload.insert("body".to_string(), Value::String(body.to_string()));
        payload.insert(
            "correlation_token".to_string(),
            meta.get("correlation_token")
                .cloned()
                .unwrap_or(Value::Null),
        );
        payload.insert(
            "deep_link".to_string(),
            meta.get("deep_link").cloned().unwrap_or(Value::Null),
        );
        let headers = vec![("Authorization".to_string(), format!("Bearer {jwt}"))];
        let (status, data) = match self
            .post_json(
                format!("{base}/v1/inbox/messages"),
                &Value::Object(payload),
                &headers,
                &jwt,
            )
            .await
        {
            Ok(response) => response,
            Err(error) => {
                eprintln!("sentinel: hive send failed: {error}");
                return NotifierResult::failed(error);
            }
        };
        if status >= 300 {
            return NotifierResult::failed(format!("hive ingest HTTP {status}"));
        }
        let message_id = data.get("id").filter(|value| !value.is_null()).map(py_str);
        NotifierResult::sent(message_id)
    }

    /// Close any open Hive Inbox message for `session_id` — used when the
    /// colony was answered out of band. Best-effort; no-ops when signed out.
    pub async fn resolve_hive_session(&self, session_id: &str, resolved_by: &str) -> bool {
        let (Some(base), Some(jwt)) = (self.hive_backend_base(), self.hive_jwt()) else {
            return false;
        };
        let mut payload = Map::new();
        payload.insert(
            "session_id".to_string(),
            Value::String(session_id.to_string()),
        );
        payload.insert(
            "resolved_by".to_string(),
            Value::String(resolved_by.to_string()),
        );
        let headers = vec![("Authorization".to_string(), format!("Bearer {jwt}"))];
        match self
            .post_json(
                format!("{base}/v1/inbox/resolve"),
                &Value::Object(payload),
                &headers,
                &jwt,
            )
            .await
        {
            Ok((status, _)) => status < 300,
            Err(error) => {
                eprintln!("sentinel: hive resolve failed: {error}");
                false
            }
        }
    }
}

/// Keep a provider token out of logs and user-visible errors. A transport error
/// often includes the request URL, and Telegram puts the bot token in the URL
/// path.
fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_string();
    }
    text.replace(secret, "[REDACTED]")
}

impl crate::manager::Notifier for HttpNotifier {
    fn send<'a>(
        &'a self,
        channel: &'a str,
        target: &'a Map<String, Value>,
        text: &'a str,
        thread_ref: Option<&'a Map<String, Value>>,
        meta: Option<&'a Map<String, Value>>,
    ) -> BoxFuture<'a, NotifierResult> {
        Box::pin(
            async move { HttpNotifier::send(self, channel, target, text, thread_ref, meta).await },
        )
    }
}

impl crate::manager::ChannelTokenProvider for HttpNotifier {
    fn telegram_token(&self) -> Option<String> {
        HttpNotifier::telegram_token(self)
    }

    fn slack_app_token(&self) -> Option<String> {
        HttpNotifier::slack_app_token(self)
    }

    fn hive_connected(&self) -> bool {
        HttpNotifier::hive_connected(self)
    }
}

impl crate::manager::HiveSessionResolver for HttpNotifier {
    fn resolve_hive_session<'a>(
        &'a self,
        session_id: &'a str,
        resolved_by: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(
            async move { HttpNotifier::resolve_hive_session(self, session_id, resolved_by).await },
        )
    }
}

/// An in-memory transport used by tests to script responses and inspect
/// requests without a network.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct FakeTransport {
    responses: Mutex<VecDeque<FakeResponse>>,
    requests: Mutex<Vec<HttpRequest>>,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) enum FakeResponse {
    Body(String),
    Status(u16, String),
    Error(String),
}

#[cfg(test)]
impl FakeTransport {
    pub(crate) fn new(responses: Vec<FakeResponse>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn requests(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[cfg(test)]
impl HttpTransport for FakeTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request);
        let response = self
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or(FakeResponse::Body("{}".to_string()));
        Box::pin(async move {
            match response {
                FakeResponse::Body(body) => Ok(HttpResponse {
                    status: 200,
                    body: body.into_bytes(),
                }),
                FakeResponse::Status(status, body) => Ok(HttpResponse {
                    status,
                    body: body.into_bytes(),
                }),
                FakeResponse::Error(error) => Err(error),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn notifier(
        env: &[(&str, &str)],
        responses: Vec<FakeResponse>,
    ) -> (HttpNotifier, Arc<FakeTransport>) {
        let values: HashMap<String, String> = env
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        let transport = FakeTransport::new(responses);
        let notifier = HttpNotifier::new(Some(transport.clone()))
            .with_env(Arc::new(move |name| {
                values.get(name).cloned().unwrap_or_default()
            }))
            .with_api_bases("https://tg.test", "https://slack.test");
        (notifier, transport)
    }

    fn target(entries: Value) -> Map<String, Value> {
        entries.as_object().cloned().unwrap_or_default()
    }

    // Parity-exempt: Go-only log/error hygiene; a transport failure carries the
    // request URL, and Telegram's URL contains the bot token.
    #[tokio::test]
    async fn redacts_token_from_transport_errors() {
        let token = "123456:AAH-secret-token";
        let (notifier, _) = notifier(
            &[("TELEGRAM_BOT_TOKEN", token)],
            vec![FakeResponse::Error(format!(
                "Post https://api.telegram.org/bot{token}/sendMessage: dial tcp: failed"
            ))],
        );
        let result = notifier
            .send(
                CHANNEL_TELEGRAM,
                &target(serde_json::json!({"chat_id": "9"})),
                "hello",
                None,
                None,
            )
            .await;
        assert!(!result.ok);
        let error = result.error.expect("error");
        assert!(!error.contains(token));
        assert!(error.contains("[REDACTED]"));
    }

    // Parity: test_sentinel_notifier.py::test_telegram_send_threads_reply
    #[tokio::test]
    async fn telegram_send_threads_reply() {
        let (notifier, transport) = notifier(
            &[("TELEGRAM_BOT_TOKEN", "T")],
            vec![FakeResponse::Body(
                r#"{"ok": true, "result": {"message_id": 77}}"#.to_string(),
            )],
        );
        let result = notifier
            .send(
                CHANNEL_TELEGRAM,
                &target(serde_json::json!({"chat_id": "9"})),
                "hello",
                Some(&target(serde_json::json!({"message_id": 5}))),
                None,
            )
            .await;
        assert!(result.ok);
        assert_eq!(result.message_id.as_deref(), Some("77"));
        let request = &transport.requests()[0];
        assert!(request.url.ends_with("/botT/sendMessage"));
        let payload: Value =
            serde_json::from_slice(request.body.as_ref().expect("body")).expect("json");
        assert_eq!(payload.get("chat_id"), Some(&serde_json::json!("9")));
        assert_eq!(
            payload.get("reply_to_message_id"),
            Some(&serde_json::json!(5))
        );
    }

    // Parity: test_sentinel_notifier.py::test_slack_send_threads_and_auths
    #[tokio::test]
    async fn slack_send_threads_and_auths() {
        let (notifier, transport) = notifier(
            &[("SLACK_BOT_TOKEN", "xoxb-1")],
            vec![FakeResponse::Body(
                r#"{"ok": true, "ts": "123.45"}"#.to_string(),
            )],
        );
        let result = notifier
            .send(
                CHANNEL_SLACK,
                &target(serde_json::json!({"channel": "C1"})),
                "hi",
                Some(&target(serde_json::json!({"ts": "100.1"}))),
                None,
            )
            .await;
        assert!(result.ok);
        assert_eq!(result.message_id.as_deref(), Some("123.45"));
        let request = &transport.requests()[0];
        assert!(request.url.ends_with("/chat.postMessage"));
        assert!(
            request
                .headers
                .iter()
                .any(|(key, value)| key == "Authorization" && value == "Bearer xoxb-1")
        );
        let payload: Value =
            serde_json::from_slice(request.body.as_ref().expect("body")).expect("json");
        assert_eq!(payload.get("channel"), Some(&serde_json::json!("C1")));
        assert_eq!(payload.get("thread_ts"), Some(&serde_json::json!("100.1")));
    }

    // Parity: test_sentinel_notifier.py::test_telegram_error_surfaces
    #[tokio::test]
    async fn telegram_error_surfaces() {
        let (notifier, _) = notifier(
            &[("TELEGRAM_BOT_TOKEN", "T")],
            vec![FakeResponse::Body(
                r#"{"ok": false, "description": "chat not found"}"#.to_string(),
            )],
        );
        let result = notifier
            .send(
                CHANNEL_TELEGRAM,
                &target(serde_json::json!({"chat_id": "9"})),
                "hi",
                None,
                None,
            )
            .await;
        assert!(!result.ok);
        assert!(result.error.expect("error").contains("chat not found"));
    }

    // Parity: test_sentinel_notifier.py::test_missing_token_fails_cleanly
    #[tokio::test]
    async fn missing_token_fails_cleanly() {
        let (notifier, _) = notifier(&[], Vec::new());
        let result = notifier
            .send(
                CHANNEL_TELEGRAM,
                &target(serde_json::json!({"chat_id": "9"})),
                "hi",
                None,
                None,
            )
            .await;
        assert!(!result.ok);
        assert!(
            result
                .error
                .expect("error")
                .to_lowercase()
                .contains("token")
        );
    }

    // Parity: test_sentinel_notifier.py::test_unknown_channel
    #[tokio::test]
    async fn unknown_channel_fails() {
        let (notifier, _) = notifier(&[], Vec::new());
        assert!(
            !notifier
                .send("carrier_pigeon", &Map::new(), "hi", None, None)
                .await
                .ok
        );
    }

    // Parity-exempt: notifier.py::_send_hive has no Python test; this asserts
    // the structured Hive ingest payload and account-JWT auth directly.
    #[tokio::test]
    async fn hive_send_posts_structured_meta() {
        let (notifier, transport) = notifier(
            &[
                ("HIVE_CLOUD_BASE", "https://backend.example"),
                ("HIVE_CLOUD_JWT", "jwt-1"),
            ],
            vec![FakeResponse::Body(r#"{"id": "row-1"}"#.to_string())],
        );
        assert!(notifier.hive_connected());
        let result = notifier
            .send(
                CHANNEL_HIVE,
                &Map::new(),
                "body text 🙂",
                None,
                Some(&target(serde_json::json!({
                    "runtime_id": "rt-1",
                    "runtime_kind": "local",
                    "session_id": "s1",
                    "colony_id": "c1",
                    "kind": "blocker",
                    "title": "Colony c1 needs you",
                    "correlation_token": "tok",
                }))),
            )
            .await;
        assert!(result.ok);
        assert_eq!(result.message_id.as_deref(), Some("row-1"));
        let request = &transport.requests()[0];
        assert!(request.url.ends_with("/v1/inbox/messages"));
        assert!(
            request
                .headers
                .iter()
                .any(|(key, value)| key == "Authorization" && value == "Bearer jwt-1")
        );
        let payload: Value =
            serde_json::from_slice(request.body.as_ref().expect("body")).expect("json");
        assert_eq!(
            payload.get("body"),
            Some(&serde_json::json!("body text 🙂"))
        );
        assert_eq!(payload.get("runtime_id"), Some(&serde_json::json!("rt-1")));
        assert_eq!(
            payload.get("correlation_token"),
            Some(&serde_json::json!("tok"))
        );
    }

    // Parity-exempt: notifier.py::resolve_hive_session has no Python test.
    #[tokio::test]
    async fn resolve_hive_session_2xx_is_true() {
        let (notifier, transport) = notifier(
            &[
                ("HIVE_CLOUD_BASE", "https://backend.example"),
                ("HIVE_CLOUD_JWT", "jwt-1"),
            ],
            vec![FakeResponse::Status(204, "{}".to_string())],
        );
        assert!(notifier.resolve_hive_session("s1", "local").await);
        assert!(transport.requests()[0].url.ends_with("/v1/inbox/resolve"));
    }

    #[tokio::test]
    async fn missing_transport_is_an_error_not_a_success() {
        let notifier = HttpNotifier::new(None).with_env(Arc::new(|name| {
            if name == "TELEGRAM_BOT_TOKEN" {
                "T".to_string()
            } else {
                String::new()
            }
        }));
        let result = notifier
            .send(
                CHANNEL_TELEGRAM,
                &target(serde_json::json!({"chat_id": "9"})),
                "hi",
                None,
                None,
            )
            .await;
        assert!(!result.ok);
        assert!(result.error.expect("error").contains("transport"));
    }

    #[tokio::test]
    async fn hive_http_failure_and_not_connected_fail() {
        let (failing, _) = notifier(
            &[
                ("HIVE_CLOUD_BASE", "https://backend.example"),
                ("HIVE_CLOUD_JWT", "jwt-1"),
            ],
            vec![FakeResponse::Status(500, "{}".to_string())],
        );
        let result = failing
            .send(CHANNEL_HIVE, &Map::new(), "x", None, None)
            .await;
        assert!(!result.ok);
        assert_eq!(result.error.as_deref(), Some("hive ingest HTTP 500"));

        let (signed_out, _) = notifier(&[], Vec::new());
        let result = signed_out
            .send(CHANNEL_HIVE, &Map::new(), "x", None, None)
            .await;
        assert!(!result.ok);
        assert!(result.error.expect("error").contains("not connected"));
    }

    #[tokio::test]
    async fn token_resolver_precedes_env() {
        let transport = FakeTransport::new(vec![FakeResponse::Body(
            r#"{"ok": true, "ts": "1.1"}"#.to_string(),
        )]);
        let notifier = HttpNotifier::new(Some(transport.clone()))
            .with_env(Arc::new(|_| "env-token".to_string()))
            .with_token_resolver(Arc::new(|credential, _| {
                if credential == "slack" {
                    Some("stored-token".to_string())
                } else {
                    None
                }
            }));
        let result = notifier
            .send(
                CHANNEL_SLACK,
                &target(serde_json::json!({"channel": "C1"})),
                "hi",
                None,
                None,
            )
            .await;
        assert!(result.ok);
        assert!(
            transport.requests()[0]
                .headers
                .iter()
                .any(|(key, value)| key == "Authorization" && value == "Bearer stored-token")
        );
    }

    #[tokio::test]
    async fn invalid_json_body_surfaces_an_error() {
        let (notifier, _) = notifier(
            &[("TELEGRAM_BOT_TOKEN", "T")],
            vec![FakeResponse::Body("not json".to_string())],
        );
        let result = notifier
            .send(
                CHANNEL_TELEGRAM,
                &target(serde_json::json!({"chat_id": "9"})),
                "hi",
                None,
                None,
            )
            .await;
        assert!(!result.ok);
    }
}
