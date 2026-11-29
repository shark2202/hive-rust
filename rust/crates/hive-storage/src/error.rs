//! Error type shared by the storage and global-DB units.
//!
//! Trace: DATA-03/DATA-04. Upstream exceptions are mapped to `Err` variants;
//! the display text keeps the upstream type name and message where callers can
//! observe it (R-011).

use thiserror::Error;

/// A storage or global-DB failure.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON (de)serialization failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// `SessionStore.get_session_path` rejected a session id that escapes the
    /// sessions directory (upstream `ValueError("Invalid session ID: …")`).
    #[error("Invalid session ID: {0}")]
    InvalidSessionId(String),
    /// `ConcurrentStorage._validate_key` rejected a path-traversal key
    /// (upstream `ValueError`).
    #[error("{0}")]
    InvalidKey(String),
    /// A conversation part filename is not a valid sequence number.
    #[error("invalid part filename: {0}")]
    InvalidPartFilename(String),
    /// A timestamp could not be parsed (upstream `ValueError`/`TypeError`).
    #[error("invalid timestamp {0:?}")]
    InvalidTimestamp(String),
    /// A SQL identifier/filter failed validation (upstream `SqlBuildError`).
    #[error("{0}")]
    SqlBuild(String),
    /// The cloud session is missing or rejected (upstream `NotSignedInError`).
    #[error("{0}")]
    NotSignedIn(String),
    /// A non-2xx response from the global-db backend (upstream
    /// `GlobalDbError`, with `status`).
    #[error("{message}")]
    GlobalDb {
        /// Backend error message.
        message: String,
        /// HTTP status code.
        status: Option<u16>,
    },
    /// The transport could not complete a request.
    #[error("global-db transport error: {0}")]
    Transport(String),
    /// A migration or filesystem operation failed with context.
    #[error("{0}")]
    Message(String),
}

impl StorageError {
    /// Build a contextual message error.
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    /// The HTTP status carried by a global-DB failure, when present.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::GlobalDb { status, .. } => *status,
            _ => None,
        }
    }
}

/// Convenience result alias.
pub type StorageResult<T> = Result<T, StorageError>;
