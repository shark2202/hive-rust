//! Sentinel manager — outbound delivery, inbound routing, and resume.
//!
//! One process-global instance, started by the server and reachable from the
//! in-loop [`crate::escalation_source::EscalationSource`]. It drains escalation
//! payloads (enqueued non-blockingly from the loop), writes the on-disk record,
//! delivers the message via the [`Notifier`], runs the inbound listeners and
//! routes a reply back to the parked queen; it also answers "is a desktop UI
//! attached?" for the escalate gate.
//!
//! Disk is the source of truth: on [`Manager::start`] it rebuilds the
//! in-memory token index from open records so a reply after a restart still
//! resolves.
//!
//! Parity: `framework/sentinel/manager.py`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::classifier::BoxFuture;
use crate::clock::{Clock, SystemClock};
use crate::listeners::{
    HiveInboxListener, HiveStreamConfig, InboundSink, SlackSocketListener, SocketDialer,
    SseTransport, TelegramListener,
};
use crate::notifier::{
    CHANNEL_HIVE, CHANNEL_SLACK, CHANNEL_TELEGRAM, HttpNotifier, HttpTransport, NotifierResult,
};
use crate::pycompat::{py_str, py_str_or, py_truthy};
use crate::runtime_identity::RuntimeIdentity;
use crate::store::{EscalationRecord, STATUS_OPEN, Store};
use crate::token::{TokenManager, extract_token, strip_ref};
use crate::wiring::{AlertNotification, AlertSink};

/// The parked queen's event sink.
pub trait QueenNode: Send + Sync {
    /// Inject text into the queen as client input.
    fn inject_event<'a>(
        &'a self,
        content: &'a str,
        is_client_input: bool,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// The manager's view of a running session.
pub trait LiveSession: Send + Sync {
    /// Number of attached desktop SSE clients.
    fn sse_client_count(&self) -> usize;
    /// The queen node, when this session has one.
    fn queen_node(&self) -> Option<Arc<dyn QueenNode>>;
}

/// Resolves live sessions and cold-restores them.
pub trait SessionManager: Send + Sync {
    /// Look up a live session by id.
    fn get_live_session(&self, session_id: &str) -> Option<Arc<dyn LiveSession>>;
    /// Recreate a session from a previous one.
    fn create_session<'a>(
        &'a self,
        colony_id: &'a str,
        queen_resume_from: &'a str,
    ) -> BoxFuture<'a, Result<Option<Arc<dyn LiveSession>>, String>>;
}

/// Host-supplied cold-restore factory (preferred over
/// [`SessionManager::create_session`]).
pub type SessionRestorer = Arc<
    dyn Fn(String, String) -> BoxFuture<'static, Result<Option<Arc<dyn LiveSession>>, String>>
        + Send
        + Sync,
>;

/// Delivers one escalation message.
pub trait Notifier: Send + Sync {
    /// Send `text` to `channel`, optionally threaded under `thread_ref`.
    fn send<'a>(
        &'a self,
        channel: &'a str,
        target: &'a Map<String, Value>,
        text: &'a str,
        thread_ref: Option<&'a Map<String, Value>>,
        meta: Option<&'a Map<String, Value>>,
    ) -> BoxFuture<'a, NotifierResult>;
}

/// Reports which inbound channels are configured.
pub trait ChannelTokenProvider: Send + Sync {
    /// Telegram bot token.
    fn telegram_token(&self) -> Option<String>;
    /// Slack Socket Mode app-level token.
    fn slack_app_token(&self) -> Option<String>;
    /// Whether the runtime is signed in (Hive Inbox).
    fn hive_connected(&self) -> bool;
    /// hive-backend base URL (used by the Hive listener).
    fn hive_backend_base(&self) -> Option<String> {
        None
    }
    /// Account cloud JWT (used by the Hive listener).
    fn hive_jwt(&self) -> Option<String> {
        None
    }
}

/// Closes a stale Hive Inbox escalation out of band.
pub trait HiveSessionResolver: Send + Sync {
    /// Resolve `session_id` with `resolved_by`.
    fn resolve_hive_session<'a>(
        &'a self,
        session_id: &'a str,
        resolved_by: &'a str,
    ) -> BoxFuture<'a, bool>;
}

/// One long-lived inbound subscription.
pub trait Listener: Send + Sync {
    /// Run until the task is aborted.
    fn run(self: Arc<Self>) -> BoxFuture<'static, ()>;
}

/// Builds an inbound listener by channel name.
pub type ListenerFactory =
    Arc<dyn Fn(&str, Arc<Manager>) -> Option<Arc<dyn Listener>> + Send + Sync>;

/// Configures a [`Manager`]. Zero values get production defaults.
pub struct ManagerOptions {
    /// The store.
    pub store: Arc<Store>,
    /// Correlation tokens.
    pub tokens: Arc<TokenManager>,
    /// Runtime identity (Hive Inbox routing).
    pub runtime: Option<Arc<RuntimeIdentity>>,
    /// Notifier.
    pub notifier: Option<Arc<dyn Notifier>>,
    /// Session lookup / cold restore.
    pub sessions: Option<Arc<dyn SessionManager>>,
    /// Host cold-restore factory.
    pub session_restorer: Option<SessionRestorer>,
    /// Clock.
    pub clock: Option<Arc<dyn Clock>>,
    /// Hive Inbox out-of-band resolver.
    pub hive_resolver: Option<Arc<dyn HiveSessionResolver>>,
    /// Channel token provider (listener gating).
    pub token_provider: Option<Arc<dyn ChannelTokenProvider>>,
    /// Listener factory (tests inject fakes).
    pub listener_factory: Option<ListenerFactory>,
    /// Optional EventBus/Tracker alert sink.
    pub alert_sink: Option<Arc<dyn AlertSink>>,
    /// HTTP transport for the default listeners.
    pub transport: Option<Arc<dyn HttpTransport>>,
    /// SSE transport for the Hive Inbox listener.
    pub sse_transport: Option<Arc<dyn SseTransport>>,
    /// Socket dialer for Slack Socket Mode.
    pub dialer: Option<Arc<dyn SocketDialer>>,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        let store = Arc::new(Store::new(
            crate::store::global_home(),
            Arc::new(SystemClock),
        ));
        Self {
            store,
            tokens: TokenManager::global(),
            runtime: None,
            notifier: None,
            sessions: None,
            session_restorer: None,
            clock: None,
            hive_resolver: None,
            token_provider: None,
            listener_factory: None,
            alert_sink: None,
            transport: None,
            sse_transport: None,
            dialer: None,
        }
    }
}

#[derive(Clone, Debug)]
struct TokenRef {
    colony_id: String,
    escalation_id: String,
}

struct ListenerEntry {
    handle: tokio::task::JoinHandle<()>,
}

/// Sentinel's process-global orchestrator.
pub struct Manager {
    store: Arc<Store>,
    tokens: Arc<TokenManager>,
    runtime: Arc<RuntimeIdentity>,
    notifier: Arc<dyn Notifier>,
    sessions: Option<Arc<dyn SessionManager>>,
    session_restorer: RwLock<Option<SessionRestorer>>,
    hive_resolver: Option<Arc<dyn HiveSessionResolver>>,
    clock: Arc<dyn Clock>,
    token_provider: Option<Arc<dyn ChannelTokenProvider>>,
    listener_factory: Option<ListenerFactory>,
    alert_sink: Option<Arc<dyn AlertSink>>,
    transport: Option<Arc<dyn HttpTransport>>,
    sse_transport: Option<Arc<dyn SseTransport>>,
    dialer: Option<Arc<dyn SocketDialer>>,
    queue: Mutex<VecDeque<Map<String, Value>>>,
    wake: tokio::sync::Notify,
    by_token: Mutex<HashMap<String, TokenRef>>,
    listeners: Mutex<HashMap<String, ListenerEntry>>,
    refresh_mu: Mutex<()>,
    recent_chats: Mutex<HashMap<String, Map<String, Value>>>,
    running: AtomicBool,
}

impl fmt::Debug for Manager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Manager")
            .field("store", &self.store)
            .field("running", &self.running.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Manager {
    /// Build a manager with production defaults.
    pub fn new(options: ManagerOptions) -> Self {
        let store = options.store;
        let runtime = options
            .runtime
            .unwrap_or_else(|| Arc::new(RuntimeIdentity::new(store.home())));
        let notifier = options.notifier.unwrap_or_else(|| {
            Arc::new(HttpNotifier::new(options.transport.clone())) as Arc<dyn Notifier>
        });
        Self {
            store,
            tokens: options.tokens,
            runtime,
            notifier,
            sessions: options.sessions,
            session_restorer: RwLock::new(options.session_restorer),
            hive_resolver: options.hive_resolver,
            clock: options.clock.unwrap_or_else(|| Arc::new(SystemClock)),
            token_provider: options.token_provider,
            listener_factory: options.listener_factory,
            alert_sink: options.alert_sink,
            transport: options.transport,
            sse_transport: options.sse_transport,
            dialer: options.dialer,
            queue: Mutex::new(VecDeque::new()),
            wake: tokio::sync::Notify::new(),
            by_token: Mutex::new(HashMap::new()),
            listeners: Mutex::new(HashMap::new()),
            refresh_mu: Mutex::new(()),
            recent_chats: Mutex::new(HashMap::new()),
            running: AtomicBool::new(false),
        }
    }

    /// The store (tests / routes).
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    // ----- lifecycle ------------------------------------------------------

    /// Rebuild the token index from disk, start the delivery drain and start
    /// whichever inbound listeners already have a token. Returns the drain
    /// task handle.
    pub fn start(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        self.running.store(true, Ordering::SeqCst);
        self.rebuild_token_index();
        eprintln!(
            "[sentinel] manager starting ({} open escalations)",
            self.by_token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
        );
        let this = Arc::clone(self);
        let handle = tokio::spawn(async move { this.run_loop().await });
        self.refresh_listeners();
        handle
    }

    /// Cancel the drain and every listener and wait for them to exit.
    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.wake.notify_waiters();
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let mut listeners = self
                .listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            listeners.drain().map(|(_, entry)| entry.handle).collect()
        };
        for handle in handles {
            handle.abort();
            let _ = handle.await;
        }
    }

    async fn run_loop(&self) {
        loop {
            while let Some(payload) = self.dequeue() {
                self.handle_escalation(payload).await;
            }
            if !self.running.load(Ordering::SeqCst) {
                return;
            }
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }

    fn dequeue(&self) -> Option<Map<String, Value>> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
    }

    /// Rebuild the in-memory token index from every open record.
    pub fn rebuild_token_index(&self) {
        let mut index = self
            .by_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        index.clear();
        for record in self.store.list_all_open() {
            if !record.correlation_token.is_empty() {
                index.insert(
                    record.correlation_token,
                    TokenRef {
                        colony_id: record.colony_id,
                        escalation_id: record.escalation_id,
                    },
                );
            }
        }
    }

    /// (Re)start inbound listeners for channels that now have a token.
    /// Idempotent — a listener already running for a channel is left alone.
    pub fn refresh_listeners(self: &Arc<Self>) {
        let _refresh = self
            .refresh_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        let Some(provider) = self.token_provider.clone() else {
            return;
        };
        let factory = self
            .listener_factory
            .clone()
            .unwrap_or_else(|| Arc::new(default_listener_factory));
        let channels = [
            ("telegram", provider.telegram_token().is_some()),
            ("slack", provider.slack_app_token().is_some()),
            ("hive", provider.hive_connected()),
        ];
        let mut to_start: Vec<&str> = Vec::new();
        {
            let mut listeners = self
                .listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (name, has_token) in channels {
                if !has_token {
                    continue;
                }
                if let Some(entry) = listeners.get(name) {
                    if !entry.handle.is_finished() {
                        continue;
                    }
                    listeners.remove(name);
                }
                to_start.push(name);
            }
        }
        for name in to_start {
            let Some(listener) = factory(name, Arc::clone(self)) else {
                continue;
            };
            let handle = tokio::spawn(listener.run());
            self.listeners
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(name.to_string(), ListenerEntry { handle });
            eprintln!("[sentinel] {name} listener started");
        }
    }

    /// Whether an inbound listener for `channel` is currently running.
    pub fn is_listening(&self, channel: &str) -> bool {
        self.listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(channel)
            .is_some_and(|entry| !entry.handle.is_finished())
    }

    /// Stash the latest inbound chat seen on `channel`, stamped with the
    /// injectable clock.
    pub fn record_recent_chat(&self, channel: &str, mut info: Map<String, Value>) {
        info.insert(
            "at".to_string(),
            Value::from(epoch_seconds(self.clock.now())),
        );
        self.recent_chats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(channel.to_string(), info);
    }

    /// The most recent inbound chat on `channel`, or `None` when there is none
    /// within `max_age_seconds` (default one hour).
    pub fn recent_chat(
        &self,
        channel: &str,
        max_age_seconds: Option<f64>,
    ) -> Option<Map<String, Value>> {
        let max_age = max_age_seconds.unwrap_or(3600.0);
        let record = self
            .recent_chats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(channel)
            .cloned()?;
        let at = record.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        if max_age > 0.0 && epoch_seconds(self.clock.now()) - at > max_age {
            return None;
        }
        Some(record)
    }

    // ----- in-loop hooks --------------------------------------------------

    /// Non-blocking hand-off from the EscalationSource. The queue is unbounded,
    /// matching Python's default `asyncio.Queue`.
    pub fn enqueue_escalation(&self, payload: Map<String, Value>) -> bool {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(payload);
        self.wake.notify_one();
        true
    }

    /// Whether any desktop client is subscribed to `session_id`.
    pub fn has_attached_ui(&self, session_id: &str) -> bool {
        self.get_live_session(session_id)
            .is_some_and(|session| session.sse_client_count() > 0)
    }

    /// A reply arrived in-app — close any open escalation for this session, on
    /// the runtime side AND (cross-channel) the backend Hive Inbox row.
    pub async fn on_local_resume(&self, session_id: &str) {
        let mut had_hive = false;
        for record in self.store.list_all_open() {
            if record.session_id != session_id {
                continue;
            }
            if record.channel == CHANNEL_HIVE {
                had_hive = true;
            }
            self.store
                .resolve_escalation(&record.colony_id, &record.escalation_id, Some("local"));
            self.by_token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&record.correlation_token);
        }
        if !had_hive {
            return;
        }
        if let Some(resolver) = &self.hive_resolver {
            resolver.resolve_hive_session(session_id, "local").await;
        }
    }

    // ----- outbound delivery ----------------------------------------------

    /// Persist the record, index its token, and deliver the message.
    pub async fn handle_escalation(&self, payload: Map<String, Value>) {
        let channel = payload
            .get("channel")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let target = payload
            .get("target")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if channel.is_empty() || target.is_empty() {
            eprintln!(
                "[sentinel] escalation has no channel/target; dropping (colony={})",
                py_str_or(payload.get("colony_id"), "")
            );
            return;
        }
        let colony_id = py_str_or(payload.get("colony_id"), "");
        let session_id = py_str_or(payload.get("session_id"), "");
        if colony_id.is_empty() || session_id.is_empty() {
            eprintln!("[sentinel] escalation missing colony/session id; dropping");
            return;
        }
        let thread = payload
            .get("thread")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let send_under = Self::thread_ref_for(&channel, &thread);

        let mut meta = None;
        let text = if channel == CHANNEL_HIVE {
            let text = payload
                .get("question_text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or("(the queen stalled with no message)")
                .to_string();
            let kind = payload
                .get("kind")
                .filter(|value| !value.is_null())
                .map_or_else(String::new, py_str);
            let kind = if kind.is_empty() {
                "blocker".to_string()
            } else {
                kind
            };
            let mut map = Map::new();
            map.insert("runtime_id".to_string(), Value::String(self.runtime.id()));
            map.insert(
                "runtime_kind".to_string(),
                Value::String(self.runtime.kind().as_str().to_string()),
            );
            map.insert(
                "session_id".to_string(),
                payload.get("session_id").cloned().unwrap_or(Value::Null),
            );
            map.insert(
                "colony_id".to_string(),
                payload.get("colony_id").cloned().unwrap_or(Value::Null),
            );
            map.insert("kind".to_string(), Value::String(kind));
            map.insert(
                "title".to_string(),
                Value::String(Self::hive_title(&payload)),
            );
            map.insert(
                "correlation_token".to_string(),
                payload
                    .get("correlation_token")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            map.insert("deep_link".to_string(), Value::Null);
            meta = Some(map);
            text
        } else {
            Self::format_message(&payload)
        };

        let result = self
            .notifier
            .send(&channel, &target, &text, send_under.as_ref(), meta.as_ref())
            .await;

        let anchor = if result.ok {
            Self::reply_anchor(&channel, result.message_id.as_deref())
        } else {
            Map::new()
        };
        let mut record = EscalationRecord::new(
            py_str_or(payload.get("escalation_id"), ""),
            &colony_id,
            &session_id,
            py_str_or(payload.get("correlation_token"), ""),
            py_str_or(payload.get("park_reason"), ""),
            py_str_or(payload.get("question_text"), ""),
            &channel,
        );
        record.thread_ref = anchor.clone();

        // One open Sentinel item per session: the latest report supersedes any
        // prior open one (e.g. stale progress), so the inbox is a live status
        // rather than a pile of "open" rows.
        for previous in self.store.list_open(&colony_id) {
            if previous.session_id == record.session_id
                && previous.escalation_id != record.escalation_id
            {
                self.store.resolve_escalation(
                    &previous.colony_id,
                    &previous.escalation_id,
                    Some("superseded"),
                );
                self.by_token
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&previous.correlation_token);
            }
        }
        if let Err(error) = self.store.write_escalation(&mut record) {
            eprintln!(
                "[sentinel] could not persist escalation {}: {error}",
                record.escalation_id
            );
        }
        self.by_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                record.correlation_token.clone(),
                TokenRef {
                    colony_id: record.colony_id.clone(),
                    escalation_id: record.escalation_id.clone(),
                },
            );

        if !result.ok {
            eprintln!(
                "[sentinel] message not delivered (colony={colony_id}): {}",
                result.error.as_deref().unwrap_or("unknown error")
            );
            return;
        }
        // First escalation for this colony becomes the thread root for grouping.
        if thread.is_empty() && !anchor.is_empty() {
            let _ = self.store.update_notifications_thread(&colony_id, anchor);
        }
        if let Some(sink) = &self.alert_sink {
            let alert = AlertNotification {
                escalation_id: record.escalation_id.clone(),
                colony_id: record.colony_id.clone(),
                session_id: record.session_id.clone(),
                correlation_token: record.correlation_token.clone(),
                kind: py_str_or(payload.get("kind"), "blocker"),
                question_text: record.question_text.clone(),
                channel: record.channel.clone(),
                status: record.status.clone(),
                created_at: record.created_at.clone(),
            };
            if let Err(error) = sink.record(alert).await {
                eprintln!("[sentinel] alert sink failed: {error}");
            }
        }
    }

    /// The one-blob message Telegram/Slack receive. The `(ref:)` token is
    /// intentionally not shown: replies are matched by thread plus the
    /// single-open-per-colony invariant.
    pub fn format_message(payload: &Map<String, Value>) -> String {
        let colony = py_str_or(payload.get("colony_id"), "");
        let detail = payload
            .get("question_text")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map_or_else(|| "(no detail)".to_string(), to_mrkdwn);
        match payload.get("kind").and_then(Value::as_str) {
            Some("done") => format!(
                "✅ Your colony \"{colony}\" finished.\n\n{detail}\n\nReply to send it back out, or ignore."
            ),
            Some("progress") => format!(
                "🐝 Your colony \"{colony}\" — progress update:\n\n{detail}\n\nReply to redirect it, or ignore to let it keep going."
            ),
            Some("heartbeat") => format!(
                "🐝 Your colony \"{colony}\" is still working.\n\nIt's been running on its own for a while — latest checkpoint:\n\n{detail}\n\nReply to redirect it, or ignore to let it keep going."
            ),
            _ => format!(
                "🐝 Your colony \"{colony}\" needs you.\n\n{detail}\n\nReply to this message to answer and resume the colony."
            ),
        }
    }

    /// Short headline for the Hive Inbox row (body carries the detail).
    pub fn hive_title(payload: &Map<String, Value>) -> String {
        let colony = py_str_or(payload.get("colony_id"), "");
        match payload.get("kind").and_then(Value::as_str) {
            Some("done") => format!("Colony \"{colony}\" finished"),
            Some("progress") => format!("Colony \"{colony}\" — progress"),
            Some("heartbeat") => format!("Colony \"{colony}\" is still working"),
            _ => format!("Colony \"{colony}\" needs you"),
        }
    }

    /// How to post UNDER the colony's existing thread root, or `None`.
    pub fn thread_ref_for(
        channel: &str,
        thread: &Map<String, Value>,
    ) -> Option<Map<String, Value>> {
        if channel == CHANNEL_TELEGRAM
            && let Some(value) = thread.get("message_id").filter(|value| py_truthy(value))
        {
            let mut anchor = Map::new();
            anchor.insert("message_id".to_string(), value.clone());
            return Some(anchor);
        }
        if channel == CHANNEL_SLACK
            && let Some(value) = thread.get("ts").filter(|value| py_truthy(value))
        {
            let mut anchor = Map::new();
            anchor.insert("ts".to_string(), value.clone());
            return Some(anchor);
        }
        None
    }

    /// The anchor stored so a reply threads/matches back.
    pub fn reply_anchor(channel: &str, message_id: Option<&str>) -> Map<String, Value> {
        let Some(message_id) = message_id.filter(|value| !value.is_empty()) else {
            return Map::new();
        };
        let mut anchor = Map::new();
        match channel {
            CHANNEL_TELEGRAM => {
                // Python `str(message_id).isdigit()`: ASCII digits only, so a
                // leading '+' or a non-digit keeps the string form.
                let digits_only = message_id.bytes().all(|byte| byte.is_ascii_digit());
                let value = if digits_only {
                    message_id
                        .parse::<i64>()
                        .map(Value::from)
                        .unwrap_or_else(|_| Value::String(message_id.to_string()))
                } else {
                    Value::String(message_id.to_string())
                };
                anchor.insert("message_id".to_string(), value);
            }
            CHANNEL_HIVE => {
                // Hive replies resolve by correlation token, not a thread anchor.
            }
            _ => {
                anchor.insert("ts".to_string(), Value::String(message_id.to_string()));
            }
        }
        anchor
    }

    // ----- inbound routing + resume ---------------------------------------

    /// Route one inbound reply to its escalation and resume the queen.
    pub async fn on_inbound(
        &self,
        channel: &str,
        sender_id: &str,
        text: &str,
        thread_ref: Option<&Map<String, Value>>,
        _source: Option<&str>,
    ) {
        let Some(record) = self.resolve_record(channel, Some(text), thread_ref) else {
            return;
        };
        if record.status != STATUS_OPEN {
            return;
        }
        let config = self.store.load_notifications_config(&record.colony_id);
        if !config.allowlist.is_empty()
            && !config.allowlist.iter().any(|sender| sender == sender_id)
        {
            eprintln!(
                "[sentinel] reply from unauthorized sender {sender_id} (colony={})",
                record.colony_id
            );
            return;
        }
        let reply = strip_ref(Some(text));
        if self.resume(&record, &reply).await {
            self.store.resolve_escalation(
                &record.colony_id,
                &record.escalation_id,
                Some(sender_id),
            );
            self.by_token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&record.correlation_token);
            eprintln!("[sentinel] resumed colony={} from reply", record.colony_id);
        }
    }

    /// Find the escalation a reply belongs to: primary the `(ref: …)` token,
    /// fallback a unique open escalation on the channel.
    pub fn resolve_record(
        &self,
        channel: &str,
        text: Option<&str>,
        thread_ref: Option<&Map<String, Value>>,
    ) -> Option<EscalationRecord> {
        if let Some(token) = extract_token(text) {
            let found = self
                .by_token
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&token)
                .cloned();
            if let Some(reference) = found
                && let Some(record) = self
                    .store
                    .load_escalation(&reference.colony_id, &reference.escalation_id)
                && self
                    .tokens
                    .verify_token(Some(&token), &record.escalation_id)
            {
                return Some(record);
            }
        }
        let candidates: Vec<EscalationRecord> = self
            .store
            .list_all_open()
            .into_iter()
            .filter(|record| record.channel == channel)
            .collect();
        if candidates.len() == 1 {
            return candidates.into_iter().next();
        }
        if let Some(thread_ref) = thread_ref {
            let matched: Vec<EscalationRecord> = candidates
                .into_iter()
                .filter(|record| Self::thread_matches(record, thread_ref))
                .collect();
            if matched.len() == 1 {
                return matched.into_iter().next();
            }
        }
        None
    }

    /// Whether a thread reference points at a record anchor.
    pub fn thread_matches(record: &EscalationRecord, thread_ref: &Map<String, Value>) -> bool {
        let anchor = &record.thread_ref;
        if let Some(wanted) = thread_ref.get("message_id")
            && let Some(held) = anchor.get("message_id")
        {
            return py_str(wanted) == py_str(held);
        }
        if let Some(wanted) = thread_ref.get("ts")
            && let Some(held) = anchor.get("ts")
        {
            return py_str(wanted) == py_str(held);
        }
        false
    }

    /// Inject the reply into the live queen, cold-restoring if needed.
    pub async fn resume(&self, record: &EscalationRecord, reply: &str) -> bool {
        let mut session = self.get_live_session(&record.session_id);
        if session.is_none() {
            session = self.cold_restore(record).await;
        }
        let Some(session) = session else {
            eprintln!(
                "[sentinel] could not reach session {} to resume",
                record.session_id
            );
            return false;
        };
        let Some(node) = session.queen_node() else {
            eprintln!("[sentinel] no queen node for session {}", record.session_id);
            return false;
        };
        match node.inject_event(reply, true).await {
            Ok(()) => true,
            Err(error) => {
                eprintln!(
                    "[sentinel] inject_event failed for session {}: {error}",
                    record.session_id
                );
                false
            }
        }
    }

    /// Install the host's cold-restore factory.
    pub fn set_session_restorer(&self, restore: Option<SessionRestorer>) {
        *self
            .session_restorer
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = restore;
    }

    /// Recreate a session from a previous one.
    pub async fn cold_restore(&self, record: &EscalationRecord) -> Option<Arc<dyn LiveSession>> {
        let restorer = self
            .session_restorer
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(restore) = restorer {
            return match restore(record.colony_id.clone(), record.session_id.clone()).await {
                Ok(session) => session,
                Err(error) => {
                    eprintln!(
                        "[sentinel] cold-restore failed for {}: {error}",
                        record.session_id
                    );
                    None
                }
            };
        }
        let Some(sessions) = &self.sessions else {
            return None;
        };
        match sessions
            .create_session(&record.colony_id, &record.session_id)
            .await
        {
            Ok(session) => session,
            Err(error) => {
                eprintln!(
                    "[sentinel] cold-restore failed for {}: {error}",
                    record.session_id
                );
                None
            }
        }
    }

    fn get_live_session(&self, session_id: &str) -> Option<Arc<dyn LiveSession>> {
        self.sessions
            .as_ref()
            .and_then(|sessions| sessions.get_live_session(session_id))
    }
}

fn epoch_seconds(timestamp: chrono::DateTime<chrono::Utc>) -> f64 {
    timestamp.timestamp_millis() as f64 / 1000.0
}

fn bold_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| regex::Regex::new(r"(?s)\*\*(.+?)\*\*").expect("INFALLIBLE: static regex"))
}

/// Markdown `**bold**` → Slack/Telegram mrkdwn `*bold*`.
pub fn to_mrkdwn(text: &str) -> String {
    bold_pattern().replace_all(text, "*$1*").to_string()
}

/// Build the production inbound listeners.
pub fn default_listener_factory(name: &str, manager: Arc<Manager>) -> Option<Arc<dyn Listener>> {
    let provider = manager.token_provider.clone()?;
    match name {
        "telegram" => {
            let tokens = Arc::clone(&provider);
            Some(Arc::new(TelegramListener::new(
                manager.clone(),
                manager.transport.clone(),
                Arc::new(move || tokens.telegram_token()),
                "",
            )))
        }
        "slack" => {
            let tokens = Arc::clone(&provider);
            Some(Arc::new(SlackSocketListener::new(
                manager.clone(),
                manager.transport.clone(),
                Arc::new(move || tokens.slack_app_token()),
                "",
                manager.dialer.clone(),
            )))
        }
        "hive" => {
            let runtime = Arc::clone(&manager.runtime);
            let provider = Arc::clone(&provider);
            Some(Arc::new(HiveInboxListener::new(
                manager.clone(),
                manager.sse_transport.clone(),
                Arc::new(move || HiveStreamConfig {
                    base_url: provider.hive_backend_base().unwrap_or_default(),
                    jwt: provider.hive_jwt().unwrap_or_default(),
                    runtime_id: runtime.id(),
                    runtime_kind: runtime.kind().as_str().to_string(),
                }),
            )))
        }
        _ => None,
    }
}

impl InboundSink for Manager {
    fn record_recent_chat(&self, channel: &str, info: Map<String, Value>) {
        Manager::record_recent_chat(self, channel, info);
    }

    fn on_inbound<'a>(
        &'a self,
        channel: &'a str,
        sender_id: &'a str,
        text: &'a str,
        thread_ref: Option<&'a Map<String, Value>>,
        source: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            Manager::on_inbound(self, channel, sender_id, text, thread_ref, source).await;
        })
    }
}

static MANAGER: OnceLock<RwLock<Option<Arc<Manager>>>> = OnceLock::new();

fn manager_cell() -> &'static RwLock<Option<Arc<Manager>>> {
    MANAGER.get_or_init(|| RwLock::new(None))
}

/// The process-global manager, or `None`.
pub fn get_sentinel_manager() -> Option<Arc<Manager>> {
    manager_cell()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Install (or clear) the process-global manager.
pub fn set_sentinel_manager(manager: Option<Arc<Manager>>) {
    *manager_cell()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = manager;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::store::test_support::manual_store;
    use crate::store::{NotificationsConfig, STATUS_OPEN, STATUS_RESOLVED};
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    #[derive(Clone, Debug)]
    struct SendCall {
        channel: String,
        target: Map<String, Value>,
        text: String,
        thread_ref: Option<Map<String, Value>>,
        meta: Option<Map<String, Value>>,
    }

    struct FakeNotifier {
        result: NotifierResult,
        sends: Mutex<Vec<SendCall>>,
    }

    impl FakeNotifier {
        fn new(result: NotifierResult) -> Arc<Self> {
            Arc::new(Self {
                result,
                sends: Mutex::new(Vec::new()),
            })
        }

        fn sends(&self) -> Vec<SendCall> {
            self.sends
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl Notifier for FakeNotifier {
        fn send<'a>(
            &'a self,
            channel: &'a str,
            target: &'a Map<String, Value>,
            text: &'a str,
            thread_ref: Option<&'a Map<String, Value>>,
            meta: Option<&'a Map<String, Value>>,
        ) -> BoxFuture<'a, NotifierResult> {
            self.sends
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(SendCall {
                    channel: channel.to_string(),
                    target: target.clone(),
                    text: text.to_string(),
                    thread_ref: thread_ref.cloned(),
                    meta: meta.cloned(),
                });
            let result = self.result.clone();
            Box::pin(async move { result })
        }
    }

    struct FakeNode {
        injected: Mutex<Vec<(String, bool)>>,
        error: Option<String>,
    }

    impl FakeNode {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                injected: Mutex::new(Vec::new()),
                error: None,
            })
        }

        fn failing() -> Arc<Self> {
            Arc::new(Self {
                injected: Mutex::new(Vec::new()),
                error: Some("loop gone".to_string()),
            })
        }

        fn injected(&self) -> Vec<(String, bool)> {
            self.injected
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl QueenNode for FakeNode {
        fn inject_event<'a>(
            &'a self,
            content: &'a str,
            is_client_input: bool,
        ) -> BoxFuture<'a, Result<(), String>> {
            let error = self.error.clone();
            let content = content.to_string();
            Box::pin(async move {
                if let Some(error) = error {
                    return Err(error);
                }
                self.injected
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push((content, is_client_input));
                Ok(())
            })
        }
    }

    struct FakeSession {
        node: Option<Arc<dyn QueenNode>>,
        sse: usize,
    }

    impl FakeSession {
        fn new(node: Option<Arc<dyn QueenNode>>, sse: usize) -> Arc<Self> {
            Arc::new(Self { node, sse })
        }
    }

    impl LiveSession for FakeSession {
        fn sse_client_count(&self) -> usize {
            self.sse
        }

        fn queen_node(&self) -> Option<Arc<dyn QueenNode>> {
            self.node.clone()
        }
    }

    #[derive(Default)]
    struct FakeSessions {
        sessions: Mutex<HashMap<String, Arc<dyn LiveSession>>>,
        created: Mutex<Vec<(String, String)>>,
        create_error: Option<String>,
    }

    impl FakeSessions {
        fn with(entries: Vec<(&str, Arc<dyn LiveSession>)>) -> Arc<Self> {
            let manager = Arc::new(Self::default());
            for (session_id, session) in entries {
                manager
                    .sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(session_id.to_string(), session);
            }
            manager
        }

        fn created(&self) -> Vec<(String, String)> {
            self.created
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl SessionManager for FakeSessions {
        fn get_live_session(&self, session_id: &str) -> Option<Arc<dyn LiveSession>> {
            self.sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(session_id)
                .cloned()
        }

        fn create_session<'a>(
            &'a self,
            colony_id: &'a str,
            queen_resume_from: &'a str,
        ) -> BoxFuture<'a, Result<Option<Arc<dyn LiveSession>>, String>> {
            self.created
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((colony_id.to_string(), queen_resume_from.to_string()));
            let error = self.create_error.clone();
            Box::pin(async move {
                if let Some(error) = error {
                    Err(error)
                } else {
                    Ok(None)
                }
            })
        }
    }

    struct TestManager {
        _dir: tempfile::TempDir,
        manager: Arc<Manager>,
        store: Arc<Store>,
        notifier: Arc<FakeNotifier>,
        clock: Arc<ManualClock>,
        tokens: Arc<TokenManager>,
    }

    fn test_manager(
        store: Arc<Store>,
        dir: tempfile::TempDir,
        notifier: Arc<FakeNotifier>,
        sessions: Option<Arc<dyn SessionManager>>,
    ) -> TestManager {
        let tokens = Arc::new(TokenManager::new(store.home()));
        tokens.set_secret(vec![0u8; 32]);
        let clock = Arc::new(ManualClock::new(
            Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
                .single()
                .expect("valid"),
        ));
        let manager = Arc::new(Manager::new(ManagerOptions {
            store: Arc::clone(&store),
            tokens: Arc::clone(&tokens),
            sessions,
            notifier: Some(notifier.clone() as Arc<dyn Notifier>),
            clock: Some(clock.clone()),
            ..ManagerOptions::default()
        }));
        TestManager {
            _dir: dir,
            manager,
            store,
            notifier,
            clock,
            tokens,
        }
    }

    fn write_allowlist(store: &Store, colony: &str, allowlist: &[&str]) {
        let dir = store.home().colonies_dir().join(colony);
        std::fs::create_dir_all(&dir).expect("colony");
        let values: Vec<Value> = allowlist
            .iter()
            .map(|value| Value::String((*value).to_string()))
            .collect();
        std::fs::write(
            dir.join("notifications.json"),
            serde_json::to_vec(&json!({
                "sentinel_enabled": true,
                "channel": "telegram",
                "target": {"chat_id": "9"},
                "allowlist": values,
            }))
            .expect("json"),
        )
        .expect("write");
    }

    fn open_record(
        store: &Store,
        tokens: &TokenManager,
        colony: &str,
        escalation: &str,
        session: &str,
    ) -> EscalationRecord {
        let mut record = EscalationRecord::new(
            escalation,
            colony,
            session,
            tokens.make_token(escalation),
            "ask_user",
            "continue?",
            "telegram",
        );
        record.thread_ref.insert("message_id".to_string(), json!(5));
        record.created_at = "2026-01-02T03:04:05+00:00".to_string();
        store.write_escalation(&mut record).expect("write record");
        record
    }

    fn seed_token(manager: &Manager, record: &EscalationRecord) {
        manager
            .by_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                record.correlation_token.clone(),
                TokenRef {
                    colony_id: record.colony_id.clone(),
                    escalation_id: record.escalation_id.clone(),
                },
            );
    }

    // Parity: test_sentinel_manager.py::test_authorized_reply_resumes_and_resolves
    #[tokio::test]
    async fn authorized_reply_resumes_and_resolves() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        write_allowlist(&store, "c1", &["42"]);
        let notifications: NotificationsConfig = store.load_notifications_config("c1");
        assert_eq!(notifications.allowlist, vec!["42".to_string()]);
        let node = FakeNode::new();
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![(
                "s1",
                FakeSession::new(Some(node.clone()), 0),
            )])),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        seed_token(&harness.manager, &record);

        let text = format!(
            "yes go ahead {}",
            crate::token::format_ref(&record.correlation_token)
        );
        harness
            .manager
            .on_inbound("telegram", "42", &text, Some(&record.thread_ref), None)
            .await;

        assert_eq!(node.injected(), vec![("yes go ahead".to_string(), true)]);
        let loaded = store.load_escalation("c1", "esc_1").expect("load");
        assert_eq!(loaded.status, STATUS_RESOLVED);
    }

    // Parity: test_sentinel_manager.py::test_unauthorized_sender_ignored
    #[tokio::test]
    async fn unauthorized_sender_ignored() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        write_allowlist(&store, "c1", &["42"]);
        let node = FakeNode::new();
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![(
                "s1",
                FakeSession::new(Some(node.clone()), 0),
            )])),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        seed_token(&harness.manager, &record);
        harness
            .manager
            .on_inbound(
                "telegram",
                "999",
                &format!("hi {}", crate::token::format_ref(&record.correlation_token)),
                Some(&record.thread_ref),
                None,
            )
            .await;
        assert!(node.injected().is_empty());
        assert_eq!(
            store.load_escalation("c1", "esc_1").expect("load").status,
            STATUS_OPEN
        );
    }

    // Parity: test_sentinel_manager.py::test_ambiguous_reply_without_token_ignored
    #[tokio::test]
    async fn ambiguous_reply_without_token_ignored() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let node = FakeNode::new();
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![
                ("s1", FakeSession::new(Some(node.clone()), 0)),
                ("s2", FakeSession::new(Some(node.clone()), 0)),
            ])),
        );
        open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        open_record(&store, &harness.tokens, "c2", "esc_2", "s2");
        harness
            .manager
            .on_inbound("telegram", "42", "just continue", None, None)
            .await;
        assert!(node.injected().is_empty());
    }

    // Parity: test_sentinel_manager.py::test_fallback_single_open_resolves
    #[tokio::test]
    async fn fallback_single_open_resolves() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let node = FakeNode::new();
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![(
                "s1",
                FakeSession::new(Some(node.clone()), 0),
            )])),
        );
        open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        harness
            .manager
            .on_inbound("telegram", "42", "go", None, None)
            .await;
        assert_eq!(node.injected(), vec![("go".to_string(), true)]);
    }

    // Parity: test_sentinel_manager.py::test_resolved_record_not_reprocessed
    #[tokio::test]
    async fn resolved_record_not_reprocessed() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let node = FakeNode::new();
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![(
                "s1",
                FakeSession::new(Some(node.clone()), 0),
            )])),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        store.resolve_escalation("c1", "esc_1", None);
        seed_token(&harness.manager, &record);
        harness
            .manager
            .on_inbound(
                "telegram",
                "42",
                &format!("go {}", crate::token::format_ref(&record.correlation_token)),
                None,
                None,
            )
            .await;
        assert!(node.injected().is_empty());
    }

    // Parity: test_sentinel_manager.py::test_cold_restore_when_session_not_live
    #[tokio::test]
    async fn cold_restore_uses_session_manager() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let sessions = FakeSessions::with(Vec::new());
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(sessions.clone() as Arc<dyn SessionManager>),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        seed_token(&harness.manager, &record);
        harness
            .manager
            .on_inbound(
                "telegram",
                "42",
                &format!("go {}", crate::token::format_ref(&record.correlation_token)),
                None,
                None,
            )
            .await;
        assert_eq!(
            sessions.created(),
            vec![("c1".to_string(), "s1".to_string())]
        );
    }

    // Parity: test_sentinel_manager.py::test_cold_restore_when_session_not_live
    // (host restorer path)
    #[tokio::test]
    async fn cold_restore_uses_wired_restorer() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let sessions = FakeSessions::with(Vec::new());
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(sessions.clone() as Arc<dyn SessionManager>),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        seed_token(&harness.manager, &record);
        let node = FakeNode::new();
        let restore_node = Arc::clone(&node);
        harness
            .manager
            .set_session_restorer(Some(Arc::new(move |colony, resume| {
                let node = Arc::clone(&restore_node);
                Box::pin(async move {
                    if colony != "c1" || resume != "s1" {
                        return Err("wrong restore target".to_string());
                    }
                    Ok(Some(FakeSession::new(Some(node), 0) as Arc<dyn LiveSession>))
                })
            })));
        harness
            .manager
            .on_inbound(
                "telegram",
                "42",
                &format!("go {}", crate::token::format_ref(&record.correlation_token)),
                None,
                None,
            )
            .await;
        assert!(sessions.created().is_empty());
        assert_eq!(node.injected(), vec![("go".to_string(), true)]);
        assert_eq!(
            store.load_escalation("c1", "esc_1").expect("load").status,
            STATUS_RESOLVED
        );
    }

    // Parity-exempt: cold-restore failure leaves the escalation open for retry.
    #[tokio::test]
    async fn cold_restore_failure_leaves_escalation_open() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(Vec::new())),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        seed_token(&harness.manager, &record);
        harness
            .manager
            .set_session_restorer(Some(Arc::new(|_colony, _resume| {
                Box::pin(async { Err("provider unavailable".to_string()) })
            })));
        harness
            .manager
            .on_inbound(
                "telegram",
                "42",
                &format!("go {}", crate::token::format_ref(&record.correlation_token)),
                None,
                None,
            )
            .await;
        assert_eq!(
            store.load_escalation("c1", "esc_1").expect("load").status,
            STATUS_OPEN
        );
    }

    // Parity: test_sentinel_manager.py::test_has_attached_ui
    #[test]
    fn has_attached_ui_checks_sse_clients() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let harness = test_manager(
            store,
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![
                ("s1", FakeSession::new(None, 2)),
                ("s2", FakeSession::new(None, 0)),
            ])),
        );
        assert!(harness.manager.has_attached_ui("s1"));
        assert!(!harness.manager.has_attached_ui("s2"));
        assert!(!harness.manager.has_attached_ui("missing"));
    }

    // Parity: test_sentinel_manager.py::test_enqueue_escalation_accepts
    #[tokio::test]
    async fn enqueue_escalation_accepts() {
        let (dir, store) = manual_store();
        let harness = test_manager(
            Arc::new(store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            None,
        );
        let mut payload = Map::new();
        payload.insert("escalation_id".to_string(), json!("e"));
        assert!(harness.manager.enqueue_escalation(payload));
        assert!(harness.manager.dequeue().is_some());
    }

    // Parity: test_sentinel_manager.py::test_format_message_blocker_vs_heartbeat_and_mrkdwn
    #[test]
    fn format_message_blocker_vs_heartbeat_and_mrkdwn() {
        let mut base = Map::new();
        base.insert("colony_id".to_string(), json!("c1"));
        base.insert("correlation_token".to_string(), json!("tok"));
        base.insert("question_text".to_string(), json!("Hit **5000** engagers?"));
        let mut blocker = base.clone();
        blocker.insert("kind".to_string(), json!("blocker"));
        let rendered = Manager::format_message(&blocker);
        assert!(rendered.contains("needs you"));
        assert!(rendered.contains("*5000*"));
        assert!(!rendered.contains("**5000**"));
        let mut heartbeat = base.clone();
        heartbeat.insert("kind".to_string(), json!("heartbeat"));
        let rendered = Manager::format_message(&heartbeat);
        assert!(rendered.contains("still working"));
        assert!(rendered.to_lowercase().contains("redirect"));
        assert!(!rendered.contains("needs you"));
        let mut done = base;
        done.insert("kind".to_string(), json!("done"));
        assert!(Manager::format_message(&done).contains("finished"));
    }

    // Parity: test_sentinel_manager.py::test_on_local_resume_closes_open
    #[tokio::test]
    async fn on_local_resume_closes_open() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            None,
        );
        open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        harness.manager.on_local_resume("s1").await;
        assert_eq!(
            store.load_escalation("c1", "esc_1").expect("load").status,
            STATUS_RESOLVED
        );
    }

    // Parity: test_sentinel_manager.py::test_report_supersedes_prior_open_for_session
    #[tokio::test]
    async fn report_supersedes_prior_open_for_session() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        write_allowlist(&store, "c1", &[]);
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(Some("m1".to_string()))),
            None,
        );
        open_record(&store, &harness.tokens, "c1", "esc_old", "s1");
        let mut payload = Map::new();
        payload.insert("escalation_id".to_string(), json!("esc_new"));
        payload.insert("colony_id".to_string(), json!("c1"));
        payload.insert("session_id".to_string(), json!("s1"));
        payload.insert(
            "correlation_token".to_string(),
            json!(harness.tokens.make_token("esc_new")),
        );
        payload.insert("kind".to_string(), json!("progress"));
        payload.insert("question_text".to_string(), json!("working on Y"));
        payload.insert("channel".to_string(), json!("telegram"));
        payload.insert("target".to_string(), json!({"chat_id": "1"}));
        payload.insert("thread".to_string(), json!({}));
        harness.manager.handle_escalation(payload).await;

        assert_eq!(
            store.load_escalation("c1", "esc_old").expect("old").status,
            STATUS_RESOLVED
        );
        assert_eq!(
            store.load_escalation("c1", "esc_new").expect("new").status,
            STATUS_OPEN
        );
        let mut other = EscalationRecord::new(
            "esc_other",
            "c1",
            "s2",
            harness.tokens.make_token("esc_other"),
            "ask_user",
            "q",
            "telegram",
        );
        store.write_escalation(&mut other).expect("write other");
        assert_eq!(
            store
                .load_escalation("c1", "esc_other")
                .expect("other")
                .status,
            STATUS_OPEN
        );
        assert_eq!(harness.notifier.sends().len(), 1);
    }

    // Parity-exempt: manager.py::SentinelManager.start — disk → token index.
    #[tokio::test]
    async fn start_rebuilds_token_index() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            None,
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        let handle = harness.manager.start();
        let index = harness
            .manager
            .by_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(
            index.get(&record.correlation_token).map(|reference| {
                (
                    reference.colony_id.as_str(),
                    reference.escalation_id.as_str(),
                )
            }),
            Some(("c1", "esc_1"))
        );
        harness.manager.stop().await;
        let _ = handle.await;
    }

    // Parity-exempt: manager.py::_reply_anchor has no Python test.
    #[test]
    fn reply_anchor_per_channel() {
        let telegram = Manager::reply_anchor(CHANNEL_TELEGRAM, Some("77"));
        assert_eq!(telegram.get("message_id"), Some(&json!(77)));
        assert!(Manager::reply_anchor(CHANNEL_HIVE, Some("row-1")).is_empty());
        let slack = Manager::reply_anchor(CHANNEL_SLACK, Some("123.45"));
        assert_eq!(slack.get("ts"), Some(&json!("123.45")));
        // Python `isdigit` rejects a signed value, so it stays a string.
        assert_eq!(
            Manager::reply_anchor(CHANNEL_TELEGRAM, Some("+5")).get("message_id"),
            Some(&json!("+5"))
        );
    }

    // Parity-exempt: manager.py::_thread_matches has no Python test.
    #[test]
    fn thread_matches_by_message_id_or_ts() {
        let mut telegram = EscalationRecord::new("e", "c", "s", "t", "r", "q", "telegram");
        telegram
            .thread_ref
            .insert("message_id".to_string(), json!(5));
        assert!(Manager::thread_matches(
            &telegram,
            &json!({"message_id": "5"})
                .as_object()
                .cloned()
                .expect("object")
        ));
        let mut slack = EscalationRecord::new("e", "c", "s", "t", "r", "q", "slack");
        slack.thread_ref.insert("ts".to_string(), json!("100.1"));
        assert!(Manager::thread_matches(
            &slack,
            &json!({"ts": "100.1"}).as_object().cloned().expect("object")
        ));
        assert!(!Manager::thread_matches(
            &telegram,
            &json!({"ts": "100.1"}).as_object().cloned().expect("object")
        ));
    }

    // Parity-exempt: manager.py has no async drain test; this exercises the
    // enqueue → drain → persist → deliver path end to end.
    #[tokio::test]
    async fn enqueued_escalation_is_delivered_and_persisted() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(Some("m1".to_string()))),
            None,
        );
        let handle = harness.manager.start();
        let mut payload = Map::new();
        payload.insert("escalation_id".to_string(), json!("esc_drain"));
        payload.insert("colony_id".to_string(), json!("c1"));
        payload.insert("session_id".to_string(), json!("s1"));
        payload.insert(
            "correlation_token".to_string(),
            json!(harness.tokens.make_token("esc_drain")),
        );
        payload.insert("kind".to_string(), json!("blocker"));
        payload.insert("question_text".to_string(), json!("need a decision"));
        payload.insert("channel".to_string(), json!("telegram"));
        payload.insert("target".to_string(), json!({"chat_id": "1"}));
        payload.insert("thread".to_string(), json!({}));
        assert!(harness.manager.enqueue_escalation(payload));

        let mut found = false;
        for _ in 0..600 {
            if store.load_escalation("c1", "esc_drain").is_some() {
                found = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(found, "escalation was not drained and persisted");
        assert_eq!(harness.notifier.sends().len(), 1);
        assert_eq!(harness.notifier.sends()[0].channel, "telegram");
        assert_eq!(
            harness.notifier.sends()[0].target.get("chat_id"),
            Some(&json!("1"))
        );
        assert!(harness.notifier.sends()[0].text.contains("needs you"));
        assert!(harness.notifier.sends()[0].thread_ref.is_none());
        assert!(harness.notifier.sends()[0].meta.is_none());
        harness.manager.stop().await;
        let _ = handle.await;
    }

    // Parity-exempt: manager.py has no test for a failing queen injection; the
    // escalation must stay open so the user can retry the reply.
    #[tokio::test]
    async fn failed_resume_keeps_escalation_open() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let node = FakeNode::failing();
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            Some(FakeSessions::with(vec![(
                "s1",
                FakeSession::new(Some(node), 0),
            )])),
        );
        let record = open_record(&store, &harness.tokens, "c1", "esc_1", "s1");
        seed_token(&harness.manager, &record);
        harness
            .manager
            .on_inbound(
                "telegram",
                "42",
                &format!("go {}", crate::token::format_ref(&record.correlation_token)),
                None,
                None,
            )
            .await;
        assert_eq!(
            store.load_escalation("c1", "esc_1").expect("load").status,
            STATUS_OPEN
        );
    }

    // Parity-exempt: manager.py has no recent-chat test.
    #[test]
    fn recent_chat_expires() {
        let (dir, store) = manual_store();
        let harness = test_manager(
            Arc::new(store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            None,
        );
        harness.manager.record_recent_chat(
            "telegram",
            json!({"chat_id": "9"})
                .as_object()
                .cloned()
                .expect("object"),
        );
        let recent = harness
            .manager
            .recent_chat("telegram", None)
            .expect("recent chat");
        assert_eq!(recent.get("chat_id"), Some(&json!("9")));
        harness.clock.advance(2.0 * 3600.0);
        assert!(harness.manager.recent_chat("telegram", None).is_none());
    }

    struct FakeProvider {
        telegram: Mutex<Option<String>>,
        slack: Mutex<Option<String>>,
        hive: AtomicBool,
    }

    impl ChannelTokenProvider for FakeProvider {
        fn telegram_token(&self) -> Option<String> {
            self.telegram
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
        fn slack_app_token(&self) -> Option<String> {
            self.slack
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
        fn hive_connected(&self) -> bool {
            self.hive.load(Ordering::Relaxed)
        }
    }

    struct NotifyingListener {
        name: String,
        started: tokio::sync::mpsc::UnboundedSender<String>,
    }

    impl Listener for NotifyingListener {
        fn run(self: Arc<Self>) -> BoxFuture<'static, ()> {
            let started = self.started.clone();
            let name = self.name.clone();
            Box::pin(async move {
                let _ = started.send(name);
                tokio::time::sleep(Duration::from_secs(3600)).await;
            })
        }
    }

    // Parity: manager.py::SentinelManager.refresh_listeners
    #[tokio::test]
    async fn refresh_listeners_starts_new_channels_once() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let provider = Arc::new(FakeProvider {
            telegram: Mutex::new(None),
            slack: Mutex::new(None),
            hive: AtomicBool::new(false),
        });
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let factory: ListenerFactory = Arc::new(move |name: &str, _manager: Arc<Manager>| {
            Some(Arc::new(NotifyingListener {
                name: name.to_string(),
                started: started_tx.clone(),
            }) as Arc<dyn Listener>)
        });
        let harness = test_manager(
            Arc::clone(&store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            None,
        );
        let manager = Arc::new(Manager::new(ManagerOptions {
            store: Arc::clone(&harness.store),
            tokens: Arc::clone(&harness.tokens),
            notifier: Some(harness.notifier.clone() as Arc<dyn Notifier>),
            clock: Some(harness.clock.clone()),
            token_provider: Some(provider.clone() as Arc<dyn ChannelTokenProvider>),
            listener_factory: Some(factory),
            ..ManagerOptions::default()
        }));
        let handle = manager.start();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), started_rx.recv())
                .await
                .is_err()
        );
        *provider
            .telegram
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some("bot-token".to_string());
        manager.refresh_listeners();
        let started = tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
            .await
            .expect("listener start")
            .expect("name");
        assert_eq!(started, "telegram");
        assert!(manager.is_listening("telegram"));
        manager.refresh_listeners();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), started_rx.recv())
                .await
                .is_err()
        );
        provider.hive.store(true, Ordering::Relaxed);
        manager.refresh_listeners();
        let started = tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
            .await
            .expect("hive listener start")
            .expect("name");
        assert_eq!(started, "hive");
        assert!(!manager.is_listening("slack"));
        manager.stop().await;
        let _ = handle.await;
    }

    #[test]
    fn global_manager_get_set_round_trips() {
        let (dir, store) = manual_store();
        let harness = test_manager(
            Arc::new(store),
            dir,
            FakeNotifier::new(NotifierResult::sent(None)),
            None,
        );
        set_sentinel_manager(Some(Arc::clone(&harness.manager)));
        assert!(Arc::ptr_eq(
            &get_sentinel_manager().expect("manager"),
            &harness.manager
        ));
        set_sentinel_manager(None);
        assert!(get_sentinel_manager().is_none());
    }

    #[test]
    fn to_mrkdwn_converts_double_asterisks_across_newlines() {
        assert_eq!(to_mrkdwn("**a\nb**"), "*a\nb*");
        assert_eq!(to_mrkdwn("no bold"), "no bold");
    }

    #[derive(Default)]
    struct RecordingAlertSink {
        alerts: Mutex<Vec<AlertNotification>>,
    }

    impl AlertSink for RecordingAlertSink {
        fn record(&self, alert: AlertNotification) -> BoxFuture<'_, Result<(), String>> {
            self.alerts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(alert);
            Box::pin(async { Ok(()) })
        }
    }

    // Wiring: a delivered escalation reaches the EventBus/Tracker alert seam.
    #[tokio::test]
    async fn delivered_escalation_reaches_the_alert_sink() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let tokens = Arc::new(TokenManager::new(store.home()));
        tokens.set_secret(vec![0u8; 32]);
        let notifier = FakeNotifier::new(NotifierResult::sent(Some("m1".to_string())));
        let sink = Arc::new(RecordingAlertSink::default());
        let manager = Manager::new(ManagerOptions {
            store: Arc::clone(&store),
            tokens: Arc::clone(&tokens),
            notifier: Some(notifier.clone() as Arc<dyn Notifier>),
            alert_sink: Some(sink.clone() as Arc<dyn AlertSink>),
            ..ManagerOptions::default()
        });
        let mut payload = Map::new();
        payload.insert("escalation_id".to_string(), json!("esc_alert"));
        payload.insert("colony_id".to_string(), json!("c1"));
        payload.insert("session_id".to_string(), json!("s1"));
        payload.insert(
            "correlation_token".to_string(),
            json!(tokens.make_token("esc_alert")),
        );
        payload.insert("kind".to_string(), json!("blocker"));
        payload.insert("question_text".to_string(), json!("need a decision"));
        payload.insert("channel".to_string(), json!("telegram"));
        payload.insert("target".to_string(), json!({"chat_id": "1"}));
        payload.insert("thread".to_string(), json!({}));
        manager.handle_escalation(payload).await;

        let alerts = sink
            .alerts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].escalation_id, "esc_alert");
        assert_eq!(alerts[0].kind, "blocker");
        assert_eq!(alerts[0].status, STATUS_OPEN);
        assert_eq!(alerts[0].channel, "telegram");
        assert_eq!(notifier.sends().len(), 1);
        drop(dir);
    }

    // Wiring: the Hive channel gets structured meta (runtime id/kind, title)
    // and the raw question text rather than a mrkdwn blob.
    #[tokio::test]
    async fn hive_delivery_carries_structured_meta() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let tokens = Arc::new(TokenManager::new(store.home()));
        tokens.set_secret(vec![0u8; 32]);
        let notifier = FakeNotifier::new(NotifierResult::sent(Some("row-1".to_string())));
        // Pin the runtime identity: the default reads the process environment,
        // so an ambient HIVE_RUNTIME_KIND/HIVE_RUNTIME_ID would make this
        // assertion order/environment dependent (R-030).
        let runtime = Arc::new(RuntimeIdentity::with_env(
            store.home().root.join("runtime_id"),
            Arc::new(|_| String::new()),
        ));
        let manager = Manager::new(ManagerOptions {
            store: Arc::clone(&store),
            tokens: Arc::clone(&tokens),
            notifier: Some(notifier.clone() as Arc<dyn Notifier>),
            runtime: Some(runtime),
            ..ManagerOptions::default()
        });
        let mut payload = Map::new();
        payload.insert("escalation_id".to_string(), json!("esc_hive"));
        payload.insert("colony_id".to_string(), json!("c1"));
        payload.insert("session_id".to_string(), json!("s1"));
        payload.insert(
            "correlation_token".to_string(),
            json!(tokens.make_token("esc_hive")),
        );
        payload.insert("kind".to_string(), json!("done"));
        payload.insert("question_text".to_string(), json!("All work finished."));
        payload.insert("channel".to_string(), json!(CHANNEL_HIVE));
        payload.insert("target".to_string(), json!({"account": "c1"}));
        payload.insert("thread".to_string(), json!({}));
        manager.handle_escalation(payload).await;

        let sends = notifier.sends();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].channel, CHANNEL_HIVE);
        assert_eq!(sends[0].text, "All work finished.");
        let meta = sends[0].meta.as_ref().expect("hive meta");
        assert_eq!(meta.get("runtime_kind"), Some(&json!("local")));
        assert!(
            meta.get("runtime_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with("local-"))
        );
        assert_eq!(meta.get("title"), Some(&json!("Colony \"c1\" finished")));
        assert_eq!(meta.get("kind"), Some(&json!("done")));
        drop(dir);
    }

    #[derive(Default)]
    struct FakeHiveResolver {
        calls: Mutex<Vec<(String, String)>>,
    }

    impl HiveSessionResolver for FakeHiveResolver {
        fn resolve_hive_session<'a>(
            &'a self,
            session_id: &'a str,
            resolved_by: &'a str,
        ) -> BoxFuture<'a, bool> {
            self.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((session_id.to_string(), resolved_by.to_string()));
            Box::pin(async { true })
        }
    }

    #[tokio::test]
    async fn on_local_resume_closes_the_hive_backend_row() {
        let (dir, store) = manual_store();
        let store = Arc::new(store);
        let tokens = Arc::new(TokenManager::new(store.home()));
        tokens.set_secret(vec![0u8; 32]);
        let resolver = Arc::new(FakeHiveResolver::default());
        let manager = Manager::new(ManagerOptions {
            store: Arc::clone(&store),
            tokens: Arc::clone(&tokens),
            notifier: Some(FakeNotifier::new(NotifierResult::sent(None)) as Arc<dyn Notifier>),
            hive_resolver: Some(resolver.clone() as Arc<dyn HiveSessionResolver>),
            ..ManagerOptions::default()
        });
        let mut record = EscalationRecord::new(
            "esc_hive",
            "c1",
            "s1",
            tokens.make_token("esc_hive"),
            "ask_user",
            "q",
            CHANNEL_HIVE,
        );
        store.write_escalation(&mut record).expect("write");
        manager.on_local_resume("s1").await;
        assert_eq!(
            resolver
                .calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
            vec![("s1".to_string(), "local".to_string())]
        );
        assert_eq!(
            store
                .load_escalation("c1", "esc_hive")
                .expect("load")
                .status,
            STATUS_RESOLVED
        );
        drop(dir);
    }
}
