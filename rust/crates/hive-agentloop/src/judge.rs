//! Judge interface and implicit-judge logic.
//!
//! Parity: `internals/types.py::{JudgeProtocol, JudgeVerdict}` and
//! `internals/judge_pipeline.py`. The conversation-aware quality gate
//! (`orchestrator.conversation_judge.evaluate_phase_completion`) is not
//! ported; when `success_criteria` is set and no custom judge is configured
//! the implicit output-key check still runs (reported as a gap).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::conversation::NodeConversation;
use crate::output::OutputAccumulator;
use crate::types::AgentSpec;

/// Judge decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum JudgeAction {
    Accept,
    #[default]
    Retry,
    Escalate,
}

impl JudgeAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "ACCEPT",
            Self::Retry => "RETRY",
            Self::Escalate => "ESCALATE",
        }
    }
}

/// Result of judge evaluation.
///
/// Parity: `internals/types.py::JudgeVerdict`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JudgeVerdict {
    pub action: JudgeAction,
    /// `None` = no evaluation happened (skip_judge/tool-continue);
    /// `Some("")` = evaluated without feedback; `Some(text)` = feedback.
    #[serde(default)]
    pub feedback: Option<String>,
}

impl JudgeVerdict {
    pub fn accept() -> Self {
        Self {
            action: JudgeAction::Accept,
            feedback: Some(String::new()),
        }
    }

    pub fn retry(feedback: Option<String>) -> Self {
        Self {
            action: JudgeAction::Retry,
            feedback,
        }
    }

    pub fn escalate(feedback: Option<String>) -> Self {
        Self {
            action: JudgeAction::Escalate,
            feedback,
        }
    }
}

/// Protocol for event-loop judges.
///
/// Parity: `internals/types.py::JudgeProtocol`.
#[async_trait]
pub trait JudgeProtocol: Send + Sync {
    async fn evaluate(&self, context: Map<String, Value>) -> JudgeVerdict;
}

/// Judge for subagent execution.
///
/// Parity: `internals/judge_pipeline.py::SubagentJudge`.
pub struct SubagentJudge {
    task: String,
    max_iterations: i64,
}

impl SubagentJudge {
    pub fn new(task: impl Into<String>, max_iterations: i64) -> Self {
        Self {
            task: task.into(),
            max_iterations,
        }
    }
}

#[async_trait]
impl JudgeProtocol for SubagentJudge {
    async fn evaluate(&self, context: Map<String, Value>) -> JudgeVerdict {
        let missing: Vec<String> = context
            .get("missing_keys")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if missing.is_empty() {
            return JudgeVerdict::accept();
        }
        let iteration = context
            .get("iteration")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let remaining = self.max_iterations - iteration - 1;
        let urgency = if remaining <= 3 {
            format!(
                "URGENT: Only {remaining} iterations left. Stop all other work and call set_output NOW for: {missing:?}"
            )
        } else if remaining <= self.max_iterations / 2 {
            format!(
                "WARNING: {remaining} iterations remaining. You must call set_output for: {missing:?}"
            )
        } else {
            format!("Missing output keys: {missing:?}. Use set_output to provide them.")
        };
        JudgeVerdict::retry(Some(format!("Your task: {}\n{urgency}", self.task)))
    }
}

/// Evaluate the current turn with the judge hierarchy.
///
/// Levels: short-circuits (mark_complete, skip_judge, tool-continue), custom
/// judge, implicit output-key judge. `feedback = None` means "not evaluated".
///
/// Parity: `internals/judge_pipeline.py::judge_turn`.
#[allow(clippy::too_many_arguments)]
pub async fn judge_turn(
    mark_complete: bool,
    judge: Option<&dyn JudgeProtocol>,
    spec: &AgentSpec,
    conversation: &NodeConversation,
    accumulator: &OutputAccumulator,
    assistant_text: &str,
    tool_results: &[Map<String, Value>],
    iteration: i64,
) -> JudgeVerdict {
    if mark_complete {
        return JudgeVerdict::accept();
    }
    if spec.skip_judge {
        return JudgeVerdict::retry(None);
    }

    if let Some(judge) = judge {
        let mut context = Map::new();
        context.insert(
            "assistant_text".into(),
            Value::String(assistant_text.into()),
        );
        context.insert(
            "tool_calls".into(),
            Value::Array(tool_results.iter().cloned().map(Value::Object).collect()),
        );
        context.insert(
            "output_accumulator".into(),
            Value::Object(accumulator.to_dict()),
        );
        context.insert("iteration".into(), Value::from(iteration));
        context.insert(
            "conversation_summary".into(),
            Value::String(conversation.export_summary()),
        );
        context.insert(
            "output_keys".into(),
            Value::Array(
                spec.output_keys
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        context.insert(
            "missing_keys".into(),
            Value::Array(
                accumulator
                    .missing_keys(Some(&spec.output_keys), Some(&spec.nullable_output_keys))
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        let verdict = judge.evaluate(context).await;
        if verdict.action == JudgeAction::Retry
            && verdict.feedback.as_deref().unwrap_or("").is_empty()
        {
            return JudgeVerdict::retry(Some("Custom judge returned RETRY.".into()));
        }
        return verdict;
    }

    // Real tool calls were made — let the agent keep working.
    if !tool_results.is_empty() {
        return JudgeVerdict::retry(None);
    }

    let missing =
        accumulator.missing_keys(Some(&spec.output_keys), Some(&spec.nullable_output_keys));
    if !missing.is_empty() {
        return JudgeVerdict::retry(Some(format!(
            "Task incomplete. Required outputs not yet produced: {missing:?}. Follow your system prompt instructions to complete the work."
        )));
    }

    let all_nullable = !spec.output_keys.is_empty()
        && spec
            .output_keys
            .iter()
            .all(|key| spec.nullable_output_keys.contains(key));
    let none_set = !spec
        .output_keys
        .iter()
        .any(|key| accumulator.get(key).is_some_and(|value| !value.is_null()));
    if all_nullable && none_set {
        return JudgeVerdict::retry(Some(format!(
            "No output keys have been set yet. Use set_output to set at least one of: {:?}",
            spec.output_keys
        )));
    }

    JudgeVerdict::accept()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LoopConfig;
    use crate::types::AgentSpec;
    use serde_json::json;

    fn conv() -> NodeConversation {
        NodeConversation::new("", &LoopConfig::default(), None, None, None)
    }

    // Parity: judge_pipeline.py::judge_turn short-circuits
    #[tokio::test]
    async fn short_circuits() {
        let spec = AgentSpec::default();
        let verdict = judge_turn(
            true,
            None,
            &spec,
            &conv(),
            &OutputAccumulator::new(),
            "",
            &[],
            0,
        )
        .await;
        assert_eq!(verdict.action, JudgeAction::Accept);

        let skip = AgentSpec {
            skip_judge: true,
            ..AgentSpec::default()
        };
        let verdict = judge_turn(
            false,
            None,
            &skip,
            &conv(),
            &OutputAccumulator::new(),
            "",
            &[],
            0,
        )
        .await;
        assert_eq!(verdict.action, JudgeAction::Retry);
        assert_eq!(verdict.feedback, None);

        let verdict = judge_turn(
            false,
            None,
            &spec,
            &conv(),
            &OutputAccumulator::new(),
            "",
            &[Map::new()],
            0,
        )
        .await;
        assert_eq!(verdict.action, JudgeAction::Retry);
        assert_eq!(verdict.feedback, None);
    }

    #[tokio::test]
    async fn implicit_judge_requires_output_keys() {
        let spec = AgentSpec {
            output_keys: vec!["answer".into()],
            ..AgentSpec::default()
        };
        let mut accumulator = OutputAccumulator::new();
        let verdict = judge_turn(false, None, &spec, &conv(), &accumulator, "text", &[], 0).await;
        assert_eq!(verdict.action, JudgeAction::Retry);
        assert!(
            verdict
                .feedback
                .unwrap()
                .contains("Required outputs not yet produced")
        );

        accumulator.set("answer", json!("42")).await;
        let verdict = judge_turn(false, None, &spec, &conv(), &accumulator, "text", &[], 0).await;
        assert_eq!(verdict.action, JudgeAction::Accept);
        assert_eq!(verdict.feedback.as_deref(), Some(""));
    }

    #[tokio::test]
    async fn all_nullable_none_set_retries() {
        let spec = AgentSpec {
            output_keys: vec!["a".into()],
            nullable_output_keys: vec!["a".into()],
            ..AgentSpec::default()
        };
        let verdict = judge_turn(
            false,
            None,
            &spec,
            &conv(),
            &OutputAccumulator::new(),
            "",
            &[],
            0,
        )
        .await;
        assert_eq!(verdict.action, JudgeAction::Retry);
        assert!(
            verdict
                .feedback
                .unwrap()
                .contains("No output keys have been set yet")
        );
    }

    struct FixedJudge(JudgeVerdict);

    #[async_trait]
    impl JudgeProtocol for FixedJudge {
        async fn evaluate(&self, _context: Map<String, Value>) -> JudgeVerdict {
            self.0.clone()
        }
    }

    #[tokio::test]
    async fn custom_judge_has_full_authority() {
        let judge = FixedJudge(JudgeVerdict::retry(Some(String::new())));
        let verdict = judge_turn(
            false,
            Some(&judge),
            &AgentSpec::default(),
            &conv(),
            &OutputAccumulator::new(),
            "",
            &[],
            0,
        )
        .await;
        assert_eq!(verdict.action, JudgeAction::Retry);
        assert_eq!(
            verdict.feedback.as_deref(),
            Some("Custom judge returned RETRY.")
        );
    }

    #[tokio::test]
    async fn subagent_judge_escalates_urgency() {
        let judge = SubagentJudge::new("do x", 10);
        let context = Map::from_iter([("missing_keys".to_string(), json!(["a"]))]);
        let verdict = judge.evaluate(context).await;
        assert_eq!(verdict.action, JudgeAction::Retry);
        assert!(verdict.feedback.unwrap().contains("Your task: do x"));
    }

    #[test]
    fn verdict_serializes_actions_uppercase() {
        let verdict = JudgeVerdict::escalate(Some("why".into()));
        let value = serde_json::to_value(&verdict).unwrap();
        assert_eq!(value["action"], json!("ESCALATE"));
        let back: JudgeVerdict = serde_json::from_value(value).unwrap();
        assert_eq!(back.action, JudgeAction::Escalate);
    }
}
