//! Turn-context wiring into the agent loop.
//!
//! Trace: RT-10. Parity: `framework/agent_loop/turn_context_reminder.py`
//! (the queen-only SESSION_START / USER_PROMPT_SUBMIT reminder) and
//! `framework/server/turn_context` (the provider bounds each package's time
//! and swallows its failures). `hive-agentloop` owns the reminder source; this
//! module supplies the queen-side provider seam.
//! Reference: `go_hive/go-hive/internal/queen` (`turn_context.go`).

use std::sync::Arc;

use async_trait::async_trait;
use hive_agentloop::turn_context::TurnContextProvider;

/// Produces the turn-context block for a user message.
///
/// Production wires the installed turn-context packages; tests use a fake.
#[async_trait]
pub trait QueenTurnContextSource: Send + Sync {
    async fn context_for(&self, user_text: &str) -> Option<String>;
}

/// Adapt a [`QueenTurnContextSource`] to the agent loop's reminder source.
pub struct QueenTurnContextProvider {
    source: Arc<dyn QueenTurnContextSource>,
}

impl QueenTurnContextProvider {
    pub fn new(source: Arc<dyn QueenTurnContextSource>) -> Self {
        Self { source }
    }
}

#[async_trait]
impl TurnContextProvider for QueenTurnContextProvider {
    async fn context_for(&self, user_text: &str) -> Option<String> {
        if user_text.trim().is_empty() {
            return None;
        }
        let block = self.source.context_for(user_text).await?;
        if block.trim().is_empty() {
            None
        } else {
            Some(block)
        }
    }
}

/// A source that always answers with the same block (tests, static context).
pub struct StaticTurnContextSource {
    block: Option<String>,
}

impl StaticTurnContextSource {
    pub fn new(block: impl Into<String>) -> Self {
        Self {
            block: Some(block.into()),
        }
    }

    pub fn empty() -> Self {
        Self { block: None }
    }
}

#[async_trait]
impl QueenTurnContextSource for StaticTurnContextSource {
    async fn context_for(&self, _user_text: &str) -> Option<String> {
        self.block.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn provider_passes_blocks_and_strips_empty() {
        let provider = QueenTurnContextProvider::new(Arc::new(StaticTurnContextSource::new(
            "open tickets: 3",
        )));
        assert_eq!(
            provider.context_for("what's pending?").await.as_deref(),
            Some("open tickets: 3")
        );
        assert_eq!(provider.context_for("   ").await, None);
    }

    #[tokio::test]
    async fn provider_silent_on_empty_or_missing_block() {
        let empty = QueenTurnContextProvider::new(Arc::new(StaticTurnContextSource::new("   ")));
        assert_eq!(empty.context_for("hi").await, None);
        let missing = QueenTurnContextProvider::new(Arc::new(StaticTurnContextSource::empty()));
        assert_eq!(missing.context_for("hi").await, None);
    }
}
