//! Errors crossing the queen crate boundary.
//!
//! Trace: RT-09/RT-10. Upstream raises `FileNotFoundError`, `ValueError`,
//! `SoulError` and YAML/JSON decode errors; the port keeps the observable
//! message text where a caller can see it (R-011).

use thiserror::Error;

/// Errors from the queen runtime.
#[derive(Debug, Error)]
pub enum QueenError {
    /// A generic upstream `ValueError`/`RuntimeError` message.
    #[error("{0}")]
    Message(String),
    /// `FileNotFoundError`.
    #[error("{0}")]
    NotFound(String),
    /// `FileExistsError` for an id already taken on disk or in the catalog.
    #[error("{0}")]
    AlreadyExists(String),
    /// A profile that fails `contracts/queen-profile.schema.json`.
    #[error("invalid queen profile: {0}")]
    InvalidProfile(String),
    /// A soul that breaks its configuration, or a change that no longer applies.
    #[error("{0}")]
    Soul(String),
    /// A lifecycle tool argument that the handler rejects.
    #[error("{0}")]
    InvalidArgument(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Yaml(#[from] serde_yaml::Error),
    #[error(transparent)]
    Id(#[from] hive_types::IdError),
    #[error(transparent)]
    Memory(#[from] hive_memory::MemoryError),
}

impl QueenError {
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    pub fn not_found(text: impl Into<String>) -> Self {
        Self::NotFound(text.into())
    }

    pub fn invalid_profile(text: impl Into<String>) -> Self {
        Self::InvalidProfile(text.into())
    }

    pub fn soul(text: impl Into<String>) -> Self {
        Self::Soul(text.into())
    }

    pub fn invalid_argument(text: impl Into<String>) -> Self {
        Self::InvalidArgument(text.into())
    }
}

/// Result alias for the queen crate.
pub type QueenResult<T> = Result<T, QueenError>;
