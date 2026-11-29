//! Trace: DATA-02. Upstream: `framework/schemas/` (`agent_config.py`, `checkpoint.py`,
//! `decision.py`, `goal.py`, `run.py`, `session_state.py`); reference:
//! go_hive/go-hive/internal/schemas.
//!
//! Rust port of the Pydantic runtime schemas. Field names, defaults, aliases,
//! enum values, validation rules, unknown-field tolerance and serialized shape
//! follow the Python models; Go is consulted for boundary behaviour (timestamp
//! rendering, explicit-zero handling, insertion-ordered context).

#![forbid(unsafe_code)]

pub mod agent_config;
pub mod checkpoint;
pub mod decision;
pub mod error;
pub mod goal;
pub mod run;
pub mod session_state;
pub mod timestamp;
mod util;

pub use agent_config::{
    AgentConfig, EdgeConfig, EntryPointConfig, GoalConfig, MCPServerRef, MetadataConfig,
    NodeConfig, ToolAccessConfig,
};
pub use checkpoint::{Checkpoint, CheckpointIndex, CheckpointSummary};
pub use decision::{Decision, DecisionEvaluation, DecisionOption, DecisionType, Outcome};
pub use error::SchemaError;
pub use goal::{Constraint, Goal, GoalStatus, SuccessCriterion};
pub use run::{Problem, Run, RunMetrics, RunStatus, RunSummary};
pub use session_state::{
    ExecutionResult, SessionMetrics, SessionProgress, SessionResult, SessionState, SessionStatus,
    SessionTimestamps,
};
pub use timestamp::{Timestamp, parse_iso};
