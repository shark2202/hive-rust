//! Errors crossing the agent-loop boundary.
//!
//! Parity: upstream raises `RuntimeError`/`ValueError` from the loop and
//! lets provider errors propagate. Messages keep the upstream type name and
//! text where a caller can observe it (R-011).

use thiserror::Error;

use hive_llm::LlmError;

/// Errors produced by the agent loop.
#[derive(Debug, Error)]
pub enum AgentLoopError {
    /// `LLM provider not available` (guard failure).
    #[error("LLM provider not available")]
    LlmUnavailable,
    /// A non-recoverable stream error (`RuntimeError("Stream error: ...")`).
    #[error("RuntimeError: Stream error: {0}")]
    Stream(String),
    /// The LLM provider returned an error.
    #[error(transparent)]
    Llm(#[from] LlmError),
    /// A tool executor failed in a way the loop cannot turn into a tool
    /// result.
    #[error("Tool execution error: {0}")]
    Tool(String),
    /// Conversation persistence failed.
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    /// Conversation projection or JSON handling failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// The turn was cancelled by the caller.
    #[error("Turn cancelled")]
    Cancelled,
    /// Serialization / value-shape errors surfaced by helpers.
    #[error("{0}")]
    Message(String),
}

impl AgentLoopError {
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }
}

/// Result alias for loop operations.
pub type AgentLoopResult<T> = Result<T, AgentLoopError>;
