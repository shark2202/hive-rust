//! Session/checkpoint/run file storage and the cloud global-DB client.
//!
//! Trace: DATA-03/DATA-04. Upstream: `core/framework/storage/` and
//! `core/framework/global_db/`; structural reference
//! `go_hive/go-hive/internal/storage/` and `internal/globaldb/`.
//!
//! # Persistence model
//!
//! Upstream `framework/storage/` has **no SQLite schema**: sessions,
//! checkpoints and runs are JSON documents under `HIVE_HOME`, and
//! `framework/global_db/` is an HTTP client for `hive-backend`
//! (`/v1/global-db/*`). `rusqlite` is therefore deliberately not a dependency
//! of this crate — the tracker SQLite database belongs to DATA-05. What this
//! crate pins instead is the on-disk JSON shape:
//!
//! * Pydantic documents (`session_store`, `checkpoint_store`, `concurrent`)
//!   are written with `model_dump_json(indent=2)` semantics: two-space
//!   indentation, raw UTF-8, no trailing newline, computed fields included.
//! * Plain `json.dump` documents (`conversation_store`, `session_summary`) use
//!   Python's default separators (`, ` / `: `) and `ensure_ascii=True`.
//! * Every write is atomic (temp file + rename) and owner-only (`0600`),
//!   matching `framework/utils/io.py::atomic_write`.
//!
//! Computed-field names (`duration_ms`, `is_resumable`, `success_rate`,
//! `chosen_option`, …) supplied on input are **not** preserved in `extra`:
//! Pydantic keeps them in `__pydantic_extra__` and then emits duplicate JSON
//! keys (the stale extra value followed by the computed one). This port keeps
//! the computed value as the single source of truth, which is semantically
//! identical to `model_dump()` and to `json.loads()` last-key-wins (ADR-003).
//!
//! # Global DB
//!
//! The cloud client is split into a transport-independent request layer
//! ([`global_db::client`]) so tests can inject a fake transport without a
//! network stack, plus the pure SQL builder ([`global_db::grid_query`]), the
//! row-count cache ([`global_db::count_cache`]) and the CLI dispatcher
//! ([`global_db::cli`]).

#![forbid(unsafe_code)]

pub mod checkpoint_store;
pub mod concurrent;
pub mod conversation_store;
pub mod error;
pub mod global_db;
pub mod jsonfmt;
pub mod migrations;
pub mod models;
pub mod paths;
pub mod session_store;
pub mod session_summary;
pub mod timestamp;

pub use checkpoint_store::CheckpointStore;
pub use concurrent::{CacheEntry, CacheStats, ConcurrentStorage, StorageStats};
pub use conversation_store::FileConversationStore;
pub use error::{StorageError, StorageResult};
pub use models::checkpoint::{Checkpoint, CheckpointIndex, CheckpointSummary};
pub use models::run::{
    Decision, DecisionEvaluation, DecisionOption, DecisionType, Outcome, Problem, Run, RunMetrics,
    RunStatus, RunSummary,
};
pub use models::session_state::{
    SessionMetrics, SessionProgress, SessionResult, SessionState, SessionStatus, SessionTimestamps,
};
pub use session_store::SessionStore;
pub use timestamp::Timestamp;
