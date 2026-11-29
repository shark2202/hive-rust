//! Session directories, state, conversations and cold-session projections.
//!
//! Trace: DATA-12. Parity: `framework/server/session_manager.py`,
//! `session_titles.py`, `session_fork.py`; reference
//! `go_hive/go-hive/internal/session` (session.go, cold.go).

#![forbid(unsafe_code)]

use thiserror::Error;

/// Errors from the session tree.
#[derive(Debug, Error)]
pub enum SessionError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type SessionResult<T> = Result<T, SessionError>;

pub mod cold;
pub mod conversation;
pub mod state;
pub mod store;

pub use cold::{ColdSession, colony_active_session, list_cold_sessions, list_colony_sessions};
pub use conversation::{ConversationStore, Cursor};
pub use state::{
    SessionMetrics, SessionProgress, SessionResult as SessionResultBody, SessionState,
    SessionStatus, SessionTimestamps,
};
pub use store::{Checkpoint, CheckpointStore, SessionStore};
