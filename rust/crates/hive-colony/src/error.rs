//! Error types crossing the colony boundary.
//!
//! Trace: RT-11/RT-12. Upstream raises `RuntimeError`/`ValueError`/
//! `FileNotFoundError`; the message text is preserved where a caller can
//! observe it (R-011, ADR-003).

use std::io;

use thiserror::Error;

/// Errors from the colony runtime, its workers and its bookkeeping.
#[derive(Debug, Error)]
pub enum ColonyError {
    /// Python `RuntimeError("ColonyRuntime is not running")` and siblings.
    #[error("{0}")]
    Runtime(String),
    /// Python `ValueError(...)` — invalid arguments, unknown ids.
    #[error("{0}")]
    ValueError(String),
    /// Python `FileNotFoundError(...)`.
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

impl ColonyError {
    pub fn runtime(text: impl Into<String>) -> Self {
        Self::Runtime(text.into())
    }

    pub fn value(text: impl Into<String>) -> Self {
        Self::ValueError(text.into())
    }
}

/// The result alias used throughout the crate.
pub type ColonyResult<T> = Result<T, ColonyError>;

/// A rejected queen-supplied `LoopConfig` override.
///
/// Parity: `framework/host/colony_runtime.py::_build_worker_loop_config`
/// (`ValueError` messages preserved verbatim).
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum LoopOverrideError {
    /// `loop_config override 'key' must be int, got <type>`
    #[error("loop_config override '{key}' must be int, got {type_name}")]
    NotInt { key: String, type_name: String },
    /// `loop_config override 'key'=value out of range [lo, hi]`
    #[error("loop_config override '{key}'={value} out of range [{lo}, {hi}]")]
    OutOfRange {
        key: String,
        value: i64,
        lo: i64,
        hi: i64,
    },
}

/// Errors reading/writing colony metadata and worker profiles.
#[derive(Debug, Error)]
pub enum MetadataError {
    /// Python `FileNotFoundError(f"Colony '{id}' not found")`.
    #[error("Colony '{0}' not found")]
    ColonyNotFound(String),
    /// Python `ValueError(...)` for an invalid or duplicate profile name.
    #[error("{0}")]
    ValueError(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
