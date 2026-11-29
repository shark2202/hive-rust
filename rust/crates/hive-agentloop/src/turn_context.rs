//! Turn-context reminder: what installed turn-context packages want the
//! queen to see ahead of a user turn.
//!
//! Parity: `framework/agent_loop/turn_context_reminder.py`. Fires at
//! SESSION_START and USER_PROMPT_SUBMIT, queen-only, when the context's
//! `turn_context_provider` is wired; silent when no package contributes.

use std::sync::Arc;

use async_trait::async_trait;

use crate::reminders::{Reminder, ReminderContext, ReminderPoint, ReminderSource};
use crate::types::AgentContext;

/// Produces the turn-context block for a user message.
///
/// Parity: `framework.server.turn_context` (the provider bounds each
/// package's time and swallows its failures upstream).
#[async_trait]
pub trait TurnContextProvider: Send + Sync {
    async fn context_for(&self, user_text: &str) -> Option<String>;
}

/// Put the turn-context packages' text ahead of each user turn.
///
/// Parity: `turn_context_reminder.py::TurnContextReminderSource`.
pub struct TurnContextReminderSource {
    provider: Arc<dyn TurnContextProvider>,
}

impl TurnContextReminderSource {
    pub fn new(provider: Arc<dyn TurnContextProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl ReminderSource for TurnContextReminderSource {
    fn name(&self) -> &str {
        "turn_context"
    }

    fn points(&self) -> Vec<ReminderPoint> {
        vec![ReminderPoint::SessionStart, ReminderPoint::UserPromptSubmit]
    }

    fn applies_to(&self, agent_ctx: &AgentContext) -> bool {
        agent_ctx.is_queen_stream() && agent_ctx.turn_context_provider.is_some()
    }

    async fn render(&self, rctx: &ReminderContext) -> Option<Reminder> {
        let text = rctx.user_text.as_deref().unwrap_or("").trim();
        if text.is_empty() {
            return None;
        }
        let block = self.provider.context_for(text).await?;
        if block.trim().is_empty() {
            return None;
        }
        Some(Reminder::new(block, self.name().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AgentSpec;

    struct FakeProvider {
        answer: Option<String>,
    }

    #[async_trait]
    impl TurnContextProvider for FakeProvider {
        async fn context_for(&self, _user_text: &str) -> Option<String> {
            self.answer.clone()
        }
    }

    fn queen_ctx() -> AgentContext {
        let mut ctx = AgentContext::new("queen", AgentSpec::new("queen", "Queen", "q"));
        ctx.stream_id = "queen".into();
        ctx
    }

    fn rctx(user_text: Option<&str>) -> ReminderContext {
        ReminderContext {
            point: ReminderPoint::UserPromptSubmit,
            agent_ctx: queen_ctx(),
            signals: None,
            tool_names: None,
            user_text: user_text.map(str::to_string),
        }
    }

    // Parity: turn_context_reminder.py::render
    #[tokio::test]
    async fn renders_provider_text_for_user_turns() {
        let source = TurnContextReminderSource::new(Arc::new(FakeProvider {
            answer: Some("open tickets: 3".into()),
        }));
        let reminder = source.render(&rctx(Some("what's pending?"))).await.unwrap();
        assert_eq!(reminder.body, "open tickets: 3");
        assert_eq!(reminder.source, "turn_context");
        assert_eq!(
            source.points(),
            vec![ReminderPoint::SessionStart, ReminderPoint::UserPromptSubmit]
        );
    }

    #[tokio::test]
    async fn silent_for_empty_text_or_empty_answer() {
        let source = TurnContextReminderSource::new(Arc::new(FakeProvider {
            answer: Some("x".into()),
        }));
        assert!(source.render(&rctx(Some("   "))).await.is_none());
        let empty = TurnContextReminderSource::new(Arc::new(FakeProvider { answer: None }));
        assert!(empty.render(&rctx(Some("hi"))).await.is_none());
        let blank = TurnContextReminderSource::new(Arc::new(FakeProvider {
            answer: Some("   ".into()),
        }));
        assert!(blank.render(&rctx(Some("hi"))).await.is_none());
    }

    #[tokio::test]
    async fn applies_only_to_queen_streams_with_provider() {
        let source = TurnContextReminderSource::new(Arc::new(FakeProvider {
            answer: Some("x".into()),
        }));
        let mut ctx = AgentContext::new("worker", AgentSpec::new("worker", "W", "d"));
        assert!(!source.applies_to(&ctx));
        ctx.stream_id = "queen".into();
        assert!(!source.applies_to(&ctx));
        ctx.turn_context_provider = Some(Arc::new(FakeProvider {
            answer: Some("x".into()),
        }));
        assert!(source.applies_to(&ctx));
    }
}
