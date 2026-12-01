//! Colony Tracker (SQLite schema v3), tracker CLI errors, decision ledger,
//! runtime logs and the LLM debug log.
//!
//! Trace: DATA-05. Upstream: `core/framework/host/tracker_db.py`,
//! `core/framework/trackerdb/`, `core/framework/tracker/`; structural reference
//! `go_hive/go-hive/internal/tracker/`. Contract: SQLite schema v3
//! (`contracts/invariants.json`, ADR-004).
//!
//! # Layout
//!
//! * [`db`] — the per-colony `tracker/tracker.db` lifecycle, the SQL denylist,
//!   `execute_sql`, `_tracker_meta` and the CRM promote-link watermark.
//! * [`tools`] — `tracker_sql` / `tracker_register_writable` /
//!   `tracker_upsert` / `tracker_query`, including the worker/queen role split.
//! * [`binding`] — `ColonyBinding` resolution and worker-config propagation.
//! * [`error`] — the stable CLI exit-code taxonomy and JSON envelope.
//! * [`decision`] / [`stream`] — the decision ledger and its per-execution
//!   stream runtime.
//! * [`runtime_log`] — L1/L2/L3 runtime log schemas, JSONL store and logger.
//! * [`llm_debug`] — opt-in `~/.hive/llm_logs` turn recorder.
//!
//! # Compatibility notes
//!
//! The SQLite file format, bootstrap schema, pragmas, change-log cap, denylist
//! messages and error envelope are frozen contracts (ADR-004). Internal Rust
//! structure is free to differ (ADR-003). Async upstream APIs are synchronous
//! here; callers that need to offload can run them on a blocking pool.

#![forbid(unsafe_code)]

pub mod agent_bridge;
pub mod binding;
pub mod db;
pub mod decision;
pub mod error;
pub mod llm_debug;
pub mod pyjson;
pub mod runtime_log;
pub mod sha256;
pub mod stream;
pub mod timeutil;
pub mod tools;
pub mod trace;

pub use binding::ColonyBinding;
pub use db::{ensure_all_colony_tracker_dbs, ensure_tracker_db};
pub use error::{
    EXIT_BUSY, EXIT_DENIED, EXIT_DOMAIN, EXIT_NO_COLONY, EXIT_NOT_FOUND, EXIT_NOT_REGISTERED,
    EXIT_OK, EXIT_PARTIAL, EXIT_PERMISSION, EXIT_VALIDATION, TrackerError,
};
pub use tools::{Registry, build_tracker_tools, register_tracker_tools};
