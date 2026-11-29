//! Shared types and errors for the Hive Rust port.
//!
//! Trace: DATA-01. Upstream: `core/hive/__init__.py` (public surface), `framework/schemas/`.

#![forbid(unsafe_code)]

use std::io;

use thiserror::Error;

/// The upstream release this port targets.
pub const UPSTREAM_VERSION: &str = "1.0.15";
/// The pinned upstream commit.
pub const UPSTREAM_COMMIT: &str = "530c47564a624af8c4731dc978a65b9820cbc6e5";
/// This port's version (`<upstream>-rs.<n>`).
pub const PORT_VERSION: &str = "1.0.15-rs.1";

/// The error type crossing crate boundaries.
///
/// Upstream exceptions are mapped to `Err` variants; the message keeps the
/// upstream type name and text where a caller can observe it (R-011).
#[derive(Debug, Error)]
pub enum HiveError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl HiveError {
    /// Build a message error with the upstream error type name preserved.
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

/// Convenience result alias.
pub type HiveResult<T> = Result<T, HiveError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_upstream_contract() {
        assert!(UPSTREAM_VERSION.starts_with("1.0."));
        assert_eq!(PORT_VERSION, "1.0.15-rs.1");
    }

    #[test]
    fn message_preserves_text() {
        let err = HiveError::message("ConfigError: bad file");
        assert_eq!(err.to_string(), "ConfigError: bad file");
    }
}
