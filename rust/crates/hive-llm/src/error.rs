//! Error type for the pure LLM core.
//!
//! Trace: RT-02. Upstream maps exceptions to `Err`; the message keeps the
//! upstream type name and text where a caller can observe it (R-011).

use thiserror::Error;

/// Errors raised by the pure LLM core.
#[derive(Debug, Error)]
pub enum LlmError {
    /// `ModelCatalogError`.
    #[error("{0}")]
    Catalog(String),
    /// `EndpointError`.
    #[error("{0}")]
    Endpoint(String),
    /// `ValueError` from `KeyPool`.
    #[error("{0}")]
    KeyPool(String),
    /// Key-check transport or payload failure.
    #[error("{0}")]
    KeyCheck(String),
    /// Provider contract failure.
    #[error("{0}")]
    Provider(String),
    /// JSON decode failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl LlmError {
    pub fn catalog(text: impl Into<String>) -> Self {
        Self::Catalog(text.into())
    }

    pub fn endpoint(text: impl Into<String>) -> Self {
        Self::Endpoint(text.into())
    }

    pub fn key_pool(text: impl Into<String>) -> Self {
        Self::KeyPool(text.into())
    }

    pub fn key_check(text: impl Into<String>) -> Self {
        Self::KeyCheck(text.into())
    }

    pub fn provider(text: impl Into<String>) -> Self {
        Self::Provider(text.into())
    }
}

/// Result alias for this crate.
pub type LlmResult<T> = Result<T, LlmError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_observable_verbatim() {
        assert_eq!(LlmError::catalog("bad").to_string(), "bad");
        assert_eq!(LlmError::endpoint("nope").to_string(), "nope");
        assert_eq!(LlmError::key_pool("empty").to_string(), "empty");
        assert_eq!(LlmError::key_check("net").to_string(), "net");
        assert_eq!(LlmError::provider("shape").to_string(), "shape");
    }

    #[test]
    fn json_error_is_transparent() {
        let err: LlmError = serde_json::from_str::<serde_json::Value>("{")
            .unwrap_err()
            .into();
        assert!(err.to_string().contains("EOF") || err.to_string().contains("line"));
    }
}
