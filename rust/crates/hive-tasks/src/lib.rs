#![forbid(unsafe_code)]
//! File-backed task tracker: models, store, scoping, events and hooks.
//!
//! Trace: DATA-06. Upstream: `framework/tasks/` (`models.py`, `store.py`,
//! `scoping.py`, `events.py`, `hooks.py`). Go reference:
//! `go_hive/go-hive/internal/tasks`. Contracts: the `HIVE_HOME` task-list
//! `tasks.json` document shape and the claim/archive/high-water-mark state
//! machine; parity tests mirror `framework/tasks/tests/`.
//!
//! Scope of this crate: data models, the on-disk `TaskStore`, the claim state
//! machine, session-directory scanning/layout resolution, task-list id scoping,
//! event emission and lifecycle hooks. Reminders (`reminders.py`), the tool
//! executors (`tasks/tools/`) and the async event-bus wiring are runtime units
//! (RT-01/RT-09) and intentionally live outside this crate; `EventPublisher`
//! is the injection seam they will use.
//!
//! Two deliberate, documented deviations from upstream internals (behaviour is
//! unchanged):
//! * directory entries are sorted during session-dir scanning so resolution is
//!   deterministic (R-012); a session id is globally unique, so at most one
//!   candidate matches regardless of order;
//! * hooks run synchronously here — upstream also awaits awaitable hook
//!   results, which belongs to the runtime wiring.

use thiserror::Error;

pub mod events;
pub mod hooks;
pub mod models;
pub mod scoping;
pub mod store;

/// Errors from the task store and its helpers.
///
/// Upstream raises `ValueError`/`OSError`; the message text is preserved where
/// a caller can observe it (R-011).
#[derive(Debug, Error)]
pub enum TaskError {
    /// Python `ValueError("session_id must be a non-empty string")`.
    #[error("session_id must be a non-empty string")]
    EmptySessionId,
    /// Python `ValueError("specs[{i}].subject must be a non-empty string")`.
    #[error("specs[{index}].subject must be a non-empty string")]
    EmptyBatchSubject { index: usize },
    /// Python `ValueError(f"Unknown hook event: {event!r}")`.
    #[error("Unknown hook event: '{0}'")]
    UnknownHookEvent(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub use events::{
    BusResolver, EventPublisher, TaskEvent, TaskEventType, emit_task_created, emit_task_deleted,
    emit_task_updated, serialize_record, set_bus_resolver, set_default_event_bus,
};
pub use hooks::{
    BlockingHookError, HOOK_TASK_COMPLETED, HOOK_TASK_CREATED, HookError, HookFn, TaskHookContext,
    clear_hooks, register_hook, run_task_hooks,
};
pub use models::{
    ClaimResult, IDLE_TASK_THRESHOLD_SECONDS, TaskListDocument, TaskListMeta, TaskRecord,
    TaskStatus, is_task_idle, is_task_idle_now, now_seconds,
};
pub use scoping::{
    ParsedTaskListId, TaskContext, colony_task_list_id, parse_task_list_id, resolve_task_list_id,
    resolve_task_list_id_with_override, session_task_list_id,
};
pub use store::{
    DOC_FILENAME, NewTask, OwnerPatch, TaskSpec, TaskStore, UpdateTaskOptions, hive_root,
    reset_session_dir_cache, session_storage_dir,
};
