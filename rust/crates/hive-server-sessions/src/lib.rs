#![forbid(unsafe_code)]
//! Session-domain HTTP routes: listing, detail, creation, fork, titles,
//! deletion, snapshots, event history/SSE, messages, attachments and report
//! bundles.
//!
//! Trace: SRV-03 (session read/write/create/fork/title/attachments),
//! SRV-08 (chat/execution/SSE/messages), SRV-10 (report bundle/attachments).
//! Upstream: `framework/server/routes_sessions.py`,
//! `routes_execution.py`, `routes_messages.py`, `routes_events.py`,
//! `session_manager.py`, `session_fork.py`, `session_titles.py`,
//! `_session_report.py`, `sse.py`.
//! Reference: `go_hive/go-hive/internal/server/routes_session*.go`,
//! `routes_events*.go`, `routes_messages_extra.go`, `session_dirs.go`,
//! `session_titles.go`, `routes_session_attachment.go`,
//! `routes_session_report.go`, and `internal/session/fork.go`.
//! Contracts: `contracts/openapi.json` (`/api/sessions*`, `/api/messages*`,
//! `/api/events*`) and `contracts/sse-frames/` (frame shape, heartbeat).
//!
//! # Boundaries
//!
//! * [`state::GroupState`] is the route-group state. It owns the resolved
//!   `HIVE_HOME`, a [`hive_session::SessionStore`] for id generation, and
//!   optional seams for the parts that need a live agent runtime
//!   ([`state::SessionRuntime`]), the session event bus
//!   ([`hive_server::SessionEventSource`]) and message classification
//!   ([`state::MessageClassifier`]).
//! * Disk-only routes (history, detail fallback, title, fork, delete, event
//!   history, attachment read, report bundle) are fully deterministic and
//!   need no runtime.
//! * Routes that need a running queen/LLM/colony answer with their explicit
//!   upstream failure or a `501` envelope when the seam is absent. No route
//!   fabricates a success (R-021).
//! * The error envelope and SSE transport are reused from `hive-server`
//!   (`{"error": "..."}`, `text/event-stream`, `: keepalive`).

pub mod attachments;
pub mod fork;
pub mod paths;
pub mod report;
pub mod routes;
pub mod sse;
pub mod state;
pub mod title;
pub mod util;

pub use routes::router;
pub use state::{
    CreateSessionRequest, GroupState, LiveSession, MessageClassifier, QueenSelection, RevealFolder,
    SessionRuntime,
};
