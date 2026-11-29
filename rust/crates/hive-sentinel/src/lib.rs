//! Sentinel — colony-queen autopilot: nudge, escalate to a human, resume.
//!
//! Trace: RT-14. Upstream: `core/framework/sentinel/` (`manager.py`,
//! `classifier.py`, `escalation_source.py`, `listeners.py`, `notifier.py`,
//! `runtime_identity.py`, `store.py`, `token.py`). Structural reference:
//! `go_hive/go-hive/internal/sentinel` (parity oracle only; Python remains the
//! semantic source, ADR-008).
//!
//! # Scope
//!
//! * [`classifier`] — the one-shot nudge-vs-escalate LLM judgement.
//! * [`escalation_source`] — the temporal decision engine: thresholds,
//!   cooldown/rate-limit, report dedup, nudge budget and the three outcomes.
//! * [`store`] — per-colony `notifications.json`, the global `sentinel` block
//!   and the on-disk escalation records (the source of truth for replies).
//! * [`token`] — HMAC correlation tokens and their `(ref: …)` lifecycle.
//! * [`runtime_identity`] — the stable per-runtime id and cloud/local kind.
//! * [`notifier`] — Telegram / Slack / Hive Inbox senders.
//! * [`manager`] — outbound delivery, inbound routing, resume, token index.
//! * [`listeners`] — Telegram long-poll, Slack Socket Mode and Hive SSE
//!   parsing plus their injectable transports.
//! * [`wiring`] — EventBus/Tracker/task-store seams (task-store park context,
//!   recent tool errors, alert sinks) so the host wires real implementations
//!   while tests use fakes.
//!
//! # Deliberate seams
//!
//! The dependency policy for RT-14 excludes HTTP clients, digests and the
//! agent-loop crate. All I/O is therefore behind traits
//! ([`notifier::HttpTransport`], [`listeners::SocketDialer`],
//! [`listeners::SseTransport`], [`manager::SessionManager`],
//! [`classifier::Completer`]); the HMAC-SHA256/base32/base64 primitives are
//! implemented in [`pycompat`] on top of the public SHA-256 in
//! `hive-tracker`. Tests use scripted fakes and never open a socket
//! (ADR-012).

#![forbid(unsafe_code)]

pub mod classifier;
pub mod clock;
pub mod escalation_source;
pub mod listeners;
pub mod manager;
pub mod notifier;
pub mod pycompat;
pub mod runtime_identity;
pub mod store;
pub mod token;
pub mod wiring;

pub use classifier::{
    ChatMessage, ClassifierVerdict, Completer, Completion, CompletionRequest, ParkContext,
    VERDICT_CONTINUE, VERDICT_DONE, VERDICT_NEEDS_HUMAN, build_prompt, classify_park,
    format_elapsed, format_running_workers,
};
pub use clock::{Clock, ManualClock, SystemClock, python_isoformat};
pub use escalation_source::{
    AgentContext, ESCALATE_BLOCKER, ESCALATE_HEARTBEAT, EscalationSource, EscalationSourceOptions,
    LoopSignals, ParkReason, REMINDER_SOURCE_NAME, REPORT_DONE, REPORT_PROGRESS, Reminder,
    ReminderContext, ReminderPoint, ReminderSource, source_name,
};
pub use listeners::{
    HiveInboxListener, HiveStreamConfig, InboundSink, SlackSocketListener, SocketConn,
    SocketDialer, SseStream, SseTransport, TelegramListener,
};
pub use manager::{
    ChannelTokenProvider, LiveSession, Manager, ManagerOptions, Notifier, QueenNode,
    SessionManager, SessionRestorer, get_sentinel_manager, set_sentinel_manager,
};
pub use notifier::{
    CHANNEL_HIVE, CHANNEL_SLACK, CHANNEL_TELEGRAM, HttpNotifier, HttpRequest, HttpResponse,
    HttpTransport, NotifierResult,
};
pub use runtime_identity::{RuntimeIdentity, RuntimeKind};
pub use store::{
    DEFAULT_CHANNEL, DEFAULT_CLASSIFY_AFTER_SECONDS, DEFAULT_ESCALATE_WHEN_UI_ATTACHED,
    DEFAULT_MAX_NUDGES_BEFORE_ESCALATE, EscalationRecord, NotificationsConfig, NotificationsUpdate,
    STATUS_OPEN, STATUS_RESOLVED, Store, StoreError,
};
pub use token::{TOKEN_LEN, TokenManager, extract_token, format_ref, strip_ref};
pub use wiring::{
    AlertNotification, AlertSink, EventBusAlertSink, RecentToolErrors, TaskStoreParkContext,
    TrackerAlertSink,
};
