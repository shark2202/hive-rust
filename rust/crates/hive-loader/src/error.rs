//! Loader errors.
//!
//! Trace: RT-23. Parity: the exceptions `framework/loader/agent_loader.py` and
//! `framework/loader/preload_validation.py` raise (`FileNotFoundError`,
//! `PreloadValidationError`, `CredentialError`, JSON/YAML decode errors).
//!
//! R-011: Python exceptions become `Result`; the message strings upstream
//! callers can observe are preserved. Logging text is not a contract (ADR-003).

use std::path::PathBuf;

use thiserror::Error;

/// Result alias for loader operations.
pub type LoaderResult<T> = Result<T, LoaderError>;

/// Failures raised while loading definitions or resolving configuration.
#[derive(Debug, Error)]
pub enum LoaderError {
    /// `AgentLoader.load` found no worker config: upstream
    /// `FileNotFoundError(f"No worker config found in {agent_path}")`.
    #[error("No worker config found in {0}")]
    NoWorkerConfig(PathBuf),

    /// Upstream `validate_agent_path` rejection.
    #[error(
        "agent_path must be inside an allowed directory ($HIVE_HOME/colonies/, exports/, examples/, or $HIVE_HOME/agents/)"
    )]
    InvalidAgentPath,

    /// Path resolution rejected the value before touching the filesystem.
    #[error("{0}")]
    Path(String),

    /// `PreloadValidationError`: structural errors are blocking.
    ///
    /// The stored string already starts with `Pre-load validation failed:` and
    /// carries the upstream `  - <error>` lines.
    #[error("{0}")]
    PreloadValidation(String),

    /// Upstream `CredentialError` (the message is built like
    /// `CredentialValidationResult.format_error_message`, which is the text the
    /// CLI/runner surfaces).
    #[error("{0}")]
    Credential(String),

    /// Validation of a definition (Pydantic `ValidationError` equivalent).
    #[error("{0}")]
    Validation(String),

    /// Generic loader message (ADR-006 replacement errors, unsupported paths).
    #[error("{0}")]
    Message(String),

    /// Embedded NUL in a caller-supplied path (`ValueError("embedded null byte")`).
    #[error("embedded null byte")]
    NullByte,

    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// JSON decode failure (agent.json / worker config).
    #[error(transparent)]
    Json(#[from] serde_json::Error),

    /// YAML decode failure (queen profiles, YAML agent definitions).
    #[error(transparent)]
    Yaml(#[from] serde_yaml::Error),

    /// `$HOME` resolution failure.
    #[error(transparent)]
    Home(#[from] hive_home::HomeError),

    /// Skill manager reload failure (`Result<(), String>` upstream).
    #[error("{0}")]
    Skill(String),

    /// Tool registration/dispatch failure.
    #[error(transparent)]
    Tool(#[from] hive_tools::ToolError),

    /// Queen profile parse/validation failure.
    #[error(transparent)]
    Queen(#[from] hive_queen::QueenError),
}

impl LoaderError {
    /// Build a [`LoaderError::PreloadValidation`] with the upstream layout.
    pub fn preload(errors: &[String]) -> Self {
        let mut message = String::from("Pre-load validation failed:");
        for error in errors {
            message.push_str("\n  - ");
            message.push_str(error);
        }
        Self::PreloadValidation(message)
    }

    /// Build the credential error text the CLI shows.
    ///
    /// Parity: `CredentialValidationResult.format_error_message` for a single
    /// missing environment variable. The trailing restart hint is the same
    /// sentence upstream appends.
    pub fn missing_credential(env_var: &str, label: &str) -> Self {
        Self::Credential(format!(
            "Missing credentials:\n\n  {env_var} for {label}\n\nIf you've already set up credentials, restart your terminal to load them."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_message_matches_upstream_layout() {
        let error = LoaderError::preload(&["Entry node 'x' not found".into(), "boom".into()]);
        assert_eq!(
            error.to_string(),
            "Pre-load validation failed:\n  - Entry node 'x' not found\n  - boom"
        );
    }

    #[test]
    fn missing_credential_message_matches_upstream_shape() {
        let error = LoaderError::missing_credential("ANTHROPIC_API_KEY", "event_loop nodes");
        let text = error.to_string();
        assert!(
            text.starts_with("Missing credentials:\n\n  ANTHROPIC_API_KEY for event_loop nodes")
        );
        assert!(text.ends_with("restart your terminal to load them."));
    }

    #[test]
    fn no_worker_config_message_is_exact() {
        let error = LoaderError::NoWorkerConfig(PathBuf::from("/tmp/colony"));
        assert_eq!(error.to_string(), "No worker config found in /tmp/colony");
    }
}
