//! `emit_*` convenience publishers.
//!
//! Parity: `framework/host/event_bus.py` (CONVENIENCE PUBLISHERS) and
//! `go_hive/go-hive/internal/eventbus/emit.go`. Payload key order matches
//! upstream where consumers depend on it. These signatures deliberately
//! mirror Python's keyword arguments.

#![allow(clippy::too_many_arguments)]

use serde_json::{Map, Value};

use crate::bus::EventBus;
use crate::event_type::EventType;

/// Payload of [`EventBus::emit_llm_turn_complete`].
#[derive(Clone, Debug, Default)]
pub struct LlmTurnComplete {
    /// Provider stop reason.
    pub stop_reason: String,
    /// Model identifier.
    pub model: String,
    /// Prompt tokens.
    pub input_tokens: i64,
    /// Completion tokens.
    pub output_tokens: i64,
    /// Cache-read tokens (a subset of `input_tokens`).
    pub cached_tokens: i64,
    /// Cache-write tokens (a subset of `input_tokens`).
    pub cache_creation_tokens: i64,
    /// USD cost for the turn (0.0 = unreported).
    pub cost_usd: f64,
    /// Hive credits, omitted when `None`.
    pub credits: Option<f64>,
    /// Execution id.
    pub execution_id: Option<String>,
    /// Loop iteration.
    pub iteration: Option<i64>,
    /// Static-system-block fingerprint.
    pub system_prefix_sha: Option<String>,
    /// Dynamic-suffix fingerprint.
    pub system_suffix_sha: Option<String>,
    /// Rolling cache breakpoint index.
    pub history_anchor_idx: Option<i64>,
    /// Messages sent this turn.
    pub message_count: Option<i64>,
}

/// Payload of [`EventBus::emit_colony_suggestion_requested`].
#[derive(Clone, Debug, Default)]
pub struct ColonySuggestion {
    /// Proposed colony id (required).
    pub colony_id: String,
    /// Optional rationale.
    pub reason: Option<String>,
    /// Source session id (DM fork flow).
    pub source_session_id: Option<String>,
    /// `colony` for the pivot flow, unset/`independent` for DM.
    pub source_phase: Option<String>,
    /// Colony goal.
    pub goal: Option<String>,
    /// Read-only handoff text.
    pub handoff: Option<String>,
    /// Number of tasks to create.
    pub task_count: Option<i64>,
}

fn object<I>(pairs: I) -> Map<String, Value>
where
    I: IntoIterator<Item = (&'static str, Value)>,
{
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

fn or_empty(map: Option<Map<String, Value>>) -> Value {
    Value::Object(map.unwrap_or_default())
}

fn optional_text(value: Option<String>) -> Value {
    match value {
        Some(text) => Value::String(text),
        None => Value::Null,
    }
}

impl EventBus {
    /// `execution_started`.
    pub async fn emit_execution_started(
        &self,
        stream_id: &str,
        execution_id: &str,
        input_data: Option<Map<String, Value>>,
        correlation_id: Option<String>,
        run_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ExecutionStarted, stream_id);
        event.execution_id = Some(execution_id.to_string());
        event.data = object([("input", or_empty(input_data))]);
        event.correlation_id = correlation_id;
        event.run_id = run_id;
        self.publish(event).await;
    }

    /// `execution_completed`.
    pub async fn emit_execution_completed(
        &self,
        stream_id: &str,
        execution_id: &str,
        output: Option<Map<String, Value>>,
        correlation_id: Option<String>,
        run_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ExecutionCompleted, stream_id);
        event.execution_id = Some(execution_id.to_string());
        event.data = object([("output", or_empty(output))]);
        event.correlation_id = correlation_id;
        event.run_id = run_id;
        self.publish(event).await;
    }

    /// `execution_failed`.
    pub async fn emit_execution_failed(
        &self,
        stream_id: &str,
        execution_id: &str,
        error: &str,
        correlation_id: Option<String>,
        run_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ExecutionFailed, stream_id);
        event.execution_id = Some(execution_id.to_string());
        event.data = object([("error", Value::String(error.to_string()))]);
        event.correlation_id = correlation_id;
        event.run_id = run_id;
        self.publish(event).await;
    }

    /// `payment_required` (billing gate). `upstream_status = None` keeps the
    /// upstream default of 402; an empty message keeps the default text.
    pub async fn emit_payment_required(
        &self,
        stream_id: &str,
        execution_id: Option<String>,
        message: Option<String>,
        upstream_status: Option<i64>,
        correlation_id: Option<String>,
        run_id: Option<String>,
    ) {
        let message = message
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "LLM provider returned payment required.".to_string());
        let mut event = self.make_event(EventType::PaymentRequired, stream_id);
        event.execution_id = execution_id;
        event.data = object([
            ("message", Value::String(message)),
            (
                "upstream_status",
                Value::from(upstream_status.unwrap_or(402)),
            ),
        ]);
        event.correlation_id = correlation_id;
        event.run_id = run_id;
        self.publish(event).await;
    }

    /// `goal_progress`.
    pub async fn emit_goal_progress(
        &self,
        stream_id: &str,
        progress: f64,
        criteria_status: Map<String, Value>,
    ) {
        let mut event = self.make_event(EventType::GoalProgress, stream_id);
        event.data = object([
            ("progress", Value::from(progress)),
            ("criteria_status", Value::Object(criteria_status)),
        ]);
        self.publish(event).await;
    }

    /// `constraint_violation`.
    pub async fn emit_constraint_violation(
        &self,
        stream_id: &str,
        execution_id: &str,
        constraint_id: &str,
        description: &str,
    ) {
        let mut event = self.make_event(EventType::ConstraintViolation, stream_id);
        event.execution_id = Some(execution_id.to_string());
        event.data = object([
            ("constraint_id", Value::String(constraint_id.to_string())),
            ("description", Value::String(description.to_string())),
        ]);
        self.publish(event).await;
    }

    /// `state_changed`.
    pub async fn emit_state_changed(
        &self,
        stream_id: &str,
        execution_id: &str,
        key: &str,
        old_value: Value,
        new_value: Value,
        scope: &str,
    ) {
        let mut event = self.make_event(EventType::StateChanged, stream_id);
        event.execution_id = Some(execution_id.to_string());
        event.data = object([
            ("key", Value::String(key.to_string())),
            ("old_value", old_value),
            ("new_value", new_value),
            ("scope", Value::String(scope.to_string())),
        ]);
        self.publish(event).await;
    }

    /// `node_loop_started`.
    pub async fn emit_node_loop_started(
        &self,
        stream_id: &str,
        node_id: &str,
        execution_id: Option<String>,
        max_iterations: Option<i64>,
    ) {
        let mut event = self.make_event(EventType::NodeLoopStarted, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([(
            "max_iterations",
            max_iterations.map_or(Value::Null, Value::from),
        )]);
        self.publish(event).await;
    }

    /// `node_loop_iteration`.
    pub async fn emit_node_loop_iteration(
        &self,
        stream_id: &str,
        node_id: &str,
        iteration: i64,
        execution_id: Option<String>,
        extra_data: Option<Map<String, Value>>,
    ) {
        let mut event = self.make_event(EventType::NodeLoopIteration, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = object([("iteration", Value::from(iteration))]);
        if let Some(extra) = extra_data {
            for (key, value) in extra {
                data.insert(key, value);
            }
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `node_loop_completed`.
    pub async fn emit_node_loop_completed(
        &self,
        stream_id: &str,
        node_id: &str,
        iterations: i64,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::NodeLoopCompleted, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([("iterations", Value::from(iterations))]);
        self.publish(event).await;
    }

    /// `llm_text_delta`.
    pub async fn emit_llm_text_delta(
        &self,
        stream_id: &str,
        node_id: &str,
        content: &str,
        snapshot: &str,
        execution_id: Option<String>,
        inner_turn: i64,
    ) {
        let mut event = self.make_event(EventType::LlmTextDelta, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("content", Value::String(content.to_string())),
            ("snapshot", Value::String(snapshot.to_string())),
            ("inner_turn", Value::from(inner_turn)),
        ]);
        self.publish(event).await;
    }

    /// `llm_reasoning_delta`.
    pub async fn emit_llm_reasoning_delta(
        &self,
        stream_id: &str,
        node_id: &str,
        content: &str,
        execution_id: Option<String>,
        iteration: Option<i64>,
        inner_turn: i64,
        snapshot: Option<String>,
    ) {
        let mut event = self.make_event(EventType::LlmReasoningDelta, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = object([
            ("content", Value::String(content.to_string())),
            ("inner_turn", Value::from(inner_turn)),
        ]);
        if let Some(iteration) = iteration {
            data.insert("iteration".to_string(), Value::from(iteration));
        }
        if let Some(snapshot) = snapshot {
            data.insert("snapshot".to_string(), Value::String(snapshot));
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `llm_turn_complete`.
    pub async fn emit_llm_turn_complete(
        &self,
        stream_id: &str,
        node_id: &str,
        turn: LlmTurnComplete,
    ) {
        let mut event = self.make_event(EventType::LlmTurnComplete, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = turn.execution_id;
        let mut data = object([
            ("stop_reason", Value::String(turn.stop_reason)),
            ("model", Value::String(turn.model)),
            ("input_tokens", Value::from(turn.input_tokens)),
            ("output_tokens", Value::from(turn.output_tokens)),
            ("cached_tokens", Value::from(turn.cached_tokens)),
            (
                "cache_creation_tokens",
                Value::from(turn.cache_creation_tokens),
            ),
            ("cost_usd", Value::from(turn.cost_usd)),
        ]);
        if let Some(credits) = turn.credits {
            data.insert("credits".to_string(), Value::from(credits));
        }
        if let Some(iteration) = turn.iteration {
            data.insert("iteration".to_string(), Value::from(iteration));
        }
        if let Some(sha) = turn.system_prefix_sha {
            data.insert("system_prefix_sha".to_string(), Value::String(sha));
        }
        if let Some(sha) = turn.system_suffix_sha {
            data.insert("system_suffix_sha".to_string(), Value::String(sha));
        }
        if let Some(index) = turn.history_anchor_idx {
            data.insert("history_anchor_idx".to_string(), Value::from(index));
        }
        if let Some(count) = turn.message_count {
            data.insert("message_count".to_string(), Value::from(count));
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `tool_call_started`.
    pub async fn emit_tool_call_started(
        &self,
        stream_id: &str,
        node_id: &str,
        tool_use_id: &str,
        tool_name: &str,
        tool_input: Option<Map<String, Value>>,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ToolCallStarted, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("tool_use_id", Value::String(tool_use_id.to_string())),
            ("tool_name", Value::String(tool_name.to_string())),
            ("tool_input", or_empty(tool_input)),
        ]);
        self.publish(event).await;
    }

    /// `tool_call_completed`.
    pub async fn emit_tool_call_completed(
        &self,
        stream_id: &str,
        node_id: &str,
        tool_use_id: &str,
        tool_name: &str,
        result: &str,
        is_error: bool,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ToolCallCompleted, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("tool_use_id", Value::String(tool_use_id.to_string())),
            ("tool_name", Value::String(tool_name.to_string())),
            ("result", Value::String(result.to_string())),
            ("is_error", Value::Bool(is_error)),
        ]);
        self.publish(event).await;
    }

    /// `client_output_delta`.
    pub async fn emit_client_output_delta(
        &self,
        stream_id: &str,
        node_id: &str,
        content: &str,
        snapshot: &str,
        execution_id: Option<String>,
        iteration: Option<i64>,
        inner_turn: i64,
    ) {
        let mut event = self.make_event(EventType::ClientOutputDelta, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = object([
            ("content", Value::String(content.to_string())),
            ("snapshot", Value::String(snapshot.to_string())),
            ("inner_turn", Value::from(inner_turn)),
        ]);
        if let Some(iteration) = iteration {
            data.insert("iteration".to_string(), Value::from(iteration));
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `client_reasoning`.
    pub async fn emit_client_reasoning(
        &self,
        stream_id: &str,
        node_id: &str,
        reasoning: &str,
        execution_id: Option<String>,
        iteration: Option<i64>,
        inner_turn: i64,
    ) {
        let mut event = self.make_event(EventType::ClientReasoning, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = object([
            ("reasoning", Value::String(reasoning.to_string())),
            ("inner_turn", Value::from(inner_turn)),
        ]);
        if let Some(iteration) = iteration {
            data.insert("iteration".to_string(), Value::from(iteration));
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `client_input_requested`.
    pub async fn emit_client_input_requested(
        &self,
        stream_id: &str,
        node_id: &str,
        execution_id: Option<String>,
        questions: Option<Vec<Value>>,
        park_reason: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ClientInputRequested, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = Map::new();
        if let Some(questions) = questions.filter(|questions| !questions.is_empty()) {
            data.insert("questions".to_string(), Value::Array(questions));
        }
        if let Some(park_reason) = park_reason.filter(|reason| !reason.is_empty()) {
            data.insert("park_reason".to_string(), Value::String(park_reason));
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `client_credential_form_requested`.
    pub async fn emit_credential_form_requested(
        &self,
        stream_id: &str,
        node_id: &str,
        execution_id: Option<String>,
        form: Map<String, Value>,
    ) {
        let mut event = self.make_event(EventType::ClientCredentialFormRequested, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = form;
        self.publish(event).await;
    }

    /// `client_input_committed`.
    pub async fn emit_client_input_committed(
        &self,
        stream_id: &str,
        node_id: &str,
        execution_id: Option<String>,
        seq: i64,
        correlation_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ClientInputCommitted, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.correlation_id = correlation_id;
        event.data = object([("seq", Value::from(seq))]);
        self.publish(event).await;
    }

    /// `colony_suggestion_requested`.
    pub async fn emit_colony_suggestion_requested(
        &self,
        stream_id: &str,
        node_id: &str,
        execution_id: Option<String>,
        suggestion: ColonySuggestion,
    ) {
        let mut event = self.make_event(EventType::ColonySuggestionRequested, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = object([("colony_id", Value::String(suggestion.colony_id))]);
        for (key, value) in [
            ("reason", suggestion.reason),
            ("source_session_id", suggestion.source_session_id),
            ("source_phase", suggestion.source_phase),
            ("goal", suggestion.goal),
            ("handoff", suggestion.handoff),
        ] {
            if let Some(text) = value.filter(|text| !text.is_empty()) {
                data.insert(key.to_string(), Value::String(text));
            }
        }
        if let Some(count) = suggestion.task_count {
            data.insert("task_count".to_string(), Value::from(count));
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `node_internal_output`.
    pub async fn emit_node_internal_output(
        &self,
        stream_id: &str,
        node_id: &str,
        content: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::NodeInternalOutput, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([("content", Value::String(content.to_string()))]);
        self.publish(event).await;
    }

    /// `node_stalled`.
    pub async fn emit_node_stalled(
        &self,
        stream_id: &str,
        node_id: &str,
        reason: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::NodeStalled, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([("reason", Value::String(reason.to_string()))]);
        self.publish(event).await;
    }

    /// `node_tool_doom_loop`.
    pub async fn emit_tool_doom_loop(
        &self,
        stream_id: &str,
        node_id: &str,
        description: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::NodeToolDoomLoop, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([("description", Value::String(description.to_string()))]);
        self.publish(event).await;
    }

    /// `node_input_blocked`.
    pub async fn emit_node_input_blocked(
        &self,
        stream_id: &str,
        node_id: &str,
        prompt: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::NodeInputBlocked, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([("prompt", Value::String(prompt.to_string()))]);
        self.publish(event).await;
    }

    /// `judge_verdict`.
    pub async fn emit_judge_verdict(
        &self,
        stream_id: &str,
        node_id: &str,
        action: &str,
        feedback: &str,
        judge_type: &str,
        iteration: i64,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::JudgeVerdict, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("action", Value::String(action.to_string())),
            ("feedback", Value::String(feedback.to_string())),
            ("judge_type", Value::String(judge_type.to_string())),
            ("iteration", Value::from(iteration)),
        ]);
        self.publish(event).await;
    }

    /// `node_retry`.
    pub async fn emit_node_retry(
        &self,
        stream_id: &str,
        node_id: &str,
        retry_count: i64,
        max_retries: i64,
        error: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::NodeRetry, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("retry_count", Value::from(retry_count)),
            ("max_retries", Value::from(max_retries)),
            ("error", Value::String(error.to_string())),
        ]);
        self.publish(event).await;
    }

    /// `stream_ttft_exceeded`.
    pub async fn emit_stream_ttft_exceeded(
        &self,
        stream_id: &str,
        node_id: &str,
        ttft_seconds: f64,
        limit_seconds: f64,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::StreamTtftExceeded, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("ttft_seconds", Value::from(ttft_seconds)),
            ("limit_seconds", Value::from(limit_seconds)),
        ]);
        self.publish(event).await;
    }

    /// `stream_inactive`.
    pub async fn emit_stream_inactive(
        &self,
        stream_id: &str,
        node_id: &str,
        idle_seconds: f64,
        limit_seconds: f64,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::StreamInactive, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("idle_seconds", Value::from(idle_seconds)),
            ("limit_seconds", Value::from(limit_seconds)),
        ]);
        self.publish(event).await;
    }

    /// `loop_state_changed` — the loop's authoritative activity announcement.
    pub async fn emit_loop_state_changed(
        &self,
        stream_id: &str,
        node_id: &str,
        activity: &str,
        execution_id: Option<String>,
        park_reason: Option<String>,
        interrupt_cause: Option<String>,
        questions: Option<Vec<Value>>,
    ) {
        let mut event = self.make_event(EventType::LoopStateChanged, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("activity", Value::String(activity.to_string())),
            ("park_reason", optional_text(park_reason)),
            ("interrupt_cause", optional_text(interrupt_cause)),
            (
                "questions",
                questions
                    .filter(|questions| !questions.is_empty())
                    .map_or(Value::Null, Value::Array),
            ),
        ]);
        self.publish(event).await;
    }

    /// `stream_nudge_sent`.
    pub async fn emit_stream_nudge_sent(
        &self,
        stream_id: &str,
        node_id: &str,
        reason: &str,
        nudge_count: i64,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::StreamNudgeSent, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("reason", Value::String(reason.to_string())),
            ("nudge_count", Value::from(nudge_count)),
        ]);
        self.publish(event).await;
    }

    /// `reminder_injected`.
    pub async fn emit_reminder_injected(
        &self,
        stream_id: &str,
        node_id: &str,
        source: &str,
        detail: &str,
        meta: Option<Map<String, Value>>,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ReminderInjected, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("source", Value::String(source.to_string())),
            ("detail", Value::String(detail.to_string())),
            ("meta", or_empty(meta)),
        ]);
        self.publish(event).await;
    }

    /// `tool_call_replay_detected`.
    pub async fn emit_tool_call_replay_detected(
        &self,
        stream_id: &str,
        node_id: &str,
        tool_name: &str,
        prior_seq: i64,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ToolCallReplayDetected, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("tool_name", Value::String(tool_name.to_string())),
            ("prior_seq", Value::from(prior_seq)),
        ]);
        self.publish(event).await;
    }

    /// `worker_completed`.
    pub async fn emit_worker_completed(
        &self,
        stream_id: &str,
        node_id: &str,
        worker_id: &str,
        success: bool,
        output: Map<String, Value>,
        activations: Option<Vec<Value>>,
        execution_id: Option<String>,
        extra_data: Option<Map<String, Value>>,
    ) {
        let mut event = self.make_event(EventType::WorkerCompleted, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        let mut data = object([
            ("worker_id", Value::String(worker_id.to_string())),
            ("success", Value::Bool(success)),
            ("output", Value::Object(output)),
            ("activations", Value::Array(activations.unwrap_or_default())),
        ]);
        if let Some(extra) = extra_data {
            for (key, value) in extra {
                data.insert(key, value);
            }
        }
        event.data = data;
        self.publish(event).await;
    }

    /// `worker_failed`.
    pub async fn emit_worker_failed(
        &self,
        stream_id: &str,
        node_id: &str,
        worker_id: &str,
        error: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::WorkerFailed, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("worker_id", Value::String(worker_id.to_string())),
            ("error", Value::String(error.to_string())),
        ]);
        self.publish(event).await;
    }

    /// `execution_paused`.
    pub async fn emit_execution_paused(
        &self,
        stream_id: &str,
        node_id: &str,
        reason: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ExecutionPaused, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([("reason", Value::String(reason.to_string()))]);
        self.publish(event).await;
    }

    /// `execution_resumed`.
    pub async fn emit_execution_resumed(
        &self,
        stream_id: &str,
        node_id: &str,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::ExecutionResumed, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = Map::new();
        self.publish(event).await;
    }

    /// `webhook_received`.
    pub async fn emit_webhook_received(
        &self,
        source_id: &str,
        path: &str,
        method: &str,
        headers: Map<String, Value>,
        payload: Value,
        query_params: Map<String, Value>,
    ) {
        let mut event = self.make_event(EventType::WebhookReceived, source_id);
        event.data = object([
            ("path", Value::String(path.to_string())),
            ("method", Value::String(method.to_string())),
            ("headers", Value::Object(headers)),
            ("payload", payload),
            ("query_params", Value::Object(query_params)),
        ]);
        self.publish(event).await;
    }

    /// `escalation_requested`.
    pub async fn emit_escalation_requested(
        &self,
        stream_id: &str,
        node_id: &str,
        reason: &str,
        context: &str,
        execution_id: Option<String>,
        request_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::EscalationRequested, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("request_id", optional_text(request_id)),
            ("reason", Value::String(reason.to_string())),
            ("context", Value::String(context.to_string())),
        ]);
        self.publish(event).await;
    }

    /// `subagent_report`.
    pub async fn emit_subagent_report(
        &self,
        stream_id: &str,
        node_id: &str,
        subagent_id: &str,
        message: &str,
        data: Option<Map<String, Value>>,
        execution_id: Option<String>,
    ) {
        let mut event = self.make_event(EventType::SubagentReport, stream_id);
        event.node_id = Some(node_id.to_string());
        event.execution_id = execution_id;
        event.data = object([
            ("subagent_id", Value::String(subagent_id.to_string())),
            ("message", Value::String(message.to_string())),
            ("data", data.map_or(Value::Null, Value::Object)),
        ]);
        self.publish(event).await;
    }
}
