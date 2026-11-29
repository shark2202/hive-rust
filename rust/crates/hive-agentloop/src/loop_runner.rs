//! The multi-turn agent loop.
//!
//! Parity: `framework/agent_loop/agent_loop.py::AgentLoop.execute` /
//! `_execute_impl` / `_run_turn_loop`, reduced to the deterministic core:
//! stream a completion, project the assistant turn, execute its tool calls,
//! feed results back, judge, repeat; stop on acceptance, max iterations,
//! cancellation, doom loop, or stall.
//!
//! External effects are injected (ADR-012): [`hive_llm::LlmProvider`] for
//! streaming, [`ToolExecutor`] for tools, [`LoopEmitter`] for events,
//! [`Compactor`] for LLM summaries, and [`ReportSink`] for `report_to_parent`.
//! The default emitter is [`NullEmitter`]; tests script every one.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use hive_eventbus::{EventBus, LlmTurnComplete};
use hive_llm::{CompletionRequest, LlmProvider, StreamEvent, Tool, ToolResult};
use serde_json::{Map, Value};

use crate::compaction::{
    MAX_VERBATIM_CLIENT_MESSAGES, microcompact, truncate_oversized_user_messages,
};
use crate::config::LoopConfig;
use crate::conversation::{Message, MessageRole, NodeConversation};
use crate::cursor::{restore, write_cursor};
use crate::error::AgentLoopResult;
use crate::judge::{JudgeAction, JudgeProtocol, judge_turn};
use crate::output::OutputAccumulator;
use crate::prompting::build_system_prompt_parts_for_context;
use crate::reminders::{
    LoopActivity, Placement, Reminder, ReminderHub, ReminderPoint, wrap_reminder,
};
use crate::stall::{canonical_json, is_stalled, is_tool_doom_loop};
use crate::store::{ConversationStore, StoreResult};
use crate::tool_input::coerce_tool_input;
use crate::tool_result::{next_spill_filename, restore_spill_counter, truncate_tool_result};
use crate::types::{AgentContext, AgentReport, AgentResult, AgentSpec};

/// `set_output` is withdrawn upstream; the loop surfaces the same error.
pub const SET_OUTPUT_WITHDRAWN: &str =
    "set_output is no longer available. Report your results via conversation instead.";

/// Terminal tools allowed during a grace wind-down.
pub const GRACE_TERMINAL_TOOLS: &[&str] = &["report_to_parent", "tracker_upsert", "task_update"];

const REPLAY_STEER: &str = "[replay] This exact call already succeeded in a recent turn. Confirm you need to repeat it before relying on the result.\n\n";

/// A streamed tool call awaiting dispatch.
#[derive(Clone, Debug)]
struct ToolCallEvent {
    tool_use_id: String,
    tool_name: String,
    tool_input: Map<String, Value>,
}

/// Events published by the loop.
///
/// Parity: the `_publish_*` helpers in `agent_loop.py` and
/// `internals/event_publishing.py`.
#[derive(Clone, Debug, PartialEq)]
pub enum LoopEvent {
    LoopStarted {
        max_iterations: i64,
    },
    IterationStarted {
        iteration: i64,
        inner_turn: i64,
    },
    AssistantText {
        content: String,
        snapshot: String,
        iteration: i64,
        inner_turn: i64,
    },
    ReasoningDelta {
        content: String,
        snapshot: String,
    },
    ToolCallStarted {
        tool_use_id: String,
        tool_name: String,
        tool_input: Map<String, Value>,
    },
    ToolCallCompleted {
        tool_use_id: String,
        tool_name: String,
        content: String,
        is_error: bool,
    },
    LlmTurnComplete {
        stop_reason: String,
        model: String,
        input_tokens: i64,
        output_tokens: i64,
        cached_tokens: i64,
        cache_creation_tokens: i64,
        cost_usd: f64,
        iteration: i64,
        inner_turn: i64,
    },
    ReminderInjected {
        point: ReminderPoint,
        body: String,
    },
    ContextCompacted {
        before_tokens: i64,
        after_tokens: i64,
    },
    JudgeVerdict {
        action: JudgeAction,
        feedback: Option<String>,
        iteration: i64,
    },
    ActivityChanged {
        activity: LoopActivity,
    },
    LoopCompleted {
        iterations: i64,
    },
}

impl LoopEvent {
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::LoopStarted { .. } => "node_loop_started",
            Self::IterationStarted { .. } => "node_loop_iteration",
            Self::AssistantText { .. } => "llm_text_delta",
            Self::ReasoningDelta { .. } => "llm_reasoning_delta",
            Self::ToolCallStarted { .. } => "tool_call_started",
            Self::ToolCallCompleted { .. } => "tool_call_completed",
            Self::LlmTurnComplete { .. } => "llm_turn_complete",
            Self::ReminderInjected { .. } => "reminder_injected",
            Self::ContextCompacted { .. } => "context_compacted",
            Self::JudgeVerdict { .. } => "judge_verdict",
            Self::ActivityChanged { .. } => "loop_state_changed",
            Self::LoopCompleted { .. } => "node_loop_completed",
        }
    }
}

/// Receives loop progress. Implementations must be cheap and non-panicking;
/// publication is best-effort, exactly like upstream's event bus.
#[async_trait]
pub trait LoopEmitter: Send + Sync {
    async fn emit(&self, event: LoopEvent);
}

/// Discards every event (default).
#[derive(Debug, Default, Clone, Copy)]
pub struct NullEmitter;

#[async_trait]
impl LoopEmitter for NullEmitter {
    async fn emit(&self, _event: LoopEvent) {}
}

/// Adapter publishing loop progress to `hive-eventbus`.
pub struct EventBusEmitter {
    bus: Arc<EventBus>,
    stream_id: String,
    node_id: String,
    execution_id: Option<String>,
}

impl EventBusEmitter {
    pub fn new(
        bus: Arc<EventBus>,
        stream_id: impl Into<String>,
        node_id: impl Into<String>,
        execution_id: impl Into<String>,
    ) -> Self {
        let execution_id = execution_id.into();
        Self {
            bus,
            stream_id: stream_id.into(),
            node_id: node_id.into(),
            execution_id: if execution_id.is_empty() {
                None
            } else {
                Some(execution_id)
            },
        }
    }
}

#[async_trait]
impl LoopEmitter for EventBusEmitter {
    async fn emit(&self, event: LoopEvent) {
        let stream = self.stream_id.as_str();
        let node = self.node_id.as_str();
        let execution = self.execution_id.clone();
        match event {
            LoopEvent::LoopStarted { max_iterations } => {
                self.bus
                    .emit_node_loop_started(stream, node, execution, Some(max_iterations))
                    .await;
            }
            LoopEvent::IterationStarted { iteration, .. } => {
                self.bus
                    .emit_node_loop_iteration(stream, node, iteration, execution, None)
                    .await;
            }
            LoopEvent::AssistantText {
                content,
                snapshot,
                inner_turn,
                ..
            } => {
                self.bus
                    .emit_llm_text_delta(stream, node, &content, &snapshot, execution, inner_turn)
                    .await;
            }
            LoopEvent::ReasoningDelta { content, snapshot } => {
                let snapshot = if snapshot.is_empty() {
                    None
                } else {
                    Some(snapshot)
                };
                self.bus
                    .emit_llm_reasoning_delta(stream, node, &content, execution, None, 0, snapshot)
                    .await;
            }
            LoopEvent::ToolCallStarted {
                tool_use_id,
                tool_name,
                tool_input,
            } => {
                self.bus
                    .emit_tool_call_started(
                        stream,
                        node,
                        &tool_use_id,
                        &tool_name,
                        Some(tool_input),
                        execution,
                    )
                    .await;
            }
            LoopEvent::ToolCallCompleted {
                tool_use_id,
                tool_name,
                content,
                is_error,
            } => {
                self.bus
                    .emit_tool_call_completed(
                        stream,
                        node,
                        &tool_use_id,
                        &tool_name,
                        &content,
                        is_error,
                        execution,
                    )
                    .await;
            }
            LoopEvent::LlmTurnComplete {
                stop_reason,
                model,
                input_tokens,
                output_tokens,
                cached_tokens,
                cache_creation_tokens,
                cost_usd,
                iteration,
                ..
            } => {
                let turn = LlmTurnComplete {
                    stop_reason,
                    model,
                    input_tokens,
                    output_tokens,
                    cached_tokens,
                    cache_creation_tokens,
                    cost_usd,
                    credits: None,
                    execution_id: execution,
                    iteration: Some(iteration),
                    system_prefix_sha: None,
                    system_suffix_sha: None,
                    history_anchor_idx: None,
                    message_count: None,
                };
                self.bus.emit_llm_turn_complete(stream, node, turn).await;
            }
            LoopEvent::ReminderInjected { point, body } => {
                let mut meta = Map::new();
                meta.insert(
                    "point".into(),
                    Value::String(format!("{point:?}").to_lowercase()),
                );
                self.bus
                    .emit_reminder_injected(stream, node, "reminder", &body, Some(meta), execution)
                    .await;
            }
            LoopEvent::ContextCompacted {
                before_tokens,
                after_tokens,
            } => {
                let mut event = hive_eventbus::AgentEvent::new(
                    hive_eventbus::EventType::ContextCompacted,
                    stream,
                );
                event.node_id = Some(node.to_string());
                event.execution_id = execution;
                event
                    .data
                    .insert("tokens_before".into(), Value::from(before_tokens));
                event
                    .data
                    .insert("tokens_after".into(), Value::from(after_tokens));
                self.bus.publish(event).await;
            }
            LoopEvent::JudgeVerdict {
                action,
                feedback,
                iteration,
            } => {
                self.bus
                    .emit_judge_verdict(
                        stream,
                        node,
                        action.as_str(),
                        feedback.as_deref().unwrap_or(""),
                        "implicit",
                        iteration,
                        execution,
                    )
                    .await;
            }
            LoopEvent::ActivityChanged { activity } => {
                let activity = match activity {
                    LoopActivity::Executing => "executing",
                    LoopActivity::AwaitingUser => "awaiting_user",
                    LoopActivity::Interrupted => "interrupted",
                };
                self.bus
                    .emit_loop_state_changed(stream, node, activity, execution, None, None, None)
                    .await;
            }
            LoopEvent::LoopCompleted { iterations } => {
                self.bus
                    .emit_node_loop_completed(stream, node, iterations, execution)
                    .await;
            }
        }
    }
}

/// Executes one tool call.
///
/// Parity: `agent_loop.py::_execute_tool` and
/// `internals/tool_result_handler.py::execute_tool` (the executor is the
/// caller's seam; timeouts are the executor's responsibility here).
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    async fn execute(
        &self,
        tool_use_id: &str,
        tool_name: &str,
        tool_input: &Map<String, Value>,
    ) -> AgentLoopResult<ToolResult>;
}

/// Optional LLM-backed compaction summarizer.
#[async_trait]
pub trait Compactor: Send + Sync {
    async fn summarize(
        &self,
        messages: &[Message],
        target_chars: usize,
        max_context_tokens: i64,
    ) -> Option<String>;
}

/// Receives `report_to_parent` payloads.
pub type ReportSink = Arc<dyn Fn(AgentReport) + Send + Sync>;

/// The event loop.
///
/// Parity: `agent_loop.py::AgentLoop`. Construct with [`AgentLoop::new`] and
/// chain the `with_*` seams.
pub struct AgentLoop {
    config: LoopConfig,
    conversation_store: Option<Arc<dyn ConversationStore>>,
    tool_executor: Option<Arc<dyn ToolExecutor>>,
    judge: Option<Arc<dyn JudgeProtocol>>,
    compactor: Option<Arc<dyn Compactor>>,
    emitter: Arc<dyn LoopEmitter>,
    reminder_hub: Arc<ReminderHub>,
    report_sink: Option<ReportSink>,
    cancel: Arc<AtomicBool>,
}

impl AgentLoop {
    pub fn new(config: LoopConfig) -> Self {
        Self {
            config,
            conversation_store: None,
            tool_executor: None,
            judge: None,
            compactor: None,
            emitter: Arc::new(NullEmitter),
            reminder_hub: Arc::new(ReminderHub::new()),
            report_sink: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_store(mut self, store: Arc<dyn ConversationStore>) -> Self {
        self.conversation_store = Some(store);
        self
    }

    pub fn with_tool_executor(mut self, executor: Arc<dyn ToolExecutor>) -> Self {
        self.tool_executor = Some(executor);
        self
    }

    pub fn with_judge(mut self, judge: Arc<dyn JudgeProtocol>) -> Self {
        self.judge = Some(judge);
        self
    }

    pub fn with_compactor(mut self, compactor: Arc<dyn Compactor>) -> Self {
        self.compactor = Some(compactor);
        self
    }

    pub fn with_emitter(mut self, emitter: Arc<dyn LoopEmitter>) -> Self {
        self.emitter = emitter;
        self
    }

    pub fn with_reminder_hub(mut self, hub: Arc<ReminderHub>) -> Self {
        self.reminder_hub = hub;
        self
    }

    pub fn with_report_sink(mut self, sink: ReportSink) -> Self {
        self.report_sink = Some(sink);
        self
    }

    pub fn config(&self) -> &LoopConfig {
        &self.config
    }

    /// Cancel the current/future turn. Safe to call from another task.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Run the loop.
    ///
    /// Parity: `AgentLoop.execute` + `_execute_impl`.
    pub async fn execute(&self, ctx: &AgentContext) -> AgentResult {
        let started = Instant::now();
        let mut result = self.execute_inner(ctx, started).await;
        result.latency_ms = started.elapsed().as_millis() as i64;
        if result.exit_reason == "?" {
            result.exit_reason = classify_exit_reason(&result);
        }
        result
    }

    async fn execute_inner(&self, ctx: &AgentContext, started: Instant) -> AgentResult {
        let stream_id = if ctx.stream_id.is_empty() {
            ctx.agent_id.clone()
        } else {
            ctx.stream_id.clone()
        };
        let _ = stream_id;
        let mut counters: BTreeMap<String, i64> = BTreeMap::new();
        let mut total_input = 0i64;
        let mut total_output = 0i64;
        let mut tool_calls_used = 0i64;

        self.reminder_hub.bind(ctx);
        self.emit(LoopEvent::ActivityChanged {
            activity: LoopActivity::Executing,
        })
        .await;

        // 1. Guard: LLM required.
        let Some(llm) = ctx.llm.clone() else {
            let mut result = AgentResult::failure("LLM provider not available");
            result.exit_reason = "guard_failure".into();
            result.reliability_stats = counters;
            return result;
        };

        // 2. Restore or create the conversation + accumulator.
        let (mut conversation, accumulator, start_iteration) =
            match self.rebuild_conversation(ctx).await {
                Ok(state) => state,
                Err(error) => {
                    return self.fail(
                        &mut counters,
                        &format!("Conversation restore failed: {error}"),
                        "restore_failure",
                        started,
                    );
                }
            };

        // 3. Build the tool list.
        let tools = ctx.available_tools.clone();
        microcompact(
            &mut conversation,
            crate::compaction::MICROCOMPACT_KEEP_RECENT,
        );

        // 4. Fire SESSION_START and seed the first user message.
        let initial_message = build_initial_message(ctx);
        if conversation.message_count() == 0 {
            if let Some(block) = self
                .reminder_hub
                .fire(
                    ReminderPoint::SessionStart,
                    ctx,
                    None,
                    Some(initial_message.clone()),
                )
                .await
            {
                if let Err(error) = self
                    .inject_reminder(&mut conversation, ReminderPoint::SessionStart, &block)
                    .await
                {
                    return self.fail(
                        &mut counters,
                        &format!("Reminder persistence failed: {error}"),
                        "persistence_error",
                        started,
                    );
                }
                *counters.entry("reminders".into()).or_insert(0) += 1;
            }
            let seed = if initial_message.is_empty() {
                "Hello".to_string()
            } else {
                initial_message.clone()
            };
            let stamped = format!("[{}] {seed}", stamp_local());
            if let Err(error) = conversation.add_user_message(stamped).await {
                return self.fail(
                    &mut counters,
                    &format!("Message persistence failed: {error}"),
                    "persistence_error",
                    started,
                );
            }
        }

        let mut spill_counter = restore_spill_counter(self.config.spillover_dir.as_deref());
        let mut recent_responses: Vec<String> = Vec::new();
        let mut recent_tool_fingerprints: Vec<Vec<(String, String)>> = Vec::new();

        self.emit(LoopEvent::LoopStarted {
            max_iterations: self.config.max_iterations,
        })
        .await;

        let total_iterations = self.config.max_iterations + self.config.grace_iterations;
        let mut iteration = start_iteration;
        let mut final_result: Option<AgentResult> = None;
        let mut grace_start: Option<i64> = None;
        let mut loops = 0i64;
        let mut consecutive_empty_turns = 0i64;

        while iteration < total_iterations {
            loops += 1;
            if self.cancelled() {
                final_result = Some(self.cancel_result(&mut counters, started));
                break;
            }
            let in_grace = iteration >= self.config.max_iterations;
            if in_grace && grace_start.is_none() {
                grace_start = Some(iteration);
            }

            self.emit(LoopEvent::IterationStarted {
                iteration,
                inner_turn: 0,
            })
            .await;

            // Drain reminders parked by reactive sources.
            let mut drain_failed = false;
            for reminder in self.reminder_hub.take_pending() {
                if let Err(error) = self
                    .inject_pending_reminder(&mut conversation, &reminder)
                    .await
                {
                    final_result = Some(self.fail(
                        &mut counters,
                        &format!("Reminder persistence failed: {error}"),
                        "persistence_error",
                        started,
                    ));
                    drain_failed = true;
                    break;
                }
                *counters.entry("reminders".into()).or_insert(0) += 1;
            }
            if drain_failed {
                break;
            }

            let turn = self
                .run_turn_loop(
                    ctx,
                    llm.as_ref(),
                    &mut conversation,
                    &tools,
                    iteration,
                    in_grace,
                    &mut tool_calls_used,
                    &mut counters,
                    &mut spill_counter,
                    &mut recent_tool_fingerprints,
                )
                .await;

            let turn = match turn {
                Ok(turn) => turn,
                Err(failure) => {
                    final_result = Some(failure);
                    break;
                }
            };

            total_input += turn.input_tokens;
            total_output += turn.output_tokens;

            if turn.reported {
                let mut result = AgentResult::new(true);
                result.output = accumulator.to_dict();
                result.exit_reason = "reported".into();
                result.tokens_used = total_input + total_output;
                result.tool_calls_used = tool_calls_used;
                result.reliability_stats = counters.clone();
                final_result = Some(result);
                break;
            }
            if turn.user_input_requested {
                let mut result = AgentResult::new(true);
                result.output = accumulator.to_dict();
                result.exit_reason = "awaiting_user".into();
                result.tokens_used = total_input + total_output;
                result.tool_calls_used = tool_calls_used;
                result.reliability_stats = counters.clone();
                final_result = Some(result);
                break;
            }

            // Real tool work resets the ghost-empty streak.
            if !turn.tool_results.is_empty() {
                consecutive_empty_turns = 0;
            }

            // Empty-response guard (agent_loop.py:2468-2568). An empty
            // completion is never silently accepted: if required outputs are
            // satisfied it completes; otherwise it nudges, and a persistent
            // ghost stream fails instead of returning a fake success.
            let truly_empty = turn
                .final_text
                .as_deref()
                .map(str::is_empty)
                .unwrap_or(true)
                && turn.tool_results.is_empty();
            let mut skip_judge = false;
            if truly_empty {
                let missing = accumulator.missing_keys(
                    Some(&ctx.agent_spec.output_keys),
                    Some(&ctx.agent_spec.nullable_output_keys),
                );
                let has_real_outputs = !ctx.agent_spec.output_keys.is_empty();
                if missing.is_empty() && has_real_outputs {
                    *counters.entry("empty_response_accept".into()).or_insert(0) += 1;
                    let mut result = AgentResult::new(true);
                    result.output = accumulator.to_dict();
                    result.exit_reason = "completed".into();
                    result.tokens_used = total_input + total_output;
                    result.tool_calls_used = tool_calls_used;
                    result.reliability_stats = counters.clone();
                    final_result = Some(result);
                    break;
                }
                consecutive_empty_turns += 1;
                let threshold = self.config.stall_detection_threshold.max(1);
                if !missing.is_empty() {
                    if consecutive_empty_turns >= threshold {
                        let error = format!(
                            "Ghost empty stream: {consecutive_empty_turns} consecutive empty responses with missing outputs {}",
                            python_string_list(&missing)
                        );
                        *counters.entry("ghost_stream".into()).or_insert(0) += 1;
                        final_result =
                            Some(self.fail(&mut counters, &error, "ghost_stream", started));
                        break;
                    }
                    if let Err(error) = conversation
                        .add_user_message(format!(
                            "[System: Your response was empty. You have required outputs that are not yet set: {}. Review your task and call the appropriate tools to make progress.]",
                            python_string_list(&missing)
                        ))
                        .await
                    {
                        final_result = Some(self.fail(
                            &mut counters,
                            &format!("Message persistence failed: {error}"),
                            "persistence_error",
                            started,
                        ));
                        break;
                    }
                } else {
                    if consecutive_empty_turns >= threshold {
                        // Parity: `_await_user_input(reason=EMPTY_RESPONSES)`.
                        // A forever-alive node (no output_keys) parks for the
                        // user and resets the counter instead of failing.
                        *counters.entry("empty_responses_parked".into()).or_insert(0) += 1;
                        let mut result = AgentResult::new(true);
                        result.output = accumulator.to_dict();
                        result.exit_reason = "empty_responses".into();
                        result.tokens_used = total_input + total_output;
                        result.tool_calls_used = tool_calls_used;
                        result.reliability_stats = counters.clone();
                        final_result = Some(result);
                        break;
                    }
                    if let Err(error) = conversation
                        .add_user_message(
                            "[System: Your response was empty. Review the conversation and respond to the user or take action with your tools.]",
                        )
                        .await
                    {
                        final_result = Some(self.fail(
                            &mut counters,
                            &format!("Message persistence failed: {error}"),
                            "persistence_error",
                            started,
                        ));
                        break;
                    }
                }
                *counters.entry("empty_response_nudges".into()).or_insert(0) += 1;
                skip_judge = true;
            }

            // Stall detection on text-only turns.
            if let Some(text) = &turn.final_text
                && !text.is_empty()
            {
                recent_responses.push(text.clone());
                let window = self.config.stall_detection_threshold.max(1) as usize;
                if recent_responses.len() > window {
                    let drain = recent_responses.len() - window;
                    recent_responses.drain(..drain);
                }
                if is_stalled(
                    &recent_responses,
                    window,
                    self.config.stall_similarity_threshold,
                ) {
                    *counters.entry("stalled".into()).or_insert(0) += 1;
                    final_result = Some(self.fail(
                        &mut counters,
                        "Agent appears stalled (repeated similar responses)",
                        "stalled",
                        started,
                    ));
                    break;
                }
            }

            // Judge the turn.
            let judged = iteration % self.config.judge_every_n_turns.max(1) == 0;
            if !skip_judge && judged {
                let verdict = judge_turn(
                    turn.mark_complete,
                    self.judge.as_deref(),
                    &ctx.agent_spec,
                    &conversation,
                    &accumulator,
                    turn.final_text.as_deref().unwrap_or(""),
                    &turn.tool_results,
                    iteration,
                )
                .await;
                self.emit(LoopEvent::JudgeVerdict {
                    action: verdict.action,
                    feedback: verdict.feedback.clone(),
                    iteration,
                })
                .await;
                match verdict.action {
                    JudgeAction::Accept => {
                        *counters.entry("judge_accept".into()).or_insert(0) += 1;
                        let mut result = AgentResult::new(true);
                        result.output = accumulator.to_dict();
                        result.exit_reason = "completed".into();
                        result.tokens_used = total_input + total_output;
                        result.tool_calls_used = tool_calls_used;
                        result.reliability_stats = counters.clone();
                        result.conversation = Some(Value::Array(
                            conversation
                                .messages()
                                .iter()
                                .map(Message::to_storage_dict)
                                .collect(),
                        ));
                        final_result = Some(result);
                        break;
                    }
                    JudgeAction::Retry => {
                        *counters.entry("judge_retry".into()).or_insert(0) += 1;
                        if let Some(feedback) = verdict.feedback.filter(|text| !text.is_empty()) {
                            if let Some(block) = self
                                .reminder_hub
                                .fire(
                                    ReminderPoint::UserPromptSubmit,
                                    ctx,
                                    None,
                                    Some(feedback.clone()),
                                )
                                .await
                            {
                                if let Err(error) = self
                                    .inject_reminder(
                                        &mut conversation,
                                        ReminderPoint::UserPromptSubmit,
                                        &block,
                                    )
                                    .await
                                {
                                    final_result = Some(self.fail(
                                        &mut counters,
                                        &format!("Reminder persistence failed: {error}"),
                                        "persistence_error",
                                        started,
                                    ));
                                    break;
                                }
                                *counters.entry("reminders".into()).or_insert(0) += 1;
                            }
                            if let Err(error) = conversation.add_user_message(feedback).await {
                                final_result = Some(self.fail(
                                    &mut counters,
                                    &format!("Message persistence failed: {error}"),
                                    "persistence_error",
                                    started,
                                ));
                                break;
                            }
                        }
                    }
                    JudgeAction::Escalate => {
                        *counters.entry("judge_escalate".into()).or_insert(0) += 1;
                        let text = verdict
                            .feedback
                            .filter(|text| !text.is_empty())
                            .unwrap_or_else(|| "Judge escalated the turn".to_string());
                        final_result = Some(self.fail(&mut counters, &text, "escalated", started));
                        break;
                    }
                }
            }

            // Persist the checkpoint cursor. A write failure is propagated:
            // a swallowed error would leave resume state inconsistent with
            // the real progress (R-021 / cursor_persistence parity).
            if let Err(error) = write_cursor(
                self.conversation_store.clone(),
                ctx,
                &accumulator,
                iteration,
                Some(&recent_responses),
                Some(&recent_tool_fingerprints),
                None,
                self.cancelled(),
                tool_calls_used,
            )
            .await
            {
                final_result = Some(self.fail(
                    &mut counters,
                    &format!("Cursor persistence failed: {error}"),
                    "persistence_error",
                    started,
                ));
                break;
            }

            iteration += 1;

            if let Some(start) = grace_start
                && iteration - start >= self.config.grace_iterations.max(1)
                && self.config.grace_iterations > 0
            {
                break;
            }
        }

        self.emit(LoopEvent::LoopCompleted { iterations: loops })
            .await;

        let mut result = final_result.unwrap_or_else(|| {
            let mut result = AgentResult::failure(format!(
                "Max iterations ({}) reached without acceptance",
                self.config.max_iterations
            ));
            result.exit_reason = "max_iterations".into();
            result
        });
        result.tokens_used = total_input + total_output;
        result.tool_calls_used = tool_calls_used;
        if result.reliability_stats.is_empty() {
            result.reliability_stats = counters;
        }
        if result.conversation.is_none() {
            result.conversation = Some(Value::Array(
                conversation
                    .messages()
                    .iter()
                    .map(Message::to_storage_dict)
                    .collect(),
            ));
        }
        let _ = started;
        result
    }

    async fn rebuild_conversation(
        &self,
        ctx: &AgentContext,
    ) -> AgentLoopResult<(NodeConversation, OutputAccumulator, i64)> {
        let (static_prompt, suffix) = build_system_prompt_parts_for_context(ctx);
        if let Some(store) = self.conversation_store.clone() {
            let restored = restore(Some(store.clone()), ctx, &self.config).await?;
            if let Some(state) = restored {
                let mut conversation = state.conversation;
                if conversation.system_prompt_static() != static_prompt
                    || conversation.system_prompt_dynamic_suffix() != suffix
                {
                    conversation.update_system_prompt(
                        static_prompt,
                        if suffix.is_empty() {
                            None
                        } else {
                            Some(&suffix)
                        },
                    );
                }
                conversation.set_max_context_tokens(self.config.max_context_tokens);
                if !ctx.agent_spec.output_keys.is_empty() {
                    conversation.set_output_keys(Some(ctx.agent_spec.output_keys.clone()));
                }
                return Ok((conversation, state.accumulator, state.start_iteration));
            }
            // No resumable conversation: clear stale parts (visible data loss).
            store.delete_parts_before(i64::MAX, None).await?;
        }
        let conversation = NodeConversation::new(
            static_prompt.clone(),
            &self.config,
            if ctx.agent_spec.output_keys.is_empty() {
                None
            } else {
                Some(ctx.agent_spec.output_keys.clone())
            },
            self.conversation_store.clone(),
            ctx.effective_run_id().map(str::to_string),
        );
        let mut conversation = conversation;
        if !suffix.is_empty() {
            conversation.update_system_prompt(static_prompt, Some(&suffix));
        }
        let accumulator = OutputAccumulator {
            store: self.conversation_store.clone(),
            spillover_dir: self.config.spillover_dir.clone(),
            max_value_chars: self.config.max_output_value_chars,
            run_id: ctx.effective_run_id().map(str::to_string),
            ..OutputAccumulator::default()
        };
        Ok((conversation, accumulator, 0))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_turn_loop(
        &self,
        ctx: &AgentContext,
        llm: &dyn LlmProvider,
        conversation: &mut NodeConversation,
        tools: &[Tool],
        iteration: i64,
        in_grace: bool,
        tool_calls_used: &mut i64,
        counters: &mut BTreeMap<String, i64>,
        spill_counter: &mut u64,
        recent_tool_fingerprints: &mut Vec<Vec<(String, String)>>,
    ) -> Result<TurnOutcome, AgentResult> {
        let mut tool_call_count = 0i64;
        let mut soft_reminders = 0i64;
        let mut inner_turn = 0i64;
        let mut final_text: Option<String> = None;
        let mut all_tool_results: Vec<Map<String, Value>> = Vec::new();
        let mut reported = false;
        let mut user_input_requested = false;
        let mut judge_tool_results: Vec<Map<String, Value>> = Vec::new();
        let mut turn_input = 0i64;
        let mut turn_output = 0i64;
        let mut compacted_this_turn = false;

        loop {
            // The judge only sees tool results from the FINAL inner LLM step;
            // upstream's `real_tool_results` resets every inner turn.
            judge_tool_results.clear();
            if self.cancelled() {
                return Err(self.cancel_result(counters, Instant::now()));
            }
            // Pre-send guard + proactive compaction (at most once per
            // turn-loop, matching upstream's `_compacted_this_iter`).
            if !compacted_this_turn
                && (conversation.usage_ratio() >= 1.0 || conversation.needs_compaction())
            {
                compacted_this_turn = true;
                if let Err(error) = self.compact(ctx, conversation, counters).await {
                    return Err(self.fail(
                        counters,
                        &format!("Compaction persistence failed: {error}"),
                        "persistence_error",
                        Instant::now(),
                    ));
                }
            }

            let mut messages = conversation.to_llm_messages(Some(llm.model_name()));
            if messages
                .last()
                .and_then(|message| message.get("role"))
                .and_then(Value::as_str)
                == Some("assistant")
            {
                if let Err(error) = conversation
                    .add_user_message("[Continue working on your current task.]")
                    .await
                {
                    return Err(self.fail(
                        counters,
                        &format!("Message persistence failed: {error}"),
                        "persistence_error",
                        Instant::now(),
                    ));
                }
                messages = conversation.to_llm_messages(Some(llm.model_name()));
            }

            let request = CompletionRequest {
                messages,
                system: conversation.system_prompt_static().to_string(),
                tools: if tools.is_empty() {
                    None
                } else {
                    Some(tools.to_vec())
                },
                max_tokens: Some(ctx.max_tokens),
                system_dynamic_suffix: if conversation.system_prompt_dynamic_suffix().is_empty() {
                    None
                } else {
                    Some(conversation.system_prompt_dynamic_suffix().to_string())
                },
                ..CompletionRequest::default()
            };

            let events = match llm.stream(request).await {
                Ok(events) => events,
                Err(error) => {
                    return Err(self.fail(
                        counters,
                        &format!("LLM stream failed: {error}"),
                        "llm_error",
                        Instant::now(),
                    ));
                }
            };

            let mut accumulated_text = String::new();
            let mut clean_snapshot = String::new();
            let mut reasoning_native = String::new();
            let mut thinking_blocks: Vec<Map<String, Value>> = Vec::new();
            let mut reasoning_content = String::new();
            let mut tool_calls: Vec<ToolCallEvent> = Vec::new();
            let mut stop_reason = String::new();
            let mut model = String::new();
            let mut input_tokens = 0i64;
            let mut output_tokens = 0i64;
            let mut cached_tokens = 0i64;
            let mut cache_creation_tokens = 0i64;
            let mut cost_usd = 0.0f64;
            let mut stream_error: Option<String> = None;

            for event in events {
                if self.cancelled() {
                    if (!accumulated_text.is_empty() || !tool_calls.is_empty())
                        && let Err(error) = conversation
                            .add_assistant_message_with(
                                accumulated_text,
                                Some(tool_calls.iter().map(tool_call_dict).collect()),
                                true,
                                None,
                                None,
                            )
                            .await
                    {
                        return Err(self.fail(
                            counters,
                            &format!("Message persistence failed: {error}"),
                            "persistence_error",
                            Instant::now(),
                        ));
                    }
                    return Err(self.cancel_result(counters, Instant::now()));
                }
                match event {
                    StreamEvent::ReasoningDelta { content } => {
                        reasoning_native.push_str(&content);
                        let snapshot = tail_chars(&reasoning_native, 4_000);
                        self.emit(LoopEvent::ReasoningDelta { content, snapshot })
                            .await;
                    }
                    StreamEvent::TextDelta { content, snapshot } => {
                        accumulated_text = snapshot.clone();
                        if snapshot.len() >= clean_snapshot.len()
                            && snapshot.starts_with(&clean_snapshot)
                        {
                            let delta = snapshot[clean_snapshot.len()..].to_string();
                            clean_snapshot = snapshot.clone();
                            self.emit(LoopEvent::AssistantText {
                                content: delta,
                                snapshot: clean_snapshot.clone(),
                                iteration,
                                inner_turn,
                            })
                            .await;
                        } else {
                            self.emit(LoopEvent::AssistantText {
                                content,
                                snapshot,
                                iteration,
                                inner_turn,
                            })
                            .await;
                        }
                        if let Err(error) = conversation
                            .checkpoint_partial_assistant(
                                &accumulated_text,
                                Some(tool_calls.iter().map(tool_call_dict).collect()),
                            )
                            .await
                        {
                            return Err(self.fail(
                                counters,
                                &format!("Partial checkpoint failed: {error}"),
                                "persistence_error",
                                Instant::now(),
                            ));
                        }
                    }
                    StreamEvent::TextEnd { .. } => {}
                    StreamEvent::ToolCall {
                        tool_use_id,
                        tool_name,
                        tool_input,
                    } => {
                        tool_calls.push(ToolCallEvent {
                            tool_use_id,
                            tool_name,
                            tool_input,
                        });
                        if let Err(error) = conversation
                            .checkpoint_partial_assistant(
                                &accumulated_text,
                                Some(tool_calls.iter().map(tool_call_dict).collect()),
                            )
                            .await
                        {
                            return Err(self.fail(
                                counters,
                                &format!("Partial checkpoint failed: {error}"),
                                "persistence_error",
                                Instant::now(),
                            ));
                        }
                    }
                    StreamEvent::ToolResult { .. } | StreamEvent::ReasoningStart => {}
                    StreamEvent::Finish {
                        stop_reason: finish_stop_reason,
                        input_tokens: finish_input,
                        output_tokens: finish_output,
                        cached_tokens: finish_cached,
                        cache_creation_tokens: finish_cache_creation,
                        cost_usd: finish_cost,
                        model: finish_model,
                        thinking_blocks: finish_thinking,
                        reasoning_content: finish_reasoning,
                        ..
                    } => {
                        stop_reason = finish_stop_reason;
                        input_tokens += finish_input;
                        output_tokens += finish_output;
                        cached_tokens += finish_cached;
                        cache_creation_tokens += finish_cache_creation;
                        cost_usd += finish_cost;
                        model = finish_model;
                        if !finish_thinking.is_empty() {
                            thinking_blocks = finish_thinking;
                        }
                        if !finish_reasoning.is_empty() {
                            reasoning_content = finish_reasoning;
                        }
                        if finish_input > 0 {
                            conversation.update_token_count(finish_input);
                        }
                    }
                    StreamEvent::Error {
                        error, recoverable, ..
                    } => {
                        if !recoverable {
                            return Err(self.fail(
                                counters,
                                &format!("Stream error: {error}"),
                                "stream_error",
                                Instant::now(),
                            ));
                        }
                        stream_error = Some(error);
                    }
                }
            }
            if let Some(error) = &stream_error {
                *counters
                    .entry("recoverable_stream_errors".into())
                    .or_insert(0) += 1;
                // Python raises ConnectionError when a recoverable stream
                // error left no assistant text and no tool calls, so the
                // outer transient-error retry can back off. Never fall
                // through to the judge here.
                if accumulated_text.is_empty() && tool_calls.is_empty() {
                    return Err(self.fail(
                        counters,
                        &format!("Stream failed with recoverable error: {error}"),
                        "stream_error",
                        Instant::now(),
                    ));
                }
            }
            turn_input += input_tokens;
            turn_output += output_tokens;

            // Persist the assistant turn.
            if let Err(error) = conversation
                .add_assistant_message_with(
                    accumulated_text.clone(),
                    if tool_calls.is_empty() {
                        None
                    } else {
                        Some(tool_calls.iter().map(tool_call_dict).collect())
                    },
                    false,
                    if thinking_blocks.is_empty() {
                        None
                    } else {
                        Some(thinking_blocks.clone())
                    },
                    if reasoning_content.is_empty() {
                        None
                    } else {
                        Some(reasoning_content.clone())
                    },
                )
                .await
            {
                return Err(self.fail(
                    counters,
                    &format!("Message persistence failed: {error}"),
                    "persistence_error",
                    Instant::now(),
                ));
            }

            self.emit(LoopEvent::LlmTurnComplete {
                stop_reason,
                model,
                input_tokens,
                output_tokens,
                cached_tokens,
                cache_creation_tokens,
                cost_usd,
                iteration,
                inner_turn,
            })
            .await;

            if tool_calls.is_empty() {
                final_text = Some(accumulated_text);
                break;
            }

            // Execute the batch.
            let batch = match self
                .execute_tool_batch(
                    ctx,
                    conversation,
                    tools,
                    &tool_calls,
                    in_grace,
                    &mut tool_call_count,
                    &mut soft_reminders,
                    tool_calls_used,
                    counters,
                    spill_counter,
                )
                .await
            {
                Ok(batch) => batch,
                Err(failure) => return Err(failure),
            };
            all_tool_results.extend(batch.tool_results.clone());
            judge_tool_results = batch.tool_results.clone();
            if !batch.fingerprints.is_empty() {
                recent_tool_fingerprints.push(batch.fingerprints.clone());
            }
            let (doom, description) = is_tool_doom_loop(
                recent_tool_fingerprints,
                self.config.tool_doom_loop_threshold.max(1) as usize,
                self.config.tool_doom_loop_enabled,
            );
            if doom {
                *counters.entry("tool_doom_loop".into()).or_insert(0) += 1;
                return Err(self.fail(counters, &description, "doom_loop", Instant::now()));
            }
            if batch.reported {
                reported = true;
                break;
            }
            if batch.user_input_requested {
                user_input_requested = true;
                break;
            }

            inner_turn += 1;
            if batch.cancelled {
                let mut result = self.cancel_result(counters, Instant::now());
                result.tool_calls_used = *tool_calls_used;
                return Err(result);
            }
        }

        let _ = soft_reminders;
        Ok(TurnOutcome {
            final_text,
            tool_results: judge_tool_results,
            reported,
            user_input_requested,
            mark_complete: reported,
            input_tokens: turn_input,
            output_tokens: turn_output,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_batch(
        &self,
        ctx: &AgentContext,
        conversation: &mut NodeConversation,
        tools: &[Tool],
        tool_calls: &[ToolCallEvent],
        in_grace: bool,
        tool_call_count: &mut i64,
        soft_reminders: &mut i64,
        tool_calls_used: &mut i64,
        counters: &mut BTreeMap<String, i64>,
        spill_counter: &mut u64,
    ) -> Result<BatchOutcome, AgentResult> {
        let mut outcome = BatchOutcome::default();
        let hard_limit = self.config.tool_call_hard_limit();
        let soft_interval = self.config.tool_call_budget;
        let lifetime_budget = self.config.tool_call_lifetime_budget;
        let tools_by_name: std::collections::HashMap<&str, &Tool> = tools
            .iter()
            .map(|tool| (tool.name.as_str(), tool))
            .collect();
        let mut executed_names: Vec<String> = Vec::new();
        let mut limit_hit = false;
        let mut lifetime_limit_hit = false;
        let mut break_index = tool_calls.len();

        for (index, call) in tool_calls.iter().enumerate() {
            if self.cancelled() {
                outcome.cancelled = true;
                return Ok(outcome);
            }
            let mut input = call.tool_input.clone();
            if let Some(tool) = tools_by_name.get(call.tool_name.as_str()) {
                coerce_tool_input(tool, &mut input);
            }

            // Grace wind-down: only terminal tools dispatch.
            if in_grace && !GRACE_TERMINAL_TOOLS.contains(&call.tool_name.as_str()) {
                if let Err(error) = self
                    .append_tool_result(
                        conversation,
                        &call.tool_use_id,
                        "Tool call skipped: iteration grace wind-down is active.",
                        false,
                        None,
                    )
                    .await
                {
                    return Err(self.fail(
                        counters,
                        &format!("Message persistence failed: {error}"),
                        "persistence_error",
                        Instant::now(),
                    ));
                }
                self.emit(LoopEvent::ToolCallCompleted {
                    tool_use_id: call.tool_use_id.clone(),
                    tool_name: call.tool_name.clone(),
                    content: "Tool call skipped: iteration grace wind-down is active.".into(),
                    is_error: false,
                })
                .await;
                continue;
            }

            *tool_call_count += 1;
            if hard_limit > 0 && *tool_call_count > hard_limit {
                limit_hit = true;
                break_index = index;
                break;
            }
            if lifetime_budget > 0 && !in_grace && *tool_calls_used >= lifetime_budget {
                limit_hit = true;
                lifetime_limit_hit = true;
                break_index = index;
                break;
            }
            *tool_calls_used += 1;
            *counters.entry("tool_calls".into()).or_insert(0) += 1;
            executed_names.push(call.tool_name.clone());

            self.emit(LoopEvent::ToolCallStarted {
                tool_use_id: call.tool_use_id.clone(),
                tool_name: call.tool_name.clone(),
                tool_input: input.clone(),
            })
            .await;

            let result = self
                .dispatch_tool(conversation, call, &input, counters)
                .await;

            let mut result = match result {
                ToolDispatch::Result(result) => result,
                ToolDispatch::Report(report) => {
                    if let Some(sink) = &self.report_sink {
                        sink(report.clone());
                    }
                    let result = ToolResult {
                        tool_use_id: call.tool_use_id.clone(),
                        content: format!("Report received (status={}).", report.status),
                        ..ToolResult::default()
                    };
                    outcome.reported = true;
                    result
                }
                ToolDispatch::AskUser(content, requested) => {
                    outcome.user_input_requested = requested;
                    ToolResult {
                        tool_use_id: call.tool_use_id.clone(),
                        content,
                        is_error: !requested,
                        ..ToolResult::default()
                    }
                }
            };

            // Replay detector: still execute, but steer the stored result.
            if self.config.replay_detector_enabled
                && !self.config.replay_exempt_tools.contains(&call.tool_name)
                && !result.is_error
                && conversation
                    .find_completed_tool_call(
                        &call.tool_name,
                        &input,
                        self.config.replay_detector_within_last_turns.max(1) as usize,
                    )
                    .is_some()
            {
                *counters
                    .entry("tool_call_replay_detected".into())
                    .or_insert(0) += 1;
                result.content = format!("{REPLAY_STEER}{}", result.content);
            }

            // Spill / truncate real tool results.
            if !result.is_error {
                let is_real = !matches!(
                    call.tool_name.as_str(),
                    "set_output" | "ask_user" | "escalate" | "report_to_parent"
                );
                if is_real {
                    *spill_counter += 1;
                    let filename = next_spill_filename(&call.tool_name, *spill_counter);
                    result = truncate_tool_result(
                        result,
                        &call.tool_name,
                        self.config.max_tool_result_chars,
                        self.config.spillover_dir.as_deref(),
                        Some(&filename),
                    );
                }
            }

            self.emit(LoopEvent::ToolCallCompleted {
                tool_use_id: call.tool_use_id.clone(),
                tool_name: call.tool_name.clone(),
                content: result.content.clone(),
                is_error: result.is_error,
            })
            .await;
            self.append_tool_result(
                conversation,
                &call.tool_use_id,
                &result.content,
                result.is_error,
                result.spillover_path.clone(),
            )
            .await
            .map_err(|error| {
                self.fail(
                    counters,
                    &format!("Message persistence failed: {error}"),
                    "persistence_error",
                    Instant::now(),
                )
            })?;

            outcome.tool_results.push(
                serde_json::json!({
                    "tool_name": call.tool_name,
                    "tool_input": Value::Object(input.clone()),
                    "content": result.content,
                    "is_error": result.is_error,
                })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            );
            outcome.fingerprints.push((
                call.tool_name.clone(),
                canonical_json(&Value::Object(input)),
            ));
        }

        // POST_TOOL_USE reminder (placed on the conversation).
        if !executed_names.is_empty()
            && let Some(block) = self
                .reminder_hub
                .fire(
                    ReminderPoint::PostToolUse,
                    ctx,
                    Some(executed_names.clone()),
                    None,
                )
                .await
        {
            *counters.entry("reminders".into()).or_insert(0) += 1;
            if let Err(error) = self
                .inject_reminder(conversation, ReminderPoint::PostToolUse, &block)
                .await
            {
                return Err(self.fail(
                    counters,
                    &format!("Reminder persistence failed: {error}"),
                    "persistence_error",
                    Instant::now(),
                ));
            }
        }

        // Soft budget checkpoint reminders.
        if soft_interval > 0 {
            let milestone = *tool_call_count / soft_interval;
            if *soft_reminders < milestone && *tool_call_count < hard_limit {
                *soft_reminders = milestone;
                let body = format!(
                    "Tool-call budget checkpoint: {} calls used this turn. Reassess before continuing.",
                    *tool_call_count
                );
                self.reminder_hub.post(Reminder::new(body, "tool_budget"));
            }
        }
        if limit_hit {
            let skipped = &tool_calls[break_index..];
            *counters.entry("tool_budget_deferred".into()).or_insert(0) += skipped.len() as i64;
            *counters.entry("tool_budget_stop".into()).or_insert(0) += 1;
            let defer_msg = if lifetime_limit_hit {
                "[Not executed — you reached your cumulative tool-call budget for this task. This is not an error and the call did not fail. You are out of work budget: next turn winds down — report_to_parent now (tracker_upsert / task_update also allowed) instead of re-issuing this call.]"
            } else {
                "[Not executed — the tool-call budget hard stop was reached before this call. This is not an error and the call did not fail; re-issue it on the next turn if still needed.]"
            };
            for call in skipped {
                if let Err(error) = conversation
                    .add_tool_result_with(&call.tool_use_id, defer_msg, false, None, false, None)
                    .await
                {
                    return Err(self.fail(
                        counters,
                        &format!("Message persistence failed: {error}"),
                        "persistence_error",
                        Instant::now(),
                    ));
                }
                outcome.tool_results.push(
                    serde_json::json!({
                        "tool_name": call.tool_name,
                        "tool_input": Value::Object(call.tool_input.clone()),
                        "content": defer_msg,
                        "is_error": false,
                    })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                );
            }

            // One consolidated advisory for the whole overflow, posted to the
            // reminder hub and drained at the next iteration boundary.
            let mut bodies = vec![if lifetime_limit_hit {
                format!(
                    "{} tool call(s) were deferred: you reached your cumulative tool-call budget of {} for this whole task (not a per-turn cap). Nothing failed — the deferred calls are listed above with a neutral result.\n\nYou are out of work budget. Next turn is a wind-down: dispatch is restricted to report_to_parent / tracker_upsert / task_update. Consolidate what you have and call report_to_parent now — do not start new work.",
                    skipped.len(),
                    lifetime_budget
                )
            } else {
                format!(
                    "{} tool call(s) were deferred: you hit the tool-call budget hard stop of {} calls for this turn-loop. Nothing failed — the deferred calls are listed above with a neutral result.\n\nHitting the hard stop is a strong signal to step back, not to plough on. Next turn: consolidate (batch related work, drop redundant calls), and if the current approach isn't converging, switch to a different approach or consult the user rather than re-issuing the same calls.",
                    skipped.len(),
                    hard_limit
                )
            }];
            let extra = self
                .reminder_hub
                .collect(ReminderPoint::ToolBudgetCheckpoint, ctx, None, None, None)
                .await;
            bodies.extend(extra.into_iter().map(|reminder| reminder.body));
            let mut reminder = Reminder::new(bodies.join("\n\n"), "tool_budget");
            reminder
                .meta
                .insert("deferred".into(), Value::from(skipped.len() as i64));
            reminder.meta.insert(
                "cause".into(),
                Value::String(
                    if lifetime_limit_hit {
                        "lifetime_budget"
                    } else {
                        "per_turn_hard_stop"
                    }
                    .into(),
                ),
            );
            reminder.meta.insert(
                "limit".into(),
                Value::from(if lifetime_limit_hit {
                    lifetime_budget
                } else {
                    hard_limit
                }),
            );
            self.reminder_hub.post(reminder);
        }
        Ok(outcome)
    }

    async fn dispatch_tool(
        &self,
        _conversation: &mut NodeConversation,
        call: &ToolCallEvent,
        input: &Map<String, Value>,
        counters: &mut BTreeMap<String, i64>,
    ) -> ToolDispatch {
        match call.tool_name.as_str() {
            "set_output" => ToolDispatch::Result(ToolResult {
                tool_use_id: call.tool_use_id.clone(),
                content: SET_OUTPUT_WITHDRAWN.to_string(),
                is_error: true,
                ..ToolResult::default()
            }),
            "ask_user" => {
                let questions = input.get("questions").and_then(Value::as_array);
                let Some(questions) = questions.filter(|items| !items.is_empty()) else {
                    return ToolDispatch::AskUser(
                        "ERROR: ask_user requires a non-empty 'questions' array. Each entry must have {id, prompt, options?}. Example: {\"questions\": [{\"id\": \"q1\", \"prompt\": \"What now?\", \"options\": [\"A\", \"B\"]}]}"
                            .to_string(),
                        false,
                    );
                };
                let ids: Vec<String> = questions
                    .iter()
                    .enumerate()
                    .filter_map(|(index, question)| {
                        question.as_object().map(|object| {
                            object
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("q{}", index + 1))
                        })
                    })
                    .collect();
                ToolDispatch::AskUser(
                    format!("Questions submitted to the user: {}.", ids.join(", ")),
                    true,
                )
            }
            "escalate" => {
                *counters.entry("escalations".into()).or_insert(0) += 1;
                ToolDispatch::Result(ToolResult {
                    tool_use_id: call.tool_use_id.clone(),
                    content: "Escalation requested.".to_string(),
                    ..ToolResult::default()
                })
            }
            "report_to_parent" => {
                let status = input
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("success")
                    .to_string();
                let summary = input
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let data = input
                    .get("data")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                ToolDispatch::Report(AgentReport {
                    status,
                    summary,
                    data,
                })
            }
            _ => match &self.tool_executor {
                Some(executor) => match executor
                    .execute(&call.tool_use_id, &call.tool_name, input)
                    .await
                {
                    Ok(result) => ToolDispatch::Result(result),
                    // Tool failures become error results so the model can
                    // recover; they do not abort the loop.
                    Err(error) => ToolDispatch::Result(ToolResult {
                        tool_use_id: call.tool_use_id.clone(),
                        content: format!("ERROR: {error}"),
                        is_error: true,
                        ..ToolResult::default()
                    }),
                },
                None => ToolDispatch::Result(ToolResult {
                    tool_use_id: call.tool_use_id.clone(),
                    content: format!("No tool executor configured for '{}'", call.tool_name),
                    is_error: true,
                    ..ToolResult::default()
                }),
            },
        }
    }

    async fn append_tool_result(
        &self,
        conversation: &mut NodeConversation,
        tool_use_id: &str,
        content: &str,
        is_error: bool,
        spillover_path: Option<String>,
    ) -> StoreResult<()> {
        conversation
            .add_tool_result_with(tool_use_id, content, is_error, None, false, spillover_path)
            .await
            .map(|_| ())
    }

    async fn compact(
        &self,
        ctx: &AgentContext,
        conversation: &mut NodeConversation,
        counters: &mut BTreeMap<String, i64>,
    ) -> StoreResult<()> {
        // The LLM summary is the ONLY (non-destructive) compaction. Without
        // a summarizer (provider down / circuit breaker), leave the
        // conversation intact and let the next request surface the
        // over-budget state — never crude-summarize and delete history.
        let Some(compactor) = &self.compactor else {
            *counters
                .entry("compaction_skipped_no_llm".into())
                .or_insert(0) += 1;
            return Ok(());
        };
        let before = conversation.estimate_tokens();
        if let Some(block) = self
            .reminder_hub
            .fire(ReminderPoint::PreCompact, ctx, None, None)
            .await
        {
            let _ = block;
        }
        truncate_oversized_user_messages(conversation);
        let target = crate::compaction::compaction_target_chars(
            conversation.conversation_chars_and_images().0 as usize,
            self.config.max_context_tokens,
        );
        let Some(summary) = compactor
            .summarize(
                &conversation.messages(),
                target,
                self.config.max_context_tokens,
            )
            .await
        else {
            *counters
                .entry("compaction_skipped_no_llm".into())
                .or_insert(0) += 1;
            return Ok(());
        };
        conversation
            .compact(&summary, 2, false, MAX_VERBATIM_CLIENT_MESSAGES)
            .await?;
        let after = conversation.estimate_tokens();
        *counters.entry("compactions".into()).or_insert(0) += 1;
        self.emit(LoopEvent::ContextCompacted {
            before_tokens: before,
            after_tokens: after,
        })
        .await;
        if conversation.needs_compaction() {
            *counters
                .entry("compaction_insufficient".into())
                .or_insert(0) += 1;
        }
        if let Some(block) = self
            .reminder_hub
            .fire(ReminderPoint::PostCompact, ctx, None, None)
            .await
        {
            self.inject_reminder(conversation, ReminderPoint::PostCompact, &block)
                .await?;
            *counters.entry("reminders".into()).or_insert(0) += 1;
        }
        Ok(())
    }

    async fn inject_reminder(
        &self,
        conversation: &mut NodeConversation,
        point: ReminderPoint,
        block: &str,
    ) -> StoreResult<()> {
        self.emit(LoopEvent::ReminderInjected {
            point,
            body: block.to_string(),
        })
        .await;
        conversation
            .add_user_message_with(block, false, false, None, true, false)
            .await
            .map(|_| ())
    }

    async fn inject_pending_reminder(
        &self,
        conversation: &mut NodeConversation,
        reminder: &Reminder,
    ) -> StoreResult<()> {
        let block = wrap_reminder(std::slice::from_ref(&reminder.body));
        if block.is_empty() {
            return Ok(());
        }
        self.emit(LoopEvent::ReminderInjected {
            point: ReminderPoint::IdleTick,
            body: block.clone(),
        })
        .await;
        match reminder.placement {
            Placement::UserMessage => {
                conversation
                    .add_user_message_with(&block, false, false, None, true, false)
                    .await?;
            }
            Placement::ToolResultTail => {
                let attached = {
                    let messages = conversation.messages_mut();
                    match messages
                        .iter_mut()
                        .rev()
                        .find(|message| message.role == MessageRole::Tool)
                    {
                        Some(last) => {
                            last.content.push_str("\n\n");
                            last.content.push_str(&block);
                            true
                        }
                        None => false,
                    }
                };
                if !attached {
                    conversation
                        .add_user_message_with(&block, false, false, None, true, false)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn emit(&self, event: LoopEvent) {
        self.emitter.emit(event).await;
    }

    fn fail(
        &self,
        counters: &mut BTreeMap<String, i64>,
        error: &str,
        reason: &str,
        started: Instant,
    ) -> AgentResult {
        let mut result = AgentResult::failure(error);
        result.exit_reason = reason.to_string();
        result.latency_ms = started.elapsed().as_millis() as i64;
        result.reliability_stats = counters.clone();
        result
    }

    fn cancel_result(&self, counters: &mut BTreeMap<String, i64>, started: Instant) -> AgentResult {
        self.fail(counters, "Turn cancelled", "cancelled", started)
    }
}

enum ToolDispatch {
    Result(ToolResult),
    Report(AgentReport),
    AskUser(String, bool),
}

#[derive(Default)]
struct BatchOutcome {
    tool_results: Vec<Map<String, Value>>,
    fingerprints: Vec<(String, String)>,
    reported: bool,
    user_input_requested: bool,
    cancelled: bool,
}

struct TurnOutcome {
    final_text: Option<String>,
    tool_results: Vec<Map<String, Value>>,
    reported: bool,
    user_input_requested: bool,
    mark_complete: bool,
    input_tokens: i64,
    output_tokens: i64,
}

fn tool_call_dict(call: &ToolCallEvent) -> Map<String, Value> {
    let mut dict = Map::new();
    dict.insert("id".into(), Value::String(call.tool_use_id.clone()));
    dict.insert("type".into(), Value::String("function".into()));
    dict.insert(
        "function".into(),
        serde_json::json!({
            "name": call.tool_name,
            "arguments": serde_json::to_string(&Value::Object(call.tool_input.clone()))
                .unwrap_or_else(|_| "{}".to_string())
        }),
    );
    dict
}

fn classify_exit_reason(result: &AgentResult) -> String {
    let error = result.error.as_deref().unwrap_or("").to_lowercase();
    if result.success {
        "completed".to_string()
    } else if error.contains("max iterations") {
        "max_iterations".to_string()
    } else if !result.validation_errors.is_empty() || error.contains("input_validation_errors") {
        "validation_error".to_string()
    } else if error.contains("timed out") || error.contains("timeout") {
        "timeout".to_string()
    } else if error.contains("cancel") || error.contains("stopped") {
        "cancelled".to_string()
    } else {
        "failed".to_string()
    }
}

/// Build the initial user message from input data and goal context.
///
/// Parity: `AgentLoop._build_initial_message` (all `input_data` entries,
/// then declared input keys as a fallback).
pub fn build_initial_message(ctx: &AgentContext) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (key, value) in &ctx.input_data {
        if !value.is_null() {
            parts.push(format!("{key}: {}", python_display(value)));
            seen.push(key.clone());
        }
    }
    for key in &ctx.agent_spec.input_keys {
        if !seen.contains(key)
            && let Some(value) = ctx.input_data.get(key)
            && !value.is_null()
        {
            parts.push(format!("{key}: {}", python_display(value)));
        }
    }
    if !ctx.goal_context.is_empty() {
        parts.push(format!("\nGoal: {}", ctx.goal_context));
    }
    parts.join("\n")
}

/// Python `str(value)` / `repr(value)` shape for the initial message.
fn python_display(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(python_repr_display).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Object(map) => {
            let rendered: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("'{}': {}", key, python_repr_display(value)))
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
        other => other.to_string(),
    }
}

fn python_repr_display(value: &Value) -> String {
    match value {
        Value::String(text) => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        other => python_display(other),
    }
}

/// Python list-of-strings `str()` shape (e.g. `['a', 'b']`).
fn python_string_list(items: &[String]) -> String {
    let rendered: Vec<String> = items
        .iter()
        .map(|item| format!("'{}'", item.replace('\\', "\\\\").replace('\'', "\\'")))
        .collect();
    format!("[{}]", rendered.join(", "))
}

fn stamp_local() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M %Z").to_string()
}

fn tail_chars(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        text.to_string()
    } else {
        chars[chars.len() - limit..].iter().collect()
    }
}

/// Test helper: an `AgentSpec` with no output contract.
pub fn plain_spec(id: &str) -> AgentSpec {
    AgentSpec::new(id, id, "test agent")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: agent_loop.py::_build_initial_message
    #[test]
    fn initial_message_uses_input_order_and_python_str() {
        let mut ctx = AgentContext::new("w", AgentSpec::new("w", "W", "d"));
        ctx.set_input_data([
            ("task", json!("write docs")),
            ("count", json!(3)),
            ("payload", json!({"a": [1, "x"], "b": null})),
        ]);
        ctx.goal_context = "ship it".into();
        let message = build_initial_message(&ctx);
        assert_eq!(
            message,
            "task: write docs\ncount: 3\npayload: {'a': [1, 'x'], 'b': None}\n\nGoal: ship it"
        );
    }

    #[test]
    fn initial_message_empty_when_no_input() {
        let ctx = AgentContext::new("w", AgentSpec::new("w", "W", "d"));
        assert_eq!(build_initial_message(&ctx), "");
    }

    #[test]
    fn cancel_handle_is_shared() {
        let loop_ = AgentLoop::new(LoopConfig::default());
        let handle = loop_.cancel_handle();
        assert!(!loop_.cancelled());
        handle.store(true, Ordering::SeqCst);
        assert!(loop_.cancelled());
    }

    #[test]
    fn event_names_match_upstream_literals() {
        assert_eq!(
            LoopEvent::AssistantText {
                content: String::new(),
                snapshot: String::new(),
                iteration: 0,
                inner_turn: 0,
            }
            .event_name(),
            "llm_text_delta"
        );
        assert_eq!(
            LoopEvent::ToolCallStarted {
                tool_use_id: String::new(),
                tool_name: String::new(),
                tool_input: Map::new(),
            }
            .event_name(),
            "tool_call_started"
        );
    }

    #[test]
    fn exit_reason_classification() {
        let mut result = AgentResult::failure("Max iterations (50) reached without acceptance");
        assert_eq!(classify_exit_reason(&result), "max_iterations");
        result.error = Some("Turn cancelled".into());
        assert_eq!(classify_exit_reason(&result), "cancelled");
        result.error = Some("LLM stream failed: timeout".into());
        assert_eq!(classify_exit_reason(&result), "timeout");
        assert_eq!(classify_exit_reason(&AgentResult::new(true)), "completed");
    }
}
