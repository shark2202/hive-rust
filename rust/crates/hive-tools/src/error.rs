//! Error type for the tool surface.
//!
//! Trace: RT-07. R-011: upstream exceptions become `Result` values; expected
//! tool failures (unknown tool, bad arguments, refused path, non-zero exit)
//! are *not* errors here — they are normal [`crate::ToolResult`] content the
//! model sees. `ToolError` is only for infrastructure failures.

use std::io;

use thiserror::Error;

/// Broad category, so callers can branch without matching message text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolErrorKind {
    /// The registry/module cannot be imported dynamically (ADR-006).
    Discovery,
    /// The tool name is not registered.
    UnknownTool,
    /// Filesystem / process infrastructure failed.
    Io,
    /// A JSON payload could not be parsed or serialized.
    Json,
    /// Path or schema rejected a caller-controlled value.
    Invalid,
    /// The provider or module returned a malformed value.
    Protocol,
}

/// Infrastructure error crossing the tool boundary.
#[derive(Debug, Error)]
pub enum ToolError {
    #[error("Unknown tool: {0}")]
    UnknownTool(String),
    #[error("{0}")]
    Discovery(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl ToolError {
    /// Build an invalid-input error with the upstream wording preserved.
    pub fn invalid(text: impl Into<String>) -> Self {
        Self::Invalid(text.into())
    }

    /// Build a protocol error (a tool returned something unusable).
    pub fn protocol(text: impl Into<String>) -> Self {
        Self::Protocol(text.into())
    }

    /// Category of this error.
    pub fn kind(&self) -> ToolErrorKind {
        match self {
            Self::UnknownTool(_) => ToolErrorKind::UnknownTool,
            Self::Discovery(_) => ToolErrorKind::Discovery,
            Self::Invalid(_) => ToolErrorKind::Invalid,
            Self::Protocol(_) => ToolErrorKind::Protocol,
            Self::Io(_) => ToolErrorKind::Io,
            Self::Json(_) => ToolErrorKind::Json,
        }
    }
}

impl From<ToolError> for String {
    fn from(value: ToolError) -> Self {
        value.to_string()
    }
}
