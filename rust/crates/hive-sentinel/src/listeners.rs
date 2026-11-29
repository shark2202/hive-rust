//! Inbound listeners — receive user replies and hand them to the manager.
//!
//! Every channel uses an *outbound* connection, which works behind NAT (the
//! runtime is on localhost): Telegram via `getUpdates` long-poll, Slack via
//! Socket Mode, Hive Inbox via an SSE subscription to hive-backend. Each runs as
//! a single process-global task — both Telegram and Slack are
//! single-connection per token, so two pollers would conflict.
//!
//! The transport is injectable ([`HttpTransport`], [`SocketDialer`],
//! [`SseTransport`]) so parsing, routing and the retry structure are testable
//! without a network. Listeners never fabricate inbound events: a missing
//! transport simply disables the channel.
//!
//! Parity: `framework/sentinel/listeners.py`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::classifier::BoxFuture;
use crate::notifier::{HttpRequest, HttpTransport};
use crate::pycompat::{py_int, py_str, py_truthy};
use crate::token::format_ref;

const TELEGRAM_POLL_TIMEOUT_SECONDS: u64 = 30;
const TELEGRAM_BACKOFF_SECS: u64 = 3;
const SLACK_BACKOFF_SECS: u64 = 5;
const DEFAULT_TELEGRAM_API: &str = "https://api.telegram.org";
const DEFAULT_SLACK_API: &str = "https://slack.com/api";

/// The manager surface the listeners need.
pub trait InboundSink: Send + Sync {
    /// Stash the latest inbound chat seen on `channel`.
    fn record_recent_chat(&self, channel: &str, info: Map<String, Value>);
    /// Route one inbound reply.
    fn on_inbound<'a>(
        &'a self,
        channel: &'a str,
        sender_id: &'a str,
        text: &'a str,
        thread_ref: Option<&'a Map<String, Value>>,
        source: Option<&'a str>,
    ) -> BoxFuture<'a, ()>;
}

/// The minimal websocket surface Slack Socket Mode needs, so the transport can
/// be injected without a websocket dependency.
pub trait SocketConn: Send + Sync {
    /// Read one message; an error means the socket closed or failed.
    fn read_message<'a>(&'a self) -> BoxFuture<'a, Result<Vec<u8>, String>>;
    /// Send one JSON envelope.
    fn write_json(&self, value: Value) -> Result<(), String>;
    /// Close the socket.
    fn close(&self) -> Result<(), String>;
}

/// Opens a websocket connection to a Socket Mode URL.
pub trait SocketDialer: Send + Sync {
    /// Dial `url`.
    fn dial<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Arc<dyn SocketConn>, String>>;
}

/// A line source for the Hive Inbox SSE stream.
pub trait SseStream: Send {
    /// The next line, or `None` at end of stream.
    fn next_line<'a>(&'a mut self) -> BoxFuture<'a, Result<Option<String>, String>>;
}

/// Opens an SSE connection.
pub trait SseTransport: Send + Sync {
    /// Open the stream described by `request`.
    fn open<'a>(
        &'a self,
        request: HttpRequest,
    ) -> BoxFuture<'a, Result<Box<dyn SseStream>, String>>;
}

/// Resolved Hive Inbox connection state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HiveStreamConfig {
    /// hive-backend base URL.
    pub base_url: String,
    /// Account cloud JWT.
    pub jwt: String,
    /// This runtime's routing id.
    pub runtime_id: String,
    /// `"local"` / `"cloud"`.
    pub runtime_kind: String,
}

fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn sleep_backoff(seconds: u64) {
    tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
}

fn message_of(value: &Value) -> Option<&Map<String, Value>> {
    value.get("message").and_then(Value::as_object)
}

fn map_of(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

fn first_string(map: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = map.get(*key).and_then(Value::as_str)
            && !value.is_empty()
        {
            return value.to_string();
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// Telegram
// ---------------------------------------------------------------------------

/// Long-polls `getUpdates` and forwards text messages.
pub struct TelegramListener {
    sink: Arc<dyn InboundSink>,
    transport: Option<Arc<dyn HttpTransport>>,
    token: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    base_url: String,
}

impl TelegramListener {
    /// A Telegram listener. A missing token or transport disables it at run
    /// time; parsing remains testable.
    pub fn new(
        sink: Arc<dyn InboundSink>,
        transport: Option<Arc<dyn HttpTransport>>,
        token: Arc<dyn Fn() -> Option<String> + Send + Sync>,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            sink,
            transport,
            token,
            base_url: base_url.into(),
        }
    }

    /// The configured app token (tests / factory).
    pub fn token(&self) -> Option<String> {
        (self.token)()
    }

    fn base_url(&self) -> &str {
        if self.base_url.is_empty() {
            DEFAULT_TELEGRAM_API
        } else {
            &self.base_url
        }
    }

    /// Long-poll until the task is aborted. Transient errors back off.
    pub async fn run(&self) {
        let Some(token) = self.token() else {
            return;
        };
        let Some(transport) = self.transport.clone() else {
            return;
        };
        let mut offset: Option<i64> = None;
        eprintln!("[sentinel] telegram listener started");
        loop {
            let mut url = format!(
                "{}/bot{token}/getUpdates?timeout={TELEGRAM_POLL_TIMEOUT_SECONDS}&allowed_updates={}",
                self.base_url(),
                url_encode("[\"message\"]")
            );
            if let Some(value) = offset {
                url.push_str(&format!("&offset={value}"));
            }
            let response = match transport
                .send(HttpRequest {
                    method: "GET".to_string(),
                    url,
                    headers: Vec::new(),
                    body: None,
                })
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    eprintln!("[sentinel] telegram poll error: {error}");
                    sleep_backoff(TELEGRAM_BACKOFF_SECS).await;
                    continue;
                }
            };
            let decoded: Value = match serde_json::from_slice(&response.body) {
                Ok(value) => value,
                Err(error) => {
                    eprintln!("[sentinel] telegram poll decode error: {error}");
                    sleep_backoff(TELEGRAM_BACKOFF_SECS).await;
                    continue;
                }
            };
            if let Some(updates) = decoded.get("result").and_then(Value::as_array) {
                for update in updates {
                    if let Some(update_id) = update.get("update_id").and_then(py_int) {
                        offset = Some(update_id + 1);
                    }
                    self.handle_update(update).await;
                }
            }
        }
    }

    /// Parse one Telegram update and forward it.
    pub async fn handle_update(&self, update: &Value) {
        let Some(message) = message_of(update) else {
            return;
        };
        let chat = map_of(message.get("chat"));
        let sender = map_of(message.get("from"));

        let sender_id = sender
            .get("id")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, py_str);
        let chat_id = chat
            .get("id")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, py_str);

        // Record the chat for sentinel_setup detect_chat BEFORE the text gate
        // (a "Start" tap or any message is enough to identify the chat).
        if !chat_id.is_empty() {
            let mut info = Map::new();
            info.insert("chat_id".to_string(), Value::String(chat_id.clone()));
            info.insert("sender_id".to_string(), Value::String(sender_id.clone()));
            info.insert(
                "chat_title".to_string(),
                Value::String(first_string(&chat, &["title", "first_name", "username"])),
            );
            info.insert(
                "sender_name".to_string(),
                Value::String(first_string(&sender, &["username", "first_name"])),
            );
            self.sink.record_recent_chat("telegram", info);
        }

        let Some(text) = message
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        else {
            return;
        };
        let mut thread_ref = Map::new();
        if let Some(message_id) = message
            .get("reply_to_message")
            .and_then(Value::as_object)
            .and_then(|reply| reply.get("message_id"))
            .filter(|value| !value.is_null())
        {
            thread_ref.insert("message_id".to_string(), message_id.clone());
        }
        let thread_ref = if thread_ref.is_empty() {
            None
        } else {
            Some(thread_ref)
        };
        let source = if chat_id.is_empty() {
            None
        } else {
            Some(chat_id.as_str())
        };
        self.sink
            .on_inbound("telegram", &sender_id, text, thread_ref.as_ref(), source)
            .await;
    }
}

// ---------------------------------------------------------------------------
// Slack Socket Mode
// ---------------------------------------------------------------------------

/// Receives Slack events over Socket Mode.
pub struct SlackSocketListener {
    sink: Arc<dyn InboundSink>,
    transport: Option<Arc<dyn HttpTransport>>,
    token: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    base_url: String,
    dialer: Option<Arc<dyn SocketDialer>>,
}

impl SlackSocketListener {
    /// A Slack listener. A nil dialer makes [`Self::run`] back off; the parsing
    /// surface stays fully testable.
    pub fn new(
        sink: Arc<dyn InboundSink>,
        transport: Option<Arc<dyn HttpTransport>>,
        token: Arc<dyn Fn() -> Option<String> + Send + Sync>,
        base_url: impl Into<String>,
        dialer: Option<Arc<dyn SocketDialer>>,
    ) -> Self {
        Self {
            sink,
            transport,
            token,
            base_url: base_url.into(),
            dialer,
        }
    }

    /// The configured app token.
    pub fn token(&self) -> Option<String> {
        (self.token)()
    }

    /// Whether a Socket Mode dialer is wired.
    pub fn has_dialer(&self) -> bool {
        self.dialer.is_some()
    }

    fn base_url(&self) -> &str {
        if self.base_url.is_empty() {
            DEFAULT_SLACK_API
        } else {
            &self.base_url
        }
    }

    /// Open and consume Socket Mode connections until the task is aborted.
    pub async fn run(&self) {
        let Some(app_token) = self.token() else {
            return;
        };
        eprintln!("[sentinel] slack socket-mode listener started");
        loop {
            let socket_url = match self.open_socket(&app_token).await {
                Ok(url) => url,
                Err(error) => {
                    eprintln!("[sentinel] slack apps.connections.open error: {error}");
                    sleep_backoff(SLACK_BACKOFF_SECS).await;
                    continue;
                }
            };
            let Some(socket_url) = socket_url else {
                sleep_backoff(SLACK_BACKOFF_SECS).await;
                continue;
            };
            let Some(dialer) = self.dialer.clone() else {
                eprintln!("[sentinel] slack socket dialer not configured");
                sleep_backoff(SLACK_BACKOFF_SECS).await;
                continue;
            };
            let connection = match dialer.dial(&socket_url).await {
                Ok(connection) => connection,
                Err(error) => {
                    eprintln!("[sentinel] slack socket error: {error}");
                    sleep_backoff(SLACK_BACKOFF_SECS).await;
                    continue;
                }
            };
            loop {
                let raw = match connection.read_message().await {
                    Ok(raw) => raw,
                    Err(error) => {
                        let _ = connection.close();
                        eprintln!("[sentinel] slack socket error: {error}");
                        sleep_backoff(SLACK_BACKOFF_SECS).await;
                        break;
                    }
                };
                let Ok(text) = String::from_utf8(raw) else {
                    continue;
                };
                self.handle_ws_message(Some(connection.as_ref()), &text)
                    .await;
            }
        }
    }

    /// Call `apps.connections.open`; `Ok(None)` is a logical channel failure.
    pub async fn open_socket(&self, app_token: &str) -> Result<Option<String>, String> {
        let Some(transport) = self.transport.clone() else {
            return Err("slack transport not configured".to_string());
        };
        let response = transport
            .send(HttpRequest {
                method: "POST".to_string(),
                url: format!("{}/apps.connections.open", self.base_url()),
                headers: vec![("Authorization".to_string(), format!("Bearer {app_token}"))],
                body: None,
            })
            .await?;
        let data: Value =
            serde_json::from_slice(&response.body).map_err(|error| error.to_string())?;
        if !data.get("ok").is_some_and(py_truthy) {
            eprintln!(
                "[sentinel] slack apps.connections.open failed: {}",
                data.get("error").map_or_else(String::new, py_str)
            );
            return Ok(None);
        }
        Ok(data
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .map(str::to_string))
    }

    /// Parse one Socket Mode envelope, ack it, and forward message events. Bot
    /// echoes (including our own outbound messages) are ignored.
    pub async fn handle_ws_message(&self, connection: Option<&dyn SocketConn>, raw: &str) {
        let Ok(decoded) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let Some(object) = decoded.as_object() else {
            return;
        };
        if let Some(envelope_id) = object.get("envelope_id").filter(|value| py_truthy(value))
            && let Some(connection) = connection
        {
            let mut ack = Map::new();
            ack.insert("envelope_id".to_string(), envelope_id.clone());
            let _ = connection.write_json(Value::Object(ack));
        }
        if object.get("type").and_then(Value::as_str) != Some("events_api") {
            return;
        }
        let event = object
            .get("payload")
            .and_then(Value::as_object)
            .and_then(|payload| payload.get("event"))
            .and_then(Value::as_object);
        let Some(event) = event else {
            return;
        };
        if event.get("type").and_then(Value::as_str) != Some("message") {
            return;
        }
        if event.get("bot_id").is_some_and(py_truthy) || event.get("subtype").is_some_and(py_truthy)
        {
            return;
        }
        let Some(text) = event
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        else {
            return;
        };
        let sender_id = event
            .get("user")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, py_str);
        let channel = event
            .get("channel")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, py_str);
        let ts = event
            .get("thread_ts")
            .filter(|value| py_truthy(value))
            .or_else(|| event.get("ts"))
            .cloned()
            .unwrap_or(Value::Null);
        let mut thread_ref = Map::new();
        thread_ref.insert("ts".to_string(), ts);
        let source = if channel.is_empty() {
            None
        } else {
            Some(channel.as_str())
        };
        self.sink
            .on_inbound("slack", &sender_id, text, Some(&thread_ref), source)
            .await;
    }
}

// ---------------------------------------------------------------------------
// Hive Inbox (SSE)
// ---------------------------------------------------------------------------

/// Subscribes to hive-backend's runtime reply stream. Each reply is wrapped
/// with the escalation's `(ref: …)` token so it routes through `on_inbound`
/// exactly like a quoted Telegram/Slack reply.
pub struct HiveInboxListener {
    sink: Arc<dyn InboundSink>,
    transport: Option<Arc<dyn SseTransport>>,
    config: Arc<dyn Fn() -> HiveStreamConfig + Send + Sync>,
}

impl HiveInboxListener {
    /// A Hive Inbox listener.
    pub fn new(
        sink: Arc<dyn InboundSink>,
        transport: Option<Arc<dyn SseTransport>>,
        config: Arc<dyn Fn() -> HiveStreamConfig + Send + Sync>,
    ) -> Self {
        Self {
            sink,
            transport,
            config,
        }
    }

    /// Keep one SSE subscription open, reconnecting with backoff.
    pub async fn run(&self) {
        let config = (self.config)();
        if config.base_url.is_empty() || config.jwt.is_empty() {
            return;
        }
        let Some(transport) = self.transport.clone() else {
            return;
        };
        let url = format!(
            "{}/v1/inbox/runtime/stream?runtime_id={}&kind={}",
            config.base_url,
            url_encode(&config.runtime_id),
            url_encode(&config.runtime_kind)
        );
        eprintln!(
            "[sentinel] hive inbox listener started (runtime_id={} kind={})",
            config.runtime_id, config.runtime_kind
        );
        loop {
            let request = HttpRequest {
                method: "GET".to_string(),
                url: url.clone(),
                headers: vec![
                    (
                        "Authorization".to_string(),
                        format!("Bearer {}", config.jwt),
                    ),
                    ("Accept".to_string(), "text/event-stream".to_string()),
                ],
                body: None,
            };
            match transport.open(request).await {
                Ok(mut stream) => match self.consume_sse(stream.as_mut()).await {
                    Ok(()) => {}
                    Err(error) => eprintln!("[sentinel] hive stream error: {error}"),
                },
                Err(error) => eprintln!("[sentinel] hive stream error: {error}"),
            }
            sleep_backoff(TELEGRAM_BACKOFF_SECS).await;
        }
    }

    /// Parse SSE frames on an open stream, dispatching `reply` events. A final
    /// frame without a trailing blank line still dispatches (end-of-stream
    /// flush).
    pub async fn consume_sse(&self, stream: &mut dyn SseStream) -> Result<(), String> {
        let mut event = "message".to_string();
        let mut data_lines: Vec<String> = Vec::new();
        while let Some(line) = stream.next_line().await? {
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                if !data_lines.is_empty() {
                    self.handle_event(&event, &data_lines.join("\n")).await;
                }
                event = "message".to_string();
                data_lines.clear();
                continue;
            }
            if line.starts_with(':') {
                continue; // comment / keepalive
            }
            if let Some(rest) = line.strip_prefix("event:") {
                event = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim().to_string());
            }
        }
        if !data_lines.is_empty() {
            self.handle_event(&event, &data_lines.join("\n")).await;
        }
        Ok(())
    }

    /// Dispatch one parsed SSE frame.
    pub async fn handle_event(&self, event: &str, raw: &str) {
        if event != "reply" {
            return;
        }
        let Ok(decoded) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let Some(object) = decoded.as_object() else {
            return;
        };
        let token = object
            .get("correlation_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty());
        let reply = object
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty());
        let (Some(token), Some(reply)) = (token, reply) else {
            return;
        };
        // Wrap with the (ref: token) footer so on_inbound resolves by token,
        // then strips it before injecting the reply into the queen.
        let envelope = format!("{} {reply}", format_ref(token));
        let colony_id = object
            .get("colony_id")
            .filter(|value| !value.is_null())
            .map_or_else(String::new, py_str);
        let source = if colony_id.is_empty() {
            None
        } else {
            Some(colony_id.as_str())
        };
        self.sink
            .on_inbound("hive", "hive", &envelope, None, source)
            .await;
    }
}

// ---------------------------------------------------------------------------
// Manager listener adapters
// ---------------------------------------------------------------------------

impl crate::manager::Listener for TelegramListener {
    fn run(self: Arc<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move { TelegramListener::run(self.as_ref()).await })
    }
}

impl crate::manager::Listener for SlackSocketListener {
    fn run(self: Arc<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move { SlackSocketListener::run(self.as_ref()).await })
    }
}

impl crate::manager::Listener for HiveInboxListener {
    fn run(self: Arc<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move { HiveInboxListener::run(self.as_ref()).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifier::{FakeResponse, FakeTransport};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct RecordingSink {
        chats: Mutex<Map<String, Value>>,
        calls: Mutex<Vec<InboundCall>>,
        count: AtomicUsize,
    }

    #[derive(Clone, Debug, PartialEq)]
    struct InboundCall {
        channel: String,
        sender_id: String,
        text: String,
        thread_ref: Map<String, Value>,
        source: String,
    }

    impl RecordingSink {
        fn calls(&self) -> Vec<InboundCall> {
            self.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn count(&self) -> usize {
            self.count.load(Ordering::Relaxed)
        }
    }

    impl InboundSink for RecordingSink {
        fn record_recent_chat(&self, channel: &str, info: Map<String, Value>) {
            self.chats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(channel.to_string(), Value::Object(info));
        }

        fn on_inbound<'a>(
            &'a self,
            channel: &'a str,
            sender_id: &'a str,
            text: &'a str,
            thread_ref: Option<&'a Map<String, Value>>,
            source: Option<&'a str>,
        ) -> BoxFuture<'a, ()> {
            self.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(InboundCall {
                    channel: channel.to_string(),
                    sender_id: sender_id.to_string(),
                    text: text.to_string(),
                    thread_ref: thread_ref.cloned().unwrap_or_default(),
                    source: source.unwrap_or_default().to_string(),
                });
            self.count.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {})
        }
    }

    fn telegram(sink: &Arc<RecordingSink>) -> TelegramListener {
        TelegramListener::new(sink.clone(), None, Arc::new(|| Some("T".to_string())), "")
    }

    // Parity-exempt: listeners.py has no Python unit tests; the Telegram
    // parsing surface is covered here directly.
    #[tokio::test]
    async fn telegram_handle_update_records_chat_and_forwards() {
        let sink = Arc::new(RecordingSink::default());
        let listener = telegram(&sink);
        listener
            .handle_update(&serde_json::json!({
                "update_id": 10,
                "message": {
                    "message_id": 3,
                    "text": "yes go ahead",
                    "chat": {"id": 99, "first_name": "Ada"},
                    "from": {"id": 42, "username": "ada"},
                    "reply_to_message": {"message_id": 5},
                },
            }))
            .await;
        let calls = sink.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].channel, "telegram");
        assert_eq!(calls[0].sender_id, "42");
        assert_eq!(calls[0].text, "yes go ahead");
        assert_eq!(calls[0].source, "99");
        assert_eq!(
            calls[0].thread_ref.get("message_id"),
            Some(&serde_json::json!(5))
        );
        let chats = sink
            .chats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let chat = chats
            .get("telegram")
            .and_then(Value::as_object)
            .expect("chat");
        assert_eq!(chat.get("chat_title"), Some(&serde_json::json!("Ada")));
        assert_eq!(chat.get("sender_name"), Some(&serde_json::json!("ada")));
    }

    // Parity-exempt: listeners.py has no Python unit tests.
    #[tokio::test]
    async fn telegram_ignores_non_text_but_still_records_chat() {
        let sink = Arc::new(RecordingSink::default());
        let listener = telegram(&sink);
        listener
            .handle_update(&serde_json::json!({
                "message": {"chat": {"id": 99}, "from": {"id": 42}},
            }))
            .await;
        assert_eq!(sink.count(), 0);
        let chats = sink
            .chats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert!(chats.contains_key("telegram"));
    }

    #[derive(Default)]
    struct FakeSocket {
        acknowledged: Mutex<Vec<Value>>,
    }

    impl SocketConn for FakeSocket {
        fn read_message<'a>(&'a self) -> BoxFuture<'a, Result<Vec<u8>, String>> {
            Box::pin(async { Err("eof".to_string()) })
        }

        fn write_json(&self, value: Value) -> Result<(), String> {
            self.acknowledged
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(value);
            Ok(())
        }

        fn close(&self) -> Result<(), String> {
            Ok(())
        }
    }

    // Parity-exempt: listeners.py has no Python unit tests.
    #[tokio::test]
    async fn slack_acks_and_forwards_and_ignores_bot_echo() {
        let sink = Arc::new(RecordingSink::default());
        let listener = SlackSocketListener::new(
            sink.clone(),
            None,
            Arc::new(|| Some("xapp-1".to_string())),
            "",
            None,
        );
        let socket = FakeSocket::default();
        listener
            .handle_ws_message(
                Some(&socket),
                r#"{"envelope_id":"env-1","type":"events_api","payload":{"event":{"type":"message","user":"U1","channel":"C1","text":"go","ts":"100.1","thread_ts":"99.9"}}}"#,
            )
            .await;
        let acked = socket
            .acknowledged
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(acked, vec![serde_json::json!({"envelope_id": "env-1"})]);
        let calls = sink.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].channel, "slack");
        assert_eq!(calls[0].sender_id, "U1");
        assert_eq!(calls[0].text, "go");
        assert_eq!(calls[0].source, "C1");
        assert_eq!(
            calls[0].thread_ref.get("ts"),
            Some(&serde_json::json!("99.9"))
        );

        listener
            .handle_ws_message(
                Some(&socket),
                r#"{"type":"events_api","payload":{"event":{"type":"message","bot_id":"B1","text":"our own echo"}}}"#,
            )
            .await;
        assert_eq!(sink.count(), 1);
    }

    // Parity-exempt: listeners.py has no Python unit tests.
    #[tokio::test]
    async fn slack_open_socket_sends_app_token() {
        let sink = Arc::new(RecordingSink::default());
        let transport = FakeTransport::new(vec![FakeResponse::Body(
            r#"{"ok": true, "url": "wss://socket.example"}"#.to_string(),
        )]);
        let listener = SlackSocketListener::new(
            sink,
            Some(transport.clone()),
            Arc::new(|| Some("xapp-1".to_string())),
            "https://slack.test",
            None,
        );
        let url = listener
            .open_socket("xapp-1")
            .await
            .expect("open socket")
            .expect("url");
        assert_eq!(url, "wss://socket.example");
        let request = &transport.requests()[0];
        assert!(request.url.ends_with("/apps.connections.open"));
        assert!(
            request
                .headers
                .iter()
                .any(|(key, value)| key == "Authorization" && value == "Bearer xapp-1")
        );
    }

    struct VecStream {
        lines: Vec<String>,
        index: usize,
    }

    impl VecStream {
        fn new(lines: Vec<&str>) -> Self {
            Self {
                lines: lines.into_iter().map(str::to_string).collect(),
                index: 0,
            }
        }
    }

    impl SseStream for VecStream {
        fn next_line<'a>(&'a mut self) -> BoxFuture<'a, Result<Option<String>, String>> {
            let line = self.lines.get(self.index).cloned();
            self.index += 1;
            Box::pin(async move { Ok(line) })
        }
    }

    fn hive_listener(sink: Arc<RecordingSink>) -> HiveInboxListener {
        HiveInboxListener::new(sink, None, Arc::new(HiveStreamConfig::default))
    }

    // Parity-exempt: listeners.py has no Python unit tests; this covers the SSE
    // frame parser and the (ref:) envelope wrapping.
    #[tokio::test]
    async fn hive_consume_sse_dispatches_reply() {
        let sink = Arc::new(RecordingSink::default());
        let listener = hive_listener(sink.clone());
        let mut stream = VecStream::new(vec![
            ": ping",
            "",
            "event: reply",
            "data: {\"correlation_token\": \"tok\", \"text\": \"hello\", \"colony_id\": \"c1\"}",
            "",
            "event: other",
            "data: {\"correlation_token\": \"tok2\", \"text\": \"nope\"}",
            "",
        ]);
        listener.consume_sse(&mut stream).await.expect("consume");
        let calls = sink.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].channel, "hive");
        assert_eq!(calls[0].sender_id, "hive");
        assert_eq!(calls[0].source, "c1");
        assert_eq!(calls[0].text, format!("{} hello", format_ref("tok")));
    }

    // Parity-exempt: listeners.py has no Python unit tests.
    #[tokio::test]
    async fn hive_consume_sse_skips_malformed_and_empty() {
        let sink = Arc::new(RecordingSink::default());
        let listener = hive_listener(sink.clone());
        let mut stream = VecStream::new(vec![
            "event: reply",
            "data: not-json",
            "",
            "event: reply",
            "data: {\"correlation_token\": \"tok\"}",
            "",
        ]);
        listener.consume_sse(&mut stream).await.expect("consume");
        assert_eq!(sink.count(), 0);
    }

    #[tokio::test]
    async fn sse_flushes_final_frame_without_blank_line() {
        let sink = Arc::new(RecordingSink::default());
        let listener = hive_listener(sink.clone());
        let mut stream = VecStream::new(vec![
            "event: reply",
            "data: {\"correlation_token\":\"tok\",\"text\":\"hi\"}",
        ]);
        listener.consume_sse(&mut stream).await.expect("consume");
        assert_eq!(sink.count(), 1);
    }

    struct EmptySse;

    impl SseStream for EmptySse {
        fn next_line<'a>(&'a mut self) -> BoxFuture<'a, Result<Option<String>, String>> {
            Box::pin(async { Err("stream gone".to_string()) })
        }
    }

    #[tokio::test]
    async fn sse_transport_errors_propagate() {
        let sink = Arc::new(RecordingSink::default());
        let listener = hive_listener(sink);
        let mut stream = EmptySse;
        assert!(listener.consume_sse(&mut stream).await.is_err());
    }

    #[test]
    fn url_encoding_matches_query_expectations() {
        assert_eq!(url_encode("[\"message\"]"), "%5B%22message%22%5D");
        assert_eq!(url_encode("a b"), "a%20b");
        assert_eq!(url_encode("a-b_c.d~"), "a-b_c.d~");
    }
}
