//! Pub/sub event bus, event types, persisted event logs and session snapshots.
//!
//! Trace: RT-01. Upstream: `framework/host/event_bus.py`,
//! `framework/host/event_log.py`, `framework/host/events_policy.py`, and the
//! events history readers in `framework/server/routes_sessions.py`.
//! Reference: `go_hive/go-hive/internal/eventbus` (structure and parity
//! fixture only; Python remains the semantic source).
//!
//! Surfaces covered:
//!
//! * [`event_type`] — the full 77-value [`EventType`] set, Python member-name
//!   and wire-value lookups, and serde string (de)serialization.
//! * [`event`] — [`AgentEvent`] with Python-compatible `to_dict` /
//!   `to_disk_dict` shapes and local-naive ISO timestamps.
//! * [`bus`] — subscriptions (stream/node/execution/colony filters), bounded
//!   history, concurrent handlers with a configurable semaphore + timeout,
//!   `wait_for`, tool-index stamping, sticky loop state, per-session and
//!   per-worker JSONL logs, and the `HIVE_DEBUG_EVENTS` JSONL sink.
//! * [`snapshot`] — `compute_session_snapshot` and
//!   `collect_resolved_request_seqs`.
//! * [`policy`] — worker/queen routing predicates and the SSE `?watch=`
//!   suppression rule.
//! * [`history`] — bounded JSONL tail reads, backward byte-offset paging and
//!   oversized-field truncation.
//! * [`emit`] — the `emit_*` convenience publishers.
//! * [`global`] — the process-wide global bus (`max_history=200`).

#![forbid(unsafe_code)]

pub mod bus;
pub mod clock;
pub mod debug;
pub mod emit;
pub mod event;
pub mod event_log;
pub mod event_type;
pub mod global;
pub mod history;
pub mod policy;
pub mod snapshot;

pub use bus::{
    DEFAULT_HANDLER_TIMEOUT, DEFAULT_MAX_CONCURRENT_HANDLERS, DEFAULT_MAX_HISTORY, EventBus,
    EventBusConfig, EventBusStats, EventHandler, HandlerFuture, HistoryQuery, SubscriptionFilters,
    WorkerLogResolver, handler,
};
pub use clock::{Clock, FixedClock, ManualClock, SystemClock};
pub use debug::{DebugEventsSetting, debug_events_enabled};
pub use emit::{ColonySuggestion, LlmTurnComplete};
pub use event::{AgentEvent, format_iso};
pub use event_log::EventLogFile;
pub use event_type::EventType;
pub use global::{get_global_event_bus, publish_global};
pub use policy::{
    WORKER_FANIN_TYPES, WORKER_META_TYPES, is_fanout_worker_stream, is_suppressed_for_client,
    is_worker_local, is_worker_stream, parse_watch,
};
pub use snapshot::{LoopStateCell, SessionSnapshot};
