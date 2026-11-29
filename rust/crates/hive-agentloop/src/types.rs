//! Core agent-loop types.
//!
//! Parity: `framework/agent_loop/types.py` (`AgentSpec`, `AgentContext`,
//! `AgentResult`, `AgentReport`, `AgentProtocol`) and
//! `internals/types.py::TriggerEvent`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hive_llm::{LlmProvider, Tool};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::memory_reminders::{MemoryIndexProvider, MemoryModeProvider, MemoryRecallProvider};

/// Declarative definition of an agent's capabilities and configuration.
///
/// Parity: `types.py::AgentSpec`. `extra = "allow"` upstream is represented
/// by [`AgentSpec::extra`] so unknown spec keys round-trip.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AgentSpec {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default = "default_agent_type")]
    pub agent_type: String,
    #[serde(default)]
    pub input_keys: Vec<String>,
    #[serde(default)]
    pub output_keys: Vec<String>,
    #[serde(default)]
    pub nullable_output_keys: Vec<String>,
    #[serde(default)]
    pub report_schema: Map<String, Value>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default = "default_tool_access_policy")]
    pub tool_access_policy: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub routes: BTreeMap<String, String>,
    #[serde(default = "default_max_retries")]
    pub max_retries: i64,
    #[serde(default)]
    pub retry_on: Vec<String>,
    #[serde(default)]
    pub max_visits: i64,
    #[serde(default)]
    pub client_facing: bool,
    #[serde(default)]
    pub success_criteria: Option<String>,
    #[serde(default)]
    pub skip_judge: bool,
    #[serde(flatten, default)]
    pub extra: Map<String, Value>,
}

fn default_agent_type() -> String {
    "event_loop".to_string()
}

fn default_tool_access_policy() -> String {
    "explicit".to_string()
}

fn default_max_retries() -> i64 {
    3
}

impl Default for AgentSpec {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            agent_type: default_agent_type(),
            input_keys: Vec::new(),
            output_keys: Vec::new(),
            nullable_output_keys: Vec::new(),
            report_schema: Map::new(),
            system_prompt: None,
            tools: Vec::new(),
            tool_access_policy: default_tool_access_policy(),
            model: None,
            function: None,
            routes: BTreeMap::new(),
            max_retries: default_max_retries(),
            retry_on: Vec::new(),
            max_visits: 0,
            client_facing: false,
            success_criteria: None,
            skip_judge: false,
            extra: Map::new(),
        }
    }
}

impl AgentSpec {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            ..Self::default()
        }
    }

    /// Parity: `AgentSpec.is_queen`.
    pub fn is_queen(&self) -> bool {
        self.id == "queen"
    }

    /// Parity: `AgentSpec.supports_direct_user_io`.
    pub fn supports_direct_user_io(&self) -> bool {
        self.is_queen()
    }
}

/// Parity: `types.py::deprecated_client_facing_warning`.
pub fn deprecated_client_facing_warning(spec: &AgentSpec) -> Option<String> {
    if spec.client_facing && !spec.is_queen() {
        Some(format!(
            "Agent '{}' sets deprecated client_facing=True. Non-queen direct human I/O is no longer supported; route worker questions and approvals through queen escalation instead.",
            spec.id
        ))
    } else {
        None
    }
}

/// A framework-level trigger signal (timer tick or webhook hit).
///
/// Parity: `internals/types.py::TriggerEvent`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TriggerEvent {
    pub trigger_type: String,
    pub source_id: String,
    #[serde(default)]
    pub payload: Map<String, Value>,
    #[serde(default = "now_seconds")]
    pub timestamp: f64,
}

fn now_seconds() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64 / 1000.0
}

impl TriggerEvent {
    pub fn new(trigger_type: impl Into<String>, source_id: impl Into<String>) -> Self {
        Self {
            trigger_type: trigger_type.into(),
            source_id: source_id.into(),
            payload: Map::new(),
            timestamp: now_seconds(),
        }
    }
}

/// Everything an agent loop needs to execute.
///
/// Parity: `types.py::AgentContext`. Provider callbacks are Rust traits so
/// the loop never imports `framework.server` or `framework.agents`.
#[derive(Clone, Default)]
pub struct AgentContext {
    pub agent_id: String,
    pub agent_spec: AgentSpec,

    /// Insertion-ordered: upstream builds the initial user message by
    /// iterating `input_data.items()` (Python dict order), so an
    /// [`IndexMap`] preserves it (R-012).
    pub input_data: IndexMap<String, Value>,

    pub llm: Option<Arc<dyn LlmProvider>>,
    pub available_tools: Vec<Tool>,

    pub goal_context: String,
    pub goal: Option<Value>,

    pub max_tokens: i64,

    pub attempt: i64,
    pub max_attempts: i64,

    pub accounts_prompt: String,
    pub identity_prompt: String,
    pub narrative: String,
    pub memory_prompt: String,

    pub event_triggered: bool,

    pub execution_id: String,
    pub run_id: String,
    pub stream_id: String,

    pub session_id: Option<String>,
    pub colony_id: Option<String>,

    pub skills_catalog_prompt: String,
    pub protocols_prompt: String,
    pub skill_dirs: Vec<String>,

    /// Queen-only memory recall seam (`memory_recall.mode = "wait"`).
    pub memory_recall_provider: Option<Arc<dyn MemoryRecallProvider>>,
    /// Queen-only memory index seam (`memory_recall.mode = "index"`).
    pub memory_index_provider: Option<Arc<dyn MemoryIndexProvider>>,
    /// Reads the live recall mode; defaults to `index` when absent.
    pub memory_mode_provider: Option<Arc<dyn MemoryModeProvider>>,
    /// Queen-only turn-context packages (`turn_context_reminder.py`).
    pub turn_context_provider: Option<Arc<dyn crate::turn_context::TurnContextProvider>>,
}

impl AgentContext {
    pub fn new(agent_id: impl Into<String>, agent_spec: AgentSpec) -> Self {
        Self {
            agent_id: agent_id.into(),
            agent_spec,
            max_tokens: 4096,
            attempt: 1,
            max_attempts: 3,
            ..Self::default()
        }
    }

    /// Parity: `AgentContext.effective_run_id` (`None` when empty).
    pub fn effective_run_id(&self) -> Option<&str> {
        if self.run_id.is_empty() {
            None
        } else {
            Some(&self.run_id)
        }
    }

    /// Parity: `AgentContext.is_queen_stream`.
    pub fn is_queen_stream(&self) -> bool {
        self.stream_id == "queen" || self.agent_spec.is_queen()
    }

    /// Parity: `AgentContext.emits_client_io`.
    pub fn emits_client_io(&self) -> bool {
        self.is_queen_stream()
    }

    /// Parity: `AgentContext.supports_direct_user_io`.
    pub fn supports_direct_user_io(&self) -> bool {
        self.is_queen_stream() && !self.event_triggered
    }

    /// Replace `input_data`, recording insertion order (duplicate keys keep
    /// their first position; later values win).
    pub fn set_input_data<I, K, V>(&mut self, pairs: I)
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<Value>,
    {
        let mut map = IndexMap::new();
        for (key, value) in pairs {
            map.insert(key.into(), value.into());
        }
        self.input_data = map;
    }

    /// Missing-input validation shared by [`AgentProtocol::validate_input`].
    pub fn validate_input(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for key in &self.agent_spec.input_keys {
            if !self.input_data.contains_key(key) {
                errors.push(format!("Missing required input: {key}"));
            }
        }
        errors
    }
}

/// Output of an agent loop execution.
///
/// Parity: `types.py::AgentResult`.
#[derive(Clone, Debug, Default)]
pub struct AgentResult {
    pub success: bool,
    /// Insertion-ordered output map (Python dict semantics).
    pub output: Map<String, Value>,
    pub error: Option<String>,

    pub next_agent: Option<String>,
    pub route_reason: Option<String>,

    pub tokens_used: i64,
    pub latency_ms: i64,
    pub tool_calls_used: i64,

    pub validation_errors: Vec<String>,

    /// Conversation snapshot. Kept as the storage dicts (not a live
    /// [`crate::conversation::NodeConversation`]) so results are `Clone` and
    /// serializable; callers holding a live conversation should use
    /// [`AgentResult::with_conversation`].
    pub conversation: Option<Value>,

    /// Machine-readable reason the loop stopped; `"?"` means unset.
    pub exit_reason: String,
    pub reliability_stats: BTreeMap<String, i64>,
}

impl AgentResult {
    pub fn new(success: bool) -> Self {
        Self {
            success,
            output: Map::new(),
            exit_reason: "?".to_string(),
            ..Self::default()
        }
    }

    pub fn failure(error: impl Into<String>) -> Self {
        Self {
            success: false,
            error: Some(error.into()),
            exit_reason: "?".to_string(),
            ..Self::default()
        }
    }

    pub fn with_conversation(
        mut self,
        conversation: &crate::conversation::NodeConversation,
    ) -> Self {
        let parts: Vec<Value> = conversation
            .messages()
            .iter()
            .map(|message| message.to_storage_dict())
            .collect();
        self.conversation = Some(Value::Array(parts));
        self
    }

    /// Parity: `AgentResult.to_summary`.
    pub fn to_summary(&self) -> String {
        if !self.success {
            return match &self.error {
                Some(error) => format!("Failed: {error}"),
                None => "Failed: None".to_string(),
            };
        }
        if self.output.is_empty() {
            return "Completed (no output)".to_string();
        }
        let mut parts = vec![format!("Completed with {} outputs:", self.output.len())];
        for (key, value) in self.output.iter().take(5) {
            let text = python_str(value);
            let mut value_str: String = text.chars().take(100).collect();
            if text.chars().count() > 100 {
                value_str.push_str("...");
            }
            parts.push(format!("  - {key}: {value_str}"));
        }
        parts.join("\n")
    }
}

/// Python `str(value)` for the summary text.
fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// What an agent handed back when it called `report_to_parent`.
///
/// Parity: `types.py::AgentReport`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AgentReport {
    /// `success` | `partial` | `failed`.
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub data: Map<String, Value>,
}

/// Interface all agent implementations satisfy.
///
/// Parity: `types.py::AgentProtocol`.
#[async_trait]
pub trait AgentProtocol: Send + Sync {
    async fn execute(&self, ctx: &AgentContext) -> crate::error::AgentLoopResult<AgentResult>;

    fn validate_input(&self, ctx: &AgentContext) -> Vec<String> {
        ctx.validate_input()
    }
}

/// Free-function form of the default input validation.
pub fn validate_agent_input(ctx: &AgentContext) -> Vec<String> {
    ctx.validate_input()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: types.py::AgentSpec defaults
    #[test]
    fn spec_defaults_match_upstream() {
        let spec = AgentSpec::new("worker", "Worker", "does work");
        assert_eq!(spec.agent_type, "event_loop");
        assert_eq!(spec.tool_access_policy, "explicit");
        assert_eq!(spec.max_retries, 3);
        assert_eq!(spec.max_visits, 0);
        assert!(!spec.client_facing);
        assert!(!spec.skip_judge);
    }

    #[test]
    fn extra_spec_keys_round_trip() {
        let raw = json!({"id":"x","name":"X","description":"d","custom":7});
        let spec: AgentSpec = serde_json::from_value(raw).unwrap();
        assert_eq!(spec.extra.get("custom"), Some(&json!(7)));
        let back = serde_json::to_value(&spec).unwrap();
        assert_eq!(back["custom"], json!(7));
    }

    #[test]
    fn queen_and_direct_io_semantics() {
        let queen = AgentSpec::new("queen", "Queen", "q");
        assert!(queen.is_queen());
        assert!(queen.supports_direct_user_io());
        let mut ctx = AgentContext::new("queen", queen);
        assert!(ctx.is_queen_stream());
        assert!(ctx.emits_client_io());
        assert!(ctx.supports_direct_user_io());
        ctx.event_triggered = true;
        assert!(!ctx.supports_direct_user_io());
    }

    // Parity: types.py::AgentContext.effective_run_id
    #[test]
    fn effective_run_id_is_none_when_empty() {
        let mut ctx = AgentContext::default();
        assert_eq!(ctx.effective_run_id(), None);
        ctx.run_id = "run-1".into();
        assert_eq!(ctx.effective_run_id(), Some("run-1"));
    }

    // Parity: types.py::AgentResult.to_summary
    #[test]
    fn result_summary_matches_upstream_text() {
        let mut result = AgentResult::new(true);
        assert_eq!(result.to_summary(), "Completed (no output)");
        result.output.insert("answer".into(), json!("hello"));
        result.output.insert("count".into(), json!(3));
        assert_eq!(
            result.to_summary(),
            "Completed with 2 outputs:\n  - answer: hello\n  - count: 3"
        );
        let failed = AgentResult::failure("boom");
        assert_eq!(failed.to_summary(), "Failed: boom");
    }

    #[test]
    fn summary_truncates_by_chars_not_bytes() {
        let mut result = AgentResult::new(true);
        result.output.insert("text".into(), json!("汉".repeat(101)));
        let summary = result.to_summary();
        assert!(summary.contains("..."));
        // 100 characters of the CJK string are retained.
        assert_eq!(summary.matches('汉').count(), 100);
    }

    #[test]
    fn input_validation_reports_missing_keys() {
        let mut spec = AgentSpec::new("w", "W", "d");
        spec.input_keys = vec!["a".into(), "b".into()];
        let mut ctx = AgentContext::new("w", spec);
        ctx.set_input_data([("a", json!(1))]);
        assert_eq!(ctx.validate_input(), vec!["Missing required input: b"]);
    }

    #[test]
    fn deprecated_client_facing_warning_only_for_non_queen() {
        let mut spec = AgentSpec::new("w", "W", "d");
        spec.client_facing = true;
        assert!(deprecated_client_facing_warning(&spec).is_some());
        spec.id = "queen".into();
        assert!(deprecated_client_facing_warning(&spec).is_none());
    }
}
