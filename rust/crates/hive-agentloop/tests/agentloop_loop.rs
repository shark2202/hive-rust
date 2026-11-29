//! Integration tests for the agent loop.
//!
//! Parity: `framework/agent_loop/tests/` and the equivalent
//! `go_hive/go-hive/internal/agentloop/*_test.go` cases (loop, tool batching,
//! streaming order, cancellation, errors, compaction, reminders, cursor
//! restore, non-ASCII, concurrency).
//!
//! ADR-012: every external effect is scripted; no network is touched.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hive_agentloop::{
    AgentContext, AgentLoop, AgentResult, AgentSpec, ConversationStore, LoopConfig, LoopEmitter,
    LoopEvent, MemoryConversationStore, NodeConversation, Reminder, ReminderContext, ReminderHub,
    ReminderPoint, ReminderSource, ReportSink, StoreError, StoreResult, ToolExecutor, plain_spec,
};
use hive_llm::{CompletionRequest, LlmError, LlmProvider, LlmResponse, StreamEvent, ToolResult};
use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Scripted fakes
// ---------------------------------------------------------------------------

struct ScriptedProvider {
    model: String,
    script: Mutex<VecDeque<Vec<StreamEvent>>>,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl ScriptedProvider {
    fn new(scripts: Vec<Vec<StreamEvent>>) -> Arc<Self> {
        Arc::new(Self {
            model: "fake-model".to_string(),
            script: Mutex::new(scripts.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn complete(&self, _request: CompletionRequest) -> Result<LlmResponse, LlmError> {
        Ok(LlmResponse::new("", self.model.clone()))
    }

    async fn stream(&self, request: CompletionRequest) -> Result<Vec<StreamEvent>, LlmError> {
        self.requests.lock().unwrap().push(request);
        let mut script = self.script.lock().unwrap();
        script
            .pop_front()
            .ok_or_else(|| LlmError::provider("script exhausted"))
    }
}

fn finish(input: i64, output: i64) -> StreamEvent {
    StreamEvent::Finish {
        stop_reason: "stop".into(),
        input_tokens: input,
        output_tokens: output,
        cached_tokens: 0,
        cache_creation_tokens: 0,
        cost_usd: 0.0,
        credits: None,
        model: "fake-model".into(),
        thinking_blocks: Vec::new(),
        reasoning_content: String::new(),
    }
}

fn text_turn(text: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta {
            content: text.into(),
            snapshot: text.into(),
        },
        StreamEvent::TextEnd {
            full_text: text.into(),
        },
        finish(10, 5),
    ]
}

fn tool_turn(text: &str, calls: &[(&str, &str, Value)]) -> Vec<StreamEvent> {
    let mut events = vec![StreamEvent::TextDelta {
        content: text.into(),
        snapshot: text.into(),
    }];
    for (id, name, input) in calls {
        events.push(StreamEvent::ToolCall {
            tool_use_id: (*id).to_string(),
            tool_name: (*name).to_string(),
            tool_input: input.as_object().cloned().unwrap_or_default(),
        });
    }
    events.push(StreamEvent::TextEnd {
        full_text: text.into(),
    });
    events.push(finish(10, 5));
    events
}

#[derive(Default)]
struct RecordingExecutor {
    calls: Mutex<Vec<(String, Map<String, Value>)>>,
    error: Option<String>,
}

impl RecordingExecutor {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn failing(error: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            error: Some(error.to_string()),
        })
    }

    fn call_names(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[async_trait]
impl ToolExecutor for RecordingExecutor {
    async fn execute(
        &self,
        tool_use_id: &str,
        tool_name: &str,
        tool_input: &Map<String, Value>,
    ) -> hive_agentloop::AgentLoopResult<ToolResult> {
        self.calls
            .lock()
            .unwrap()
            .push((tool_name.to_string(), tool_input.clone()));
        if let Some(error) = &self.error {
            return Err(hive_agentloop::AgentLoopError::Tool(error.clone()));
        }
        Ok(ToolResult {
            tool_use_id: tool_use_id.to_string(),
            content: format!("result:{tool_name}"),
            ..ToolResult::default()
        })
    }
}

/// Executor that flips the loop's cancel flag during its first call.
struct CancellingExecutor {
    cancel: Arc<AtomicBool>,
    calls: AtomicUsize,
}

#[async_trait]
impl ToolExecutor for CancellingExecutor {
    async fn execute(
        &self,
        tool_use_id: &str,
        tool_name: &str,
        _tool_input: &Map<String, Value>,
    ) -> hive_agentloop::AgentLoopResult<ToolResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        Ok(ToolResult {
            tool_use_id: tool_use_id.to_string(),
            content: format!("started:{tool_name}"),
            ..ToolResult::default()
        })
    }
}

#[derive(Default)]
struct RecordingEmitter {
    events: Mutex<Vec<LoopEvent>>,
}

impl RecordingEmitter {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn events(&self) -> Vec<LoopEvent> {
        self.events.lock().unwrap().clone()
    }

    fn names(&self) -> Vec<&'static str> {
        self.events().iter().map(LoopEvent::event_name).collect()
    }

    fn position(&self, predicate: impl Fn(&LoopEvent) -> bool) -> Option<usize> {
        self.events().iter().position(predicate)
    }
}

#[async_trait]
impl LoopEmitter for RecordingEmitter {
    async fn emit(&self, event: LoopEvent) {
        self.events.lock().unwrap().push(event);
    }
}

struct CountingReminderSource {
    rendered: AtomicUsize,
    body: String,
    points: Vec<ReminderPoint>,
}

impl CountingReminderSource {
    fn new(body: &str, points: Vec<ReminderPoint>) -> Arc<Self> {
        Arc::new(Self {
            rendered: AtomicUsize::new(0),
            body: body.into(),
            points,
        })
    }
}

#[async_trait]
impl ReminderSource for CountingReminderSource {
    fn name(&self) -> &str {
        "counting"
    }

    fn points(&self) -> Vec<ReminderPoint> {
        self.points.clone()
    }

    async fn render(&self, _rctx: &ReminderContext) -> Option<Reminder> {
        self.rendered.fetch_add(1, Ordering::SeqCst);
        Some(Reminder::new(self.body.clone(), "counting"))
    }
}

fn worker_ctx(provider: Arc<dyn LlmProvider>, input: &[(&str, Value)]) -> AgentContext {
    let mut ctx = AgentContext::new("worker", plain_spec("worker"));
    ctx.llm = Some(provider);
    ctx.set_input_data(input.iter().map(|(key, value)| (*key, value.clone())));
    ctx
}

/// Store wrapper that can inject failures for specific operations.
struct FlakyStore {
    inner: MemoryConversationStore,
    fail_part: AtomicBool,
    fail_meta: AtomicBool,
    fail_cursor: AtomicBool,
    fail_partial: AtomicBool,
    fail_clear_partial: AtomicBool,
    fail_delete: AtomicBool,
}

impl FlakyStore {
    fn new(fail_cursor: bool, fail_partial: bool, fail_delete: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryConversationStore::new(),
            fail_part: AtomicBool::new(false),
            fail_meta: AtomicBool::new(false),
            fail_cursor: AtomicBool::new(fail_cursor),
            fail_partial: AtomicBool::new(fail_partial),
            fail_clear_partial: AtomicBool::new(false),
            fail_delete: AtomicBool::new(fail_delete),
        })
    }

    fn fail_part(self: &Arc<Self>) -> &Arc<Self> {
        self.fail_part.store(true, Ordering::SeqCst);
        self
    }
    fn fail_meta(self: &Arc<Self>) -> &Arc<Self> {
        self.fail_meta.store(true, Ordering::SeqCst);
        self
    }
    fn fail_clear_partial(self: &Arc<Self>) -> &Arc<Self> {
        self.fail_clear_partial.store(true, Ordering::SeqCst);
        self
    }
    fn set_fail_cursor(&self, value: bool) {
        self.fail_cursor.store(value, Ordering::SeqCst);
    }
}

#[async_trait]
impl ConversationStore for FlakyStore {
    async fn write_part(&self, seq: i64, data: Value) -> StoreResult<()> {
        if self.fail_part.load(Ordering::SeqCst) {
            return Err(StoreError::Message("part write failed".into()));
        }
        self.inner.write_part(seq, data).await
    }
    async fn read_parts(&self) -> StoreResult<Vec<Value>> {
        self.inner.read_parts().await
    }
    async fn write_meta(&self, data: Map<String, Value>) -> StoreResult<()> {
        if self.fail_meta.load(Ordering::SeqCst) {
            return Err(StoreError::Message("meta write failed".into()));
        }
        self.inner.write_meta(data).await
    }
    async fn read_meta(&self) -> StoreResult<Option<Map<String, Value>>> {
        self.inner.read_meta().await
    }
    async fn write_cursor(&self, data: Map<String, Value>) -> StoreResult<()> {
        if self.fail_cursor.load(Ordering::SeqCst) {
            return Err(StoreError::Message("cursor write failed".into()));
        }
        self.inner.write_cursor(data).await
    }
    async fn read_cursor(&self) -> StoreResult<Option<Map<String, Value>>> {
        self.inner.read_cursor().await
    }
    async fn delete_parts_before(&self, seq: i64, run_id: Option<&str>) -> StoreResult<()> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(StoreError::Message("stale delete failed".into()));
        }
        self.inner.delete_parts_before(seq, run_id).await
    }
    async fn write_partial(&self, seq: i64, data: Value) -> StoreResult<()> {
        if self.fail_partial.load(Ordering::SeqCst) {
            return Err(StoreError::Message("partial write failed".into()));
        }
        self.inner.write_partial(seq, data).await
    }
    async fn read_partial(&self, seq: i64) -> StoreResult<Option<Value>> {
        self.inner.read_partial(seq).await
    }
    async fn read_all_partials(&self) -> StoreResult<Vec<Value>> {
        self.inner.read_all_partials().await
    }
    async fn clear_partial(&self, seq: i64) -> StoreResult<()> {
        if self.fail_clear_partial.load(Ordering::SeqCst) {
            return Err(StoreError::Message("clear partial failed".into()));
        }
        self.inner.clear_partial(seq).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// Parity: agent_loop.py::_execute_impl acceptance path
#[tokio::test]
async fn normal_turn_completes_and_persists_messages() {
    let provider = ScriptedProvider::new(vec![text_turn("all done")]);
    let emitter = RecordingEmitter::new();
    let loop_ = AgentLoop::new(LoopConfig::default()).with_emitter(emitter.clone());
    let ctx = worker_ctx(provider.clone(), &[("task", json!("say hi"))]);

    let result = loop_.execute(&ctx).await;
    assert!(result.success, "error={:?}", result.error);
    assert_eq!(result.exit_reason, "completed");
    assert_eq!(result.tool_calls_used, 0);
    assert_eq!(provider.request_count(), 1);

    let conversation = result.conversation.as_ref().unwrap().as_array().unwrap();
    assert_eq!(conversation.len(), 2);
    assert_eq!(conversation[0]["role"], json!("user"));
    assert!(
        conversation[0]["content"]
            .as_str()
            .unwrap()
            .contains("task: say hi")
    );
    assert_eq!(conversation[1]["role"], json!("assistant"));
    assert_eq!(conversation[1]["content"], json!("all done"));

    // System prompt reaches the provider; message history excludes it.
    let request = &provider.requests()[0];
    assert_eq!(request.messages.len(), 1);
    assert_eq!(request.messages[0]["role"], json!("user"));
    assert_eq!(request.max_tokens, Some(4096));

    assert_eq!(emitter.names().first().copied(), Some("loop_state_changed"));
    assert!(emitter.names().contains(&"node_loop_started"));
    assert!(emitter.names().contains(&"llm_text_delta"));
    assert!(emitter.names().contains(&"judge_verdict"));
}

// Parity: agent_loop.py::_run_turn_loop tool dispatch + result backfill
#[tokio::test]
async fn tool_call_loop_executes_and_feeds_results_back() {
    let provider = ScriptedProvider::new(vec![
        tool_turn("searching", &[("t1", "search", json!({"q": "rust"}))]),
        text_turn("found it"),
    ]);
    let executor = RecordingExecutor::new();
    let emitter = RecordingEmitter::new();
    let loop_ = AgentLoop::new(LoopConfig::default())
        .with_tool_executor(executor.clone())
        .with_emitter(emitter.clone());
    let ctx = worker_ctx(provider.clone(), &[("task", json!("search"))]);

    let result = loop_.execute(&ctx).await;
    assert!(result.success, "error={:?}", result.error);
    assert_eq!(result.tool_calls_used, 1);
    assert_eq!(executor.call_names(), vec!["search"]);
    assert_eq!(provider.request_count(), 2);

    let conversation = result.conversation.as_ref().unwrap().as_array().unwrap();
    let roles: Vec<&str> = conversation
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);
    assert_eq!(conversation[1]["tool_calls"][0]["id"], json!("t1"));
    assert_eq!(conversation[2]["tool_use_id"], json!("t1"));
    assert_eq!(conversation[2]["content"], json!("result:search"));

    // Second request carries the full tool exchange.
    let second = &provider.requests()[1];
    assert_eq!(second.messages.len(), 3);
    assert_eq!(second.messages[2]["role"], json!("tool"));
}

// Parity: internals/event_publishing.py event ordering
#[tokio::test]
async fn streaming_event_order_is_text_then_tool_then_result() {
    let provider = ScriptedProvider::new(vec![
        tool_turn("calling", &[("t1", "read", json!({"path": "a"}))]),
        text_turn("done"),
    ]);
    let executor = RecordingExecutor::new();
    let emitter = RecordingEmitter::new();
    let loop_ = AgentLoop::new(LoopConfig::default())
        .with_tool_executor(executor)
        .with_emitter(emitter.clone());

    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("go"))]))
        .await;
    assert!(result.success);

    let text = emitter
        .position(|event| matches!(event, LoopEvent::AssistantText { .. }))
        .unwrap();
    let started = emitter
        .position(|event| matches!(event, LoopEvent::ToolCallStarted { .. }))
        .unwrap();
    let completed = emitter
        .position(|event| matches!(event, LoopEvent::ToolCallCompleted { .. }))
        .unwrap();
    let turn = emitter
        .position(|event| matches!(event, LoopEvent::LlmTurnComplete { .. }))
        .unwrap();
    let last_text = emitter
        .position(
            |event| matches!(event, LoopEvent::AssistantText { content, .. } if content == "done"),
        )
        .unwrap();

    assert!(
        text < turn,
        "text delta must precede the turn-complete event"
    );
    assert!(turn < started, "turn completes before tool dispatch");
    assert!(started < completed);
    assert!(completed < last_text);

    let delta = emitter.events().into_iter().find_map(|event| match event {
        LoopEvent::AssistantText {
            content, snapshot, ..
        } => Some((content, snapshot)),
        _ => None,
    });
    assert_eq!(delta, Some(("calling".into(), "calling".into())));
}

// Parity: cancel_current_turn / stop semantics
#[tokio::test]
async fn cancel_before_execute_skips_llm() {
    let provider = ScriptedProvider::new(vec![text_turn("never")]);
    let loop_ = AgentLoop::new(LoopConfig::default());
    loop_.cancel();
    let result = loop_
        .execute(&worker_ctx(provider.clone(), &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "cancelled");
    assert_eq!(result.error.as_deref(), Some("Turn cancelled"));
    assert_eq!(provider.request_count(), 0);
}

#[tokio::test]
async fn cancel_during_tool_batch_stops_remaining_calls() {
    let provider = ScriptedProvider::new(vec![tool_turn(
        "two calls",
        &[
            ("t1", "read", json!({"path": "a"})),
            ("t2", "read", json!({"path": "b"})),
        ],
    )]);
    let loop_ = AgentLoop::new(LoopConfig::default());
    let executor = Arc::new(CancellingExecutor {
        cancel: loop_.cancel_handle(),
        calls: AtomicUsize::new(0),
    });
    let loop_ = loop_.with_tool_executor(executor.clone());

    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "cancelled");
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
}

// Parity: guard + LLM stream error mapping
#[tokio::test]
async fn missing_llm_is_a_guard_failure() {
    let ctx = worker_ctx(ScriptedProvider::new(Vec::new()), &[]);
    let ctx = AgentContext { llm: None, ..ctx };
    let result = AgentLoop::new(LoopConfig::default()).execute(&ctx).await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "guard_failure");
    assert_eq!(result.error.as_deref(), Some("LLM provider not available"));
}

struct FailingProvider;

#[async_trait]
impl LlmProvider for FailingProvider {
    fn model_name(&self) -> &str {
        "boom"
    }
    fn complete(&self, _request: CompletionRequest) -> Result<LlmResponse, LlmError> {
        Err(LlmError::provider("boom"))
    }
    async fn stream(&self, _request: CompletionRequest) -> Result<Vec<StreamEvent>, LlmError> {
        Err(LlmError::provider("provider exploded"))
    }
}

#[tokio::test]
async fn llm_errors_and_stream_errors_are_reported() {
    let loop_ = AgentLoop::new(LoopConfig::default());
    let ctx = worker_ctx(Arc::new(FailingProvider), &[("task", json!("x"))]);
    let result = loop_.execute(&ctx).await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "llm_error");
    assert!(result.error.unwrap().contains("provider exploded"));

    let nonrecoverable = ScriptedProvider::new(vec![vec![StreamEvent::Error {
        error: "upstream 429".into(),
        recoverable: false,
        error_type: Some("rate_limit".into()),
        upstream_status: Some(429),
    }]]);
    let result = AgentLoop::new(LoopConfig::default())
        .execute(&worker_ctx(nonrecoverable, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "stream_error");
    assert!(result.error.unwrap().contains("Stream error: upstream 429"));
}

#[tokio::test]
async fn tool_executor_errors_become_recoverable_tool_results() {
    let provider = ScriptedProvider::new(vec![
        tool_turn("try", &[("t1", "read", json!({"path": "a"}))]),
        text_turn("recovered"),
    ]);
    let emitter = RecordingEmitter::new();
    let loop_ = AgentLoop::new(LoopConfig::default())
        .with_tool_executor(RecordingExecutor::failing("disk offline"))
        .with_emitter(emitter);
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(result.success, "error={:?}", result.error);
    let conversation = result.conversation.unwrap();
    let messages = conversation.as_array().unwrap();
    let tool = messages
        .iter()
        .find(|message| message["role"] == json!("tool"))
        .unwrap();
    assert_eq!(tool["is_error"], json!(true));
    assert!(tool["content"].as_str().unwrap().contains("disk offline"));
}

// Parity: compaction.py:481-500 — without an LLM summary the conversation is
// left intact (never replaced by a destructive deterministic summary).
#[tokio::test]
async fn compaction_without_compactor_leaves_conversation_intact() {
    let provider = ScriptedProvider::new(vec![text_turn("compacted ok")]);
    let emitter = RecordingEmitter::new();
    let config = LoopConfig {
        max_context_tokens: 60,
        compaction_buffer_tokens: 0,
        compaction_buffer_ratio: 0.0,
        compaction_warning_buffer_tokens: 10,
        ..LoopConfig::default()
    };
    let loop_ = AgentLoop::new(config).with_emitter(emitter.clone());
    let ctx = worker_ctx(provider, &[("task", json!("x".repeat(600)))]);

    let result = loop_.execute(&ctx).await;
    assert!(result.success, "error={:?}", result.error);
    assert!(
        !emitter
            .events()
            .iter()
            .any(|event| matches!(event, LoopEvent::ContextCompacted { .. }))
    );
    let messages = result.conversation.unwrap();
    let messages = messages.as_array().unwrap();
    assert_eq!(messages.len(), 2);
    // The full (oversized) user message is preserved, not summarized away.
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .ends_with(&"x".repeat(600))
    );
    assert_eq!(messages[1]["content"], json!("compacted ok"));
}

// Parity: reminders.py::ReminderHub bind/fire/dedup
#[tokio::test]
async fn session_start_reminder_is_injected_once_before_user_message() {
    let provider = ScriptedProvider::new(vec![text_turn("ok")]);
    let emitter = RecordingEmitter::new();
    let source =
        CountingReminderSource::new("situational frame", vec![ReminderPoint::SessionStart]);
    let hub = Arc::new(ReminderHub::new());
    hub.register(source.clone());
    let loop_ = AgentLoop::new(LoopConfig::default())
        .with_emitter(emitter.clone())
        .with_reminder_hub(hub);

    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("go"))]))
        .await;
    assert!(result.success);
    assert_eq!(source.rendered.load(Ordering::SeqCst), 1);
    let messages = result.conversation.unwrap();
    let messages = messages.as_array().unwrap();
    assert_eq!(messages[0]["role"], json!("user"));
    assert_eq!(messages[0]["is_system_reminder"], json!(true));
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("situational frame")
    );
    assert_eq!(messages[1]["role"], json!("user"));
    assert!(
        messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("task: go")
    );

    let injected = emitter
        .events()
        .iter()
        .filter(|event| matches!(event, LoopEvent::ReminderInjected { .. }))
        .count();
    assert_eq!(injected, 1);
}

// Parity: cursor_persistence.py resume
#[tokio::test]
async fn conversation_resumes_from_store() {
    let store: Arc<dyn ConversationStore> = Arc::new(MemoryConversationStore::new());
    let first_provider = ScriptedProvider::new(vec![text_turn("first answer")]);
    let first_loop = AgentLoop::new(LoopConfig::default()).with_store(store.clone());
    let ctx = worker_ctx(first_provider, &[("task", json!("remember me"))]);
    let first = first_loop.execute(&ctx).await;
    assert!(first.success);
    assert_eq!(first.conversation.unwrap().as_array().unwrap().len(), 2);

    let second_provider = ScriptedProvider::new(vec![text_turn("second answer")]);
    let second_loop = AgentLoop::new(LoopConfig::default()).with_store(store);
    let second = second_loop
        .execute(&worker_ctx(
            second_provider.clone(),
            &[("task", json!("again"))],
        ))
        .await;
    assert!(second.success, "error={:?}", second.error);

    let request = &second_provider.requests()[0];
    // Restored history ends with the assistant turn, so the loop appends
    // upstream's continuation prompt before re-streaming.
    assert_eq!(request.messages.len(), 3);
    assert_eq!(request.messages[0]["role"], json!("user"));
    assert_eq!(request.messages[1]["role"], json!("assistant"));
    assert_eq!(request.messages[1]["content"], json!("first answer"));
    assert_eq!(request.messages[2]["role"], json!("user"));
    assert!(
        request.messages[2]["content"]
            .as_str()
            .unwrap()
            .contains("Continue working")
    );

    let messages = second.conversation.unwrap();
    let messages = messages.as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[3]["content"], json!("second answer"));
}

// Parity: R-013 non-ASCII handling end to end
#[tokio::test]
async fn non_ascii_input_and_output_are_preserved() {
    let provider = ScriptedProvider::new(vec![
        tool_turn("正在查找 🌍", &[("t1", "search", json!({"q": "你好"}))]),
        text_turn("完成 ✅ 结果是 42"),
    ]);
    let executor = RecordingExecutor::new();
    let loop_ = AgentLoop::new(LoopConfig::default()).with_tool_executor(executor.clone());
    let ctx = worker_ctx(provider, &[("任务", json!("写文档"))]);
    let result = loop_.execute(&ctx).await;
    assert!(result.success, "error={:?}", result.error);

    assert_eq!(
        executor.calls.lock().unwrap()[0].1.get("q"),
        Some(&json!("你好"))
    );
    let messages = result.conversation.unwrap();
    let messages = messages.as_array().unwrap();
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("任务: 写文档")
    );
    assert_eq!(messages[1]["content"], json!("正在查找 🌍"));
    assert_eq!(messages[3]["content"], json!("完成 ✅ 结果是 42"));
}

// Parity: report_to_parent terminal path
#[tokio::test]
async fn report_to_parent_records_and_ends_the_worker() {
    let provider = ScriptedProvider::new(vec![tool_turn(
        "reporting",
        &[(
            "t1",
            "report_to_parent",
            json!({"status": "success", "summary": "did it", "data": {"n": 1}}),
        )],
    )]);
    let reports: Arc<Mutex<Vec<hive_agentloop::AgentReport>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_reports = reports.clone();
    let sink: ReportSink = Arc::new(move |report| sink_reports.lock().unwrap().push(report));
    let loop_ = AgentLoop::new(LoopConfig::default()).with_report_sink(sink);

    let result = loop_
        .execute(&worker_ctx(provider.clone(), &[("task", json!("x"))]))
        .await;
    assert!(result.success);
    assert_eq!(result.exit_reason, "reported");
    assert_eq!(provider.request_count(), 1);
    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].status, "success");
    assert_eq!(reports[0].summary, "did it");
    assert_eq!(reports[0].data.get("n"), Some(&json!(1)));
}

// Parity: set_output withdrawal
#[tokio::test]
async fn set_output_is_refused_with_upstream_message() {
    let provider = ScriptedProvider::new(vec![
        tool_turn("setting", &[("t1", "set_output", json!({"key": "k"}))]),
        text_turn("ok"),
    ]);
    let loop_ = AgentLoop::new(LoopConfig::default());
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(result.success);
    let messages = result.conversation.unwrap();
    let tool = messages
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == json!("tool"))
        .unwrap();
    assert_eq!(tool["is_error"], json!(true));
    assert_eq!(
        tool["content"],
        json!("set_output is no longer available. Report your results via conversation instead.")
    );
}

// Parity: tool_call_budget hard stop defers the rest of the batch
#[tokio::test]
async fn per_turn_tool_budget_defers_remaining_calls() {
    let provider = ScriptedProvider::new(vec![
        tool_turn(
            "two",
            &[
                ("t1", "read", json!({"path": "a"})),
                ("t2", "read", json!({"path": "b"})),
            ],
        ),
        text_turn("done"),
    ]);
    let executor = RecordingExecutor::new();
    let config = LoopConfig {
        tool_call_budget: 1,
        tool_call_hard_multiple: 1,
        ..LoopConfig::default()
    };
    let hub = Arc::new(ReminderHub::new());
    let loop_ = AgentLoop::new(config)
        .with_tool_executor(executor.clone())
        .with_reminder_hub(hub.clone());
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(result.success, "error={:?}", result.error);
    assert_eq!(executor.call_names(), vec!["read"]);
    assert_eq!(result.tool_calls_used, 1);

    let messages = result.conversation.unwrap();
    let tools: Vec<&Value> = messages
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == json!("tool"))
        .collect();
    assert_eq!(tools.len(), 2);
    // Deferral is a neutral advisory (is_error=false), matching upstream.
    // `to_storage_dict` omits the default-false flag, so assert it is not true.
    assert_ne!(tools[1]["is_error"], json!(true));
    assert_eq!(
        tools[1]["content"],
        json!(
            "[Not executed — the tool-call budget hard stop was reached before this call. This is not an error and the call did not fail; re-issue it on the next turn if still needed.]"
        )
    );
    // One consolidated advisory for the whole overflow: it is either still
    // queued on the hub for the next iteration boundary or already drained
    // into the conversation as a system reminder. Either shape is upstream
    // parity; what matters is one merged body, not N per-call errors.
    let advisory =
        "1 tool call(s) were deferred: you hit the tool-call budget hard stop of 1 calls";
    let pending = hub.take_pending();
    let pending_hit = pending
        .iter()
        .any(|reminder| reminder.body.contains(advisory));
    let conversation_hit = messages.as_array().unwrap().iter().any(|message| {
        message["content"]
            .as_str()
            .is_some_and(|content| content.contains(advisory))
    });
    assert!(
        pending_hit || conversation_hit,
        "consolidated advisory missing; pending={pending:?}"
    );
}

// Parity: stall_detector.py::is_tool_doom_loop integration
#[tokio::test]
async fn repeated_identical_tool_turns_trip_the_doom_loop_breaker() {
    let provider = ScriptedProvider::new(vec![
        tool_turn("a", &[("t1", "read", json!({"path": "a"}))]),
        tool_turn("b", &[("t2", "read", json!({"path": "a"}))]),
        tool_turn("c", &[("t3", "read", json!({"path": "a"}))]),
    ]);
    let executor = RecordingExecutor::new();
    let config = LoopConfig {
        tool_doom_loop_threshold: 3,
        stall_similarity_threshold: 1.1,
        ..LoopConfig::default()
    };
    let loop_ = AgentLoop::new(config).with_tool_executor(executor.clone());
    let result = loop_
        .execute(&worker_ctx(provider.clone(), &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "doom_loop");
    assert!(result.error.unwrap().contains("Doom loop detected: 3"));
    assert_eq!(executor.call_names(), vec!["read", "read", "read"]);
    assert_eq!(provider.request_count(), 3);
}

// Parity: concurrency — one loop instance serves independent sessions
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_executions_do_not_share_conversation_state() {
    let loop_ = Arc::new(AgentLoop::new(LoopConfig::default()));
    let first_provider = ScriptedProvider::new(vec![text_turn("first")]);
    let second_provider = ScriptedProvider::new(vec![text_turn("second")]);
    let first_ctx = worker_ctx(first_provider.clone(), &[("task", json!("one"))]);
    let second_ctx = worker_ctx(second_provider.clone(), &[("task", json!("two"))]);

    let (first, second) = tokio::join!(loop_.execute(&first_ctx), loop_.execute(&second_ctx));
    assert!(first.success);
    assert!(second.success);
    assert_eq!(first_provider.request_count(), 1);
    assert_eq!(second_provider.request_count(), 1);
    let first_messages = first.conversation.unwrap();
    let second_messages = second.conversation.unwrap();
    assert_eq!(
        first_messages.as_array().unwrap()[1]["content"],
        json!("first")
    );
    assert_eq!(
        second_messages.as_array().unwrap()[1]["content"],
        json!("second")
    );
}

// Parity: judge retry injects feedback and continues the outer loop
#[tokio::test]
async fn judge_retry_injects_feedback_then_accepts() {
    struct FirstRetryJudge {
        calls: AtomicUsize,
    }
    #[async_trait]
    impl hive_agentloop::JudgeProtocol for FirstRetryJudge {
        async fn evaluate(&self, _context: Map<String, Value>) -> hive_agentloop::JudgeVerdict {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                hive_agentloop::JudgeVerdict::retry(Some("please continue".into()))
            } else {
                hive_agentloop::JudgeVerdict::accept()
            }
        }
    }
    let provider = ScriptedProvider::new(vec![text_turn("first"), text_turn("second")]);
    let judge = Arc::new(FirstRetryJudge {
        calls: AtomicUsize::new(0),
    });
    let loop_ = AgentLoop::new(LoopConfig::default()).with_judge(judge.clone());
    let result = loop_
        .execute(&worker_ctx(provider.clone(), &[("task", json!("x"))]))
        .await;
    assert!(result.success, "error={:?}", result.error);
    assert_eq!(provider.request_count(), 2);
    assert_eq!(judge.calls.load(Ordering::SeqCst), 2);
    let messages = result.conversation.unwrap();
    let contents: Vec<&str> = messages
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .collect();
    assert!(contents.contains(&"please continue"));
}

// Parity: max_iterations exhaustion
#[tokio::test]
async fn max_iterations_returns_a_typed_failure() {
    let provider = ScriptedProvider::new(vec![text_turn("again"), text_turn("again")]);
    struct RejectJudge;
    #[async_trait]
    impl hive_agentloop::JudgeProtocol for RejectJudge {
        async fn evaluate(&self, _context: Map<String, Value>) -> hive_agentloop::JudgeVerdict {
            hive_agentloop::JudgeVerdict::retry(Some(String::new()))
        }
    }
    let config = LoopConfig {
        max_iterations: 2,
        stall_similarity_threshold: 1.1,
        ..LoopConfig::default()
    };
    let loop_ = AgentLoop::new(config).with_judge(Arc::new(RejectJudge));
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "max_iterations");
    assert!(result.error.unwrap().contains("Max iterations (2)"));
}

// Parity: agent_loop.py:4665-4672 — a recoverable stream error with no
// content is a ConnectionError, never a successful completion.
#[tokio::test]
async fn recoverable_stream_error_without_content_fails() {
    let provider = ScriptedProvider::new(vec![vec![StreamEvent::Error {
        error: "rate limited".into(),
        recoverable: true,
        error_type: Some("rate_limit".into()),
        upstream_status: Some(429),
    }]]);
    let result = AgentLoop::new(LoopConfig::default())
        .execute(&worker_ctx(provider.clone(), &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "stream_error");
    assert_eq!(
        result.error.as_deref(),
        Some("Stream failed with recoverable error: rate limited")
    );
    assert_eq!(provider.request_count(), 1);
}

// Parity: agent_loop.py:2497-2532 — ghost empty stream with missing outputs
// nudges, then fails; it never completes successfully.
#[tokio::test]
async fn empty_finish_with_missing_outputs_fails_after_threshold() {
    let provider = ScriptedProvider::new(vec![vec![finish(10, 0)], vec![finish(10, 0)]]);
    let mut spec = plain_spec("worker");
    spec.output_keys = vec!["answer".into()];
    let mut ctx = AgentContext::new("worker", spec);
    ctx.llm = Some(provider.clone());
    ctx.set_input_data([("task", json!("x"))]);
    let config = LoopConfig {
        stall_detection_threshold: 2,
        ..LoopConfig::default()
    };
    let result = AgentLoop::new(config).execute(&ctx).await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "ghost_stream");
    assert_eq!(
        result.error.as_deref(),
        Some("Ghost empty stream: 2 consecutive empty responses with missing outputs ['answer']")
    );
    assert_eq!(provider.request_count(), 2);
    let messages = result.conversation.unwrap();
    assert!(messages.as_array().unwrap().iter().any(|message| {
        message["content"]
            .as_str()
            .is_some_and(|content| content.contains("[System: Your response was empty."))
    }));
}

// Parity: agent_loop.py:2542-2568 — forever-alive node (no output_keys)
// nudges, then parks for the user (`_await_user_input(EMPTY_RESPONSES)`).
#[tokio::test]
async fn empty_finish_without_output_keys_parks_for_user() {
    let provider = ScriptedProvider::new(vec![vec![finish(5, 0)], vec![finish(5, 0)]]);
    let config = LoopConfig {
        stall_detection_threshold: 2,
        ..LoopConfig::default()
    };
    let result = AgentLoop::new(config)
        .execute(&worker_ctx(provider.clone(), &[("task", json!("x"))]))
        .await;
    assert!(result.success, "park is not a failure: {:?}", result.error);
    assert_eq!(result.exit_reason, "empty_responses");
    assert_eq!(result.error, None);
    assert_eq!(
        result.reliability_stats.get("empty_responses_parked"),
        Some(&1)
    );
    assert_eq!(provider.request_count(), 2);
}

// Parity: agent_loop.py:2473-2496 — an empty response is accepted only when
// the node has output_keys and every required output is already set.
#[tokio::test]
async fn empty_finish_with_satisfied_outputs_completes() {
    let store: Arc<dyn ConversationStore> = Arc::new(MemoryConversationStore::new());
    let config = LoopConfig::default();
    let mut conversation = NodeConversation::new(
        "",
        &config,
        Some(vec!["answer".into()]),
        Some(store.clone()),
        None,
    );
    conversation
        .add_user_message("perform the task")
        .await
        .unwrap();
    let mut cursor = store.read_cursor().await.unwrap().unwrap_or_default();
    cursor.insert("outputs".into(), json!({"answer": "42"}));
    store.write_cursor(cursor).await.unwrap();

    let provider = ScriptedProvider::new(vec![vec![finish(5, 0)]]);
    let mut spec = plain_spec("worker");
    spec.output_keys = vec!["answer".into()];
    let mut ctx = AgentContext::new("worker", spec);
    ctx.llm = Some(provider);
    let result = AgentLoop::new(config).with_store(store).execute(&ctx).await;
    assert!(result.success, "error={:?}", result.error);
    assert_eq!(result.exit_reason, "completed");
    assert_eq!(result.output.get("answer"), Some(&json!("42")));
}

struct AlwaysRetryJudge;

#[async_trait]
impl hive_agentloop::JudgeProtocol for AlwaysRetryJudge {
    async fn evaluate(&self, _context: Map<String, Value>) -> hive_agentloop::JudgeVerdict {
        hive_agentloop::JudgeVerdict::retry(Some(String::new()))
    }
}

// Parity: cursor_persistence.py:183 — cursor write failures propagate.
#[tokio::test]
async fn cursor_write_failure_propagates() {
    // Seed a resumable conversation while cursor writes succeed, then inject
    // the failure so the loop's own checkpoint hits it.
    let store = FlakyStore::new(false, false, false);
    let config = LoopConfig::default();
    let mut conversation = NodeConversation::new("", &config, None, Some(store.clone()), None);
    conversation.add_user_message("seed task").await.unwrap();
    store.set_fail_cursor(true);

    let provider = ScriptedProvider::new(vec![text_turn("hello")]);
    let loop_ = AgentLoop::new(config)
        .with_store(store)
        .with_judge(Arc::new(AlwaysRetryJudge));
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "persistence_error");
    assert_eq!(
        result.error.as_deref(),
        Some("Message persistence failed: cursor write failed")
    );
}

// Parity: conversation.py::_persist — message part / meta / partial-clear
// write failures propagate instead of being dropped.
#[tokio::test]
async fn message_part_write_failure_propagates() {
    let store = FlakyStore::new(false, false, false);
    store.fail_part();
    let provider = ScriptedProvider::new(vec![text_turn("never")]);
    let result = AgentLoop::new(LoopConfig::default())
        .with_store(store)
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "persistence_error");
    assert_eq!(
        result.error.as_deref(),
        Some("Message persistence failed: part write failed")
    );
}

#[tokio::test]
async fn message_meta_write_failure_propagates() {
    let store = FlakyStore::new(false, false, false);
    store.fail_meta();
    let provider = ScriptedProvider::new(vec![text_turn("never")]);
    let result = AgentLoop::new(LoopConfig::default())
        .with_store(store)
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "persistence_error");
    assert_eq!(
        result.error.as_deref(),
        Some("Message persistence failed: meta write failed")
    );
}

#[tokio::test]
async fn message_clear_partial_failure_propagates() {
    let store = FlakyStore::new(false, false, false);
    store.fail_clear_partial();
    let provider = ScriptedProvider::new(vec![text_turn("never")]);
    let result = AgentLoop::new(LoopConfig::default())
        .with_store(store)
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "persistence_error");
    assert_eq!(
        result.error.as_deref(),
        Some("Message persistence failed: clear partial failed")
    );
}

// Parity: conversation.py::checkpoint_partial_assistant — persistence errors
// are no longer swallowed by the loop.
#[tokio::test]
async fn partial_checkpoint_failure_propagates() {
    let store = FlakyStore::new(false, true, false);
    let provider = ScriptedProvider::new(vec![text_turn("hello")]);
    let loop_ = AgentLoop::new(LoopConfig::default()).with_store(store);
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "persistence_error");
    assert_eq!(
        result.error.as_deref(),
        Some("Partial checkpoint failed: partial write failed")
    );
}

// Parity: agent_loop.py::execute restore path — clearing stale parts must not
// hide a store failure.
#[tokio::test]
async fn stale_parts_clear_failure_propagates() {
    let store = FlakyStore::new(false, false, true);
    let provider = ScriptedProvider::new(vec![text_turn("never")]);
    let result = AgentLoop::new(LoopConfig::default())
        .with_store(store)
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(!result.success);
    assert_eq!(result.exit_reason, "restore_failure");
    assert!(
        result
            .error
            .as_deref()
            .unwrap()
            .contains("stale delete failed")
    );
}
#[tokio::test]
async fn loop_result_summary_is_rendered() {
    let provider = ScriptedProvider::new(vec![text_turn("done")]);
    let result: AgentResult = AgentLoop::new(LoopConfig::default())
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert_eq!(result.to_summary(), "Completed (no output)");
    let _: AgentSpec = plain_spec("worker");
}

// Parity: compaction.py:460-500 — the injected LLM summary is applied.
#[tokio::test]
async fn injected_compactor_summary_is_applied_at_threshold() {
    struct FixedCompactor;
    #[async_trait]
    impl hive_agentloop::Compactor for FixedCompactor {
        async fn summarize(
            &self,
            _messages: &[hive_agentloop::Message],
            _target_chars: usize,
            _max_context_tokens: i64,
        ) -> Option<String> {
            Some("CUSTOM SUMMARY".into())
        }
    }
    let provider = ScriptedProvider::new(vec![text_turn("ok")]);
    let config = LoopConfig {
        max_context_tokens: 60,
        compaction_buffer_tokens: 0,
        compaction_buffer_ratio: 0.0,
        ..LoopConfig::default()
    };
    let loop_ = AgentLoop::new(config).with_compactor(Arc::new(FixedCompactor));
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x".repeat(600)))]))
        .await;
    assert!(result.success, "error={:?}", result.error);
    let messages = result.conversation.unwrap();
    assert_eq!(
        messages.as_array().unwrap()[0]["content"],
        json!("CUSTOM SUMMARY")
    );
}

// Parity: compaction.py:481-500 — failed/unavailable summary is non-destructive.
#[tokio::test]
async fn compactor_returning_none_leaves_conversation_intact() {
    struct UnavailableCompactor;
    #[async_trait]
    impl hive_agentloop::Compactor for UnavailableCompactor {
        async fn summarize(
            &self,
            _messages: &[hive_agentloop::Message],
            _target_chars: usize,
            _max_context_tokens: i64,
        ) -> Option<String> {
            None
        }
    }
    let provider = ScriptedProvider::new(vec![text_turn("ok")]);
    let emitter = RecordingEmitter::new();
    let config = LoopConfig {
        max_context_tokens: 60,
        compaction_buffer_tokens: 0,
        compaction_buffer_ratio: 0.0,
        ..LoopConfig::default()
    };
    let loop_ = AgentLoop::new(config)
        .with_compactor(Arc::new(UnavailableCompactor))
        .with_emitter(emitter.clone());
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x".repeat(600)))]))
        .await;
    assert!(result.success, "error={:?}", result.error);
    assert!(
        !emitter
            .events()
            .iter()
            .any(|event| matches!(event, LoopEvent::ContextCompacted { .. }))
    );
    let messages = result.conversation.unwrap();
    let messages = messages.as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .ends_with(&"x".repeat(600))
    );
}

// Parity: EventBusEmitter maps loop progress to the upstream event literals
#[tokio::test]
async fn event_bus_emitter_publishes_loop_events() {
    use hive_agentloop::EventBusEmitter;
    use hive_eventbus::{EventBus, HistoryQuery};

    let bus = Arc::new(EventBus::new(Default::default()));
    let emitter = Arc::new(EventBusEmitter::new(
        bus.clone(),
        "stream-1",
        "worker",
        "exec-1",
    ));
    let provider = ScriptedProvider::new(vec![
        tool_turn("call", &[("t1", "read", json!({"path": "a"}))]),
        text_turn("done"),
    ]);
    let loop_ = AgentLoop::new(LoopConfig::default())
        .with_tool_executor(RecordingExecutor::new())
        .with_emitter(emitter);
    let result = loop_
        .execute(&worker_ctx(provider, &[("task", json!("x"))]))
        .await;
    assert!(result.success);

    let events = bus.get_history(&HistoryQuery {
        stream_id: Some("stream-1".into()),
        limit: 100,
        ..HistoryQuery::default()
    });
    let types: Vec<&str> = events
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    for expected in [
        "node_loop_started",
        "node_loop_iteration",
        "llm_text_delta",
        "llm_turn_complete",
        "tool_call_started",
        "tool_call_completed",
        "judge_verdict",
        "node_loop_completed",
    ] {
        assert!(
            types.contains(&expected),
            "missing {expected}; got {types:?}"
        );
    }
}
