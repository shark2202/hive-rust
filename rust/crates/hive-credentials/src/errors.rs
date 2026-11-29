//! Credential error types.
//!
//! Trace: DATA-09. Parity: `framework/credentials/models.py` exception
//! hierarchy. Message text keeps the upstream template so callers that
//! surface it (CLI, tool runner) see the same strings (R-011).

use thiserror::Error;

/// Errors raised by the credential core.
///
/// `Refresh` is the Rust form of `CredentialRefreshError`; `Expired` carries
/// the reauth metadata of `CredentialExpiredError` without stringifying it.
#[derive(Debug, Error)]
pub enum CredentialError {
    /// Generic upstream `CredentialError` (message only).
    #[error("{0}")]
    Message(String),
    /// `CredentialNotFoundError`.
    #[error("Credential '{0}' not found")]
    NotFound(String),
    /// `CredentialKeyNotFoundError` for a missing key in a credential.
    #[error("Key '{key}' not found in credential '{credential}'")]
    KeyNotFound { credential: String, key: String },
    /// `CredentialKeyNotFoundError` for a credential with no keys.
    #[error("Credential '{0}' has no keys")]
    NoKeys(String),
    /// `CredentialRefreshError`.
    #[error("{0}")]
    Refresh(String),
    /// `CredentialExpiredError`.
    #[error("{message}")]
    Expired {
        message: String,
        credential_id: String,
        provider: Option<String>,
        alias: Option<String>,
        help_url: Option<String>,
    },
    /// `AccountSelectionRequiredError`.
    #[error("{0}")]
    AccountSelectionRequired(String),
    /// `CredentialValidationError`.
    #[error("{0}")]
    Validation(String),
    /// `CredentialDecryptionError`.
    #[error("{0}")]
    Decryption(String),
    /// A read-only storage backend rejected a mutation.
    #[error("{0}")]
    ReadOnly(String),
    /// `HOME` / `HIVE_HOME` could not be resolved.
    #[error(transparent)]
    Home(#[from] hive_home::HomeError),
    /// Malformed Fernet key (constructor path).
    #[error(transparent)]
    Fernet(#[from] crate::fernet::FernetError),
    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON (de)serialization failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl CredentialError {
    /// Build a message-only error.
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    /// `Failed to decrypt credential '{id}': {source}` (upstream storage.py).
    pub fn decryption(credential_id: &str, source: impl std::fmt::Display) -> Self {
        Self::Decryption(format!(
            "Failed to decrypt credential '{credential_id}': {source}"
        ))
    }

    /// Build the structured `CredentialExpiredError`.
    pub fn expired(
        credential_id: &str,
        reason: &str,
        provider: Option<String>,
        alias: Option<String>,
    ) -> Self {
        Self::Expired {
            message: format!(
                "OAuth token for '{credential_id}' is expired and {reason}. Reauthorization required."
            ),
            credential_id: credential_id.to_string(),
            provider,
            alias,
            help_url: None,
        }
    }
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, CredentialError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_match_upstream_templates() {
        assert_eq!(
            CredentialError::NotFound("brave".into()).to_string(),
            "Credential 'brave' not found"
        );
        assert_eq!(
            CredentialError::KeyNotFound {
                credential: "github".into(),
                key: "token".into()
            }
            .to_string(),
            "Key 'token' not found in credential 'github'"
        );
        assert_eq!(
            CredentialError::NoKeys("empty".into()).to_string(),
            "Credential 'empty' has no keys"
        );
        assert_eq!(
            CredentialError::decryption("broken", "bad token").to_string(),
            "Failed to decrypt credential 'broken': bad token"
        );
    }

    #[test]
    fn expired_carries_metadata_and_message() {
        let error = CredentialError::expired(
            "bearer",
            "refresh failed: nope",
            Some("auth0".into()),
            Some("work".into()),
        );
        match error {
            CredentialError::Expired {
                message,
                credential_id,
                provider,
                alias,
                ..
            } => {
                assert_eq!(credential_id, "bearer");
                assert_eq!(provider.as_deref(), Some("auth0"));
                assert_eq!(alias.as_deref(), Some("work"));
                assert_eq!(
                    message,
                    "OAuth token for 'bearer' is expired and refresh failed: nope. Reauthorization required."
                );
            }
            other => panic!("unexpected error {other:?}"),
        }
    }
}
