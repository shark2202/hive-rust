#![forbid(unsafe_code)]
// Handlers return `Result<_, Response>` so the shared error-envelope helpers
// can pass an already-built response through; `Response` is large, but boxing
// it would only add allocation noise on the error path.
#![allow(clippy::result_large_err)]
//! Deterministic queen/colony/worker/agent/task/MCP/skill/memory/prompt
//! HTTP routes (SRV-04, SRV-06, SRV-09).
//!
//! Trace: SRV-04/06/09 — queens/colonies/workers/agents, skills/memories/
//! prompts/MCP, channels/QueenMail/Claude Code queens.
//!
//! Upstream: `framework/server/routes_queens.py`,
//! `routes_colonies.py`, `routes_colony_workers.py`, `routes_workers.py`,
//! `routes_tasks.py`, `routes_mcp.py`, `routes_skills.py`,
//! `routes_memories.py`, `routes_prompts.py`,
//! `routes_claude_code_queens.py`, `channels.py`; plus the agent-management
//! handlers in `routes_sessions.py` (`/api/agents*`).
//! Reference: `go_hive/go-hive/internal/server/routes_queens.go`,
//! `routes_colonies.go`, `routes_colony_workers.go`, `routes_workers.go`,
//! `routes_tasks.go`, `routes_mcp.go`, `routes_skills.go`,
//! `routes_memories_extra.go`, `routes_prompts_extra.go`,
//! `claude_code_queens.go`, `routes/agents`.
//! Contracts: `contracts/openapi.json` for `/api/queens*`, `/api/colonies*`,
//! `/api/workers*`, `/api/agents*`, `/api/tasks*`, `/api/mcp*`,
//! `/api/skills*`, `/api/memories*`, `/api/prompts*`, `/api/channels*` and
//! `/api/claude-code*`.
//!
//! # Boundaries
//!
//! This crate owns only the deterministic slice of those groups: reads and
//! writes backed by `HIVE_HOME` files, queen/colony metadata, the task store,
//! memory files and the MCP registry. Operations that need a live runtime —
//! session managers, colony runtimes, channel hosts, skill hot-reload,
//! provider-key network checks, browser/desktop actions and colony SQLite
//! snapshots — answer with an explicit `503` instead of a fabricated success
//! (R-021). [`routes::UNIMPLEMENTED`] is the machine-readable inventory of
//! those operations.
//!
//! Path parameters that reach the filesystem (`colony_id`, `queen_id`,
//! `worker_id`, `session_id`) are validated before use; a traversal attempt
//! is rejected (R-016), including after percent-decoding.

pub mod routes;
pub mod state;
pub mod util;
pub mod worker_control;

pub use routes::router;
pub use state::GroupState;
pub use worker_control::{
    DiskWorkerControl, OsProcessSignaller, ProcessSignal, ProcessSignaller, ProcessTarget,
    StopAllOutcome, StopOutcome, WorkerControl, WorkerControlError, WorkerEvent, WorkerEventStream,
    WorkerSummary,
};
