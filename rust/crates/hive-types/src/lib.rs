//! Shared identifiers and errors for the Hive Rust port.
//!
//! Trace: DATA-01. Upstream: `framework/schemas/session_state.py` (session id
//! format), `framework/server/session_manager.py` (segment rules),
//! `framework/config.py` (colony/queen directory names).
//!
//! Domain models live in `hive-schemas`; this crate only owns the primitives
//! every layer shares so a path segment cannot silently become a traversal.

#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The upstream release this port targets.
pub const UPSTREAM_VERSION: &str = "1.0.15";
/// The pinned upstream commit.
pub const UPSTREAM_COMMIT: &str = "530c47564a624af8c4731dc978a65b9820cbc6e5";
/// This port's version (`<upstream>-rs.<n>`).
pub const PORT_VERSION: &str = "1.0.15-rs.1";

/// The error type crossing crate boundaries.
#[derive(Debug, Error)]
pub enum HiveError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl HiveError {
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

pub type HiveResult<T> = Result<T, HiveError>;

/// Identifier validation failures.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum IdError {
    #[error("{kind} id is empty")]
    Empty { kind: &'static str },
    #[error("{kind} id is longer than 255 characters")]
    TooLong { kind: &'static str },
    #[error("{kind} id may not be '.' or '..'")]
    DotSegment { kind: &'static str },
    #[error("{kind} id may not contain path separators or NUL")]
    Separator { kind: &'static str },
    #[error("session id must look like session_YYYYMMDD_HHMMSS_<8 hex>")]
    SessionShape,
}

fn validate_segment(kind: &'static str, value: &str) -> Result<(), IdError> {
    if value.is_empty() {
        return Err(IdError::Empty { kind });
    }
    if value.len() > 255 {
        return Err(IdError::TooLong { kind });
    }
    if value == "." || value == ".." {
        return Err(IdError::DotSegment { kind });
    }
    if value.contains(['/', '\\', '\0']) {
        return Err(IdError::Separator { kind });
    }
    Ok(())
}

macro_rules! segment_id {
    ($name:ident, $kind:literal) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn try_new(value: impl Into<String>) -> Result<Self, IdError> {
                let value = value.into();
                validate_segment($kind, &value)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::try_new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

/// `session_YYYYMMDD_HHMMSS_<8 lowercase hex>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    pub fn try_new(value: impl Into<String>) -> Result<Self, IdError> {
        let value = value.into();
        let bytes = value.as_bytes();
        let valid = bytes.len() == 8 + 8 + 1 + 6 + 1 + 8
            && value.starts_with("session_")
            && bytes[8..16].iter().all(u8::is_ascii_digit)
            && bytes[16] == b'_'
            && bytes[17..23].iter().all(u8::is_ascii_digit)
            && bytes[23] == b'_'
            && bytes[24..32]
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte));
        if !valid {
            return Err(IdError::SessionShape);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SessionId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<SessionId> for String {
    fn from(value: SessionId) -> Self {
        value.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

segment_id!(ColonyId, "colony");
segment_id!(WorkerId, "worker");
segment_id!(QueenId, "queen");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_commit_are_exact() {
        assert_eq!(UPSTREAM_VERSION, "1.0.15");
        assert_eq!(PORT_VERSION, "1.0.15-rs.1");
        assert_eq!(UPSTREAM_COMMIT.len(), 40);
        assert_eq!(UPSTREAM_COMMIT, "530c47564a624af8c4731dc978a65b9820cbc6e5");
    }

    #[test]
    fn session_ids_follow_the_upstream_shape() {
        assert!(SessionId::try_new("session_20260101_000000_abcdef12").is_ok());
        assert!(SessionId::try_new("session_20260101_000000_ABCDEF12").is_err());
        assert!(SessionId::try_new("session_2026_000000_abcdef12").is_err());
        assert!(SessionId::try_new("queen_20260101_000000_abcdef12").is_err());
        assert!(SessionId::try_new("session_20260101_000000_abcdef1g").is_err());
        assert_eq!(
            SessionId::try_new("session_20260101_000000_abcdef12")
                .unwrap()
                .as_str(),
            "session_20260101_000000_abcdef12"
        );
    }

    #[test]
    fn segment_ids_reject_traversal_and_separators() {
        assert!(ColonyId::try_new("my-colony").is_ok());
        assert!(QueenId::try_new("queen_a").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(ColonyId::try_new(bad).is_err(), "{bad:?}");
        }
        assert!(WorkerId::try_new("x".repeat(256)).is_err());
    }

    #[test]
    fn ids_serialize_transparently_and_validate_on_read() {
        let id = ColonyId::try_new("colony-1").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"colony-1\"");
        let back: ColonyId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
        assert!(serde_json::from_str::<ColonyId>("\"../escape\"").is_err());
        assert!(serde_json::from_str::<SessionId>("\"not-a-session\"").is_err());
    }

    #[test]
    fn message_error_preserves_text() {
        let err = HiveError::message("ConfigError: bad file");
        assert_eq!(err.to_string(), "ConfigError: bad file");
    }
}
