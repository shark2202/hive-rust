//! `Worker` — a single autonomous agent-loop clone in a colony.
//!
//! Trace: RT-11. Parity: `framework/host/worker.py`; reference
//! `go_hive/go-hive/internal/colony/worker.go`.
//!
//! Two modes:
//!
//! * **Ephemeral (default)** — run one agent-loop execution, publish a
//!   `SUBAGENT_REPORT` on termination, and stop.
//! * **Persistent** (`persistent = true`, the overseer) — run the initial
//!   execution and then accept injected user messages.
//!
//! The LLM/agent loop is injected as a [`WorkerRun`]; this crate never calls a
//! model. Tests supply a fake run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hive_eventbus::{AgentEvent, EventBus, EventType};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::error::ColonyResult;

/// Lifecycle status of a worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkerStatus {
    /// Registered but waiting for a concurrency slot.
    Queued,
    /// Admitted, not yet running.
    Pending,
    Running,
    Completed,
    Failed,
    Stopped,
}

impl WorkerStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    /// Whether the worker still owes a terminal report.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Pending | Self::Running)
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }

    /// The report-status vocabulary (`WorkerResult.status`).
    pub const fn report_status(self) -> &'static str {
        match self {
            Self::Completed => "success",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Queued | Self::Pending | Self::Running => "",
        }
    }
}

impl std::fmt::Display for WorkerStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Terminal result of a worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkerResult {
    pub output: Map<String, Value>,
    pub error: Option<String>,
    pub tokens_used: i64,
    pub duration_seconds: f64,
    /// `success` | `partial` | `failed` | `timeout` | `stopped`.
    pub status: String,
    pub summary: String,
    pub data: Map<String, Value>,
    pub tool_calls_used: i64,
    pub budget_limited: bool,
    /// Carried on the report so the sampler can filter pinned workers even
    /// after registry eviction.
    pub budget_pinned: bool,
}

impl Default for WorkerResult {
    fn default() -> Self {
        Self {
            output: Map::new(),
            error: None,
            tokens_used: 0,
            duration_seconds: 0.0,
            status: "success".to_string(),
            summary: String::new(),
            data: Map::new(),
            tool_calls_used: 0,
            budget_limited: false,
            budget_pinned: false,
        }
    }
}

/// The `WorkerInfo` read surface (list endpoint, dashboard).
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerInfo {
    pub id: String,
    pub task: String,
    pub status: WorkerStatus,
    /// Wall-clock epoch seconds; `0.0` before the worker starts.
    pub started_at: f64,
    pub result: Option<WorkerResult>,
    pub profile_name: String,
    pub batch_id: String,
    pub batch_index: i64,
    pub batch_size: i64,
    pub worker_seq: i64,
}

/// An explicit `report_to_parent` payload.
#[derive(Clone, Debug, PartialEq)]
pub struct ExplicitReport {
    pub status: String,
    pub summary: String,
    pub data: Map<String, Value>,
}

/// What one agent-loop run returns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunOutcome {
    pub success: bool,
    pub output: Map<String, Value>,
    pub error: Option<String>,
    pub tokens_used: i64,
    pub tool_calls_used: i64,
    pub budget_limited: bool,
}

/// The injected agent loop. Implementations may block until cancelled.
#[async_trait]
pub trait WorkerRun: Send + Sync {
    /// Execute the run to completion (or until the future is dropped).
    async fn run(&self) -> RunOutcome;

    /// Shrink-only lifetime budget cap (the colony norm). Default no-op.
    fn apply_lifetime_budget_cap(&self, _cap: i64) {}

    fn effective_budget(&self) -> i64 {
        0
    }

    fn tool_calls_used(&self) -> i64 {
        0
    }

    fn budget_limited(&self) -> bool {
        false
    }

    fn tokens_used(&self) -> i64 {
        0
    }

    /// Inject a message into a persistent worker; `false` when unsupported.
    fn inject(&self, _message: &str) -> bool {
        false
    }
}

/// Everything the factory needs to construct a worker's run.
#[derive(Clone, Debug, Default)]
pub struct WorkerSpec {
    pub worker_id: String,
    pub task: String,
    pub storage_path: Option<PathBuf>,
    /// Context stream (`worker:{id}` or an explicit override).
    pub stream_id: String,
    pub input_data: Map<String, Value>,
    pub profile_name: String,
    pub integrations: BTreeMap<String, String>,
    pub browser_profile: String,
    pub loop_config: crate::config::WorkerLoopConfig,
    pub batch_id: String,
    pub batch_index: i64,
    pub batch_size: i64,
    pub worker_seq: i64,
    pub goal: Option<String>,
    pub resumed: bool,
    pub report_schema: Option<Map<String, Value>>,
    pub preload_tools: Vec<String>,
}

/// Builds a worker's run from its spawn spec.
pub trait RunFactory: Send + Sync {
    fn create(&self, spec: &WorkerSpec) -> Arc<dyn WorkerRun>;
}

/// Builds a [`WorkerRun`] from a spawn spec.
pub type RunBuilder = dyn Fn(&WorkerSpec) -> Arc<dyn WorkerRun> + Send + Sync;

/// A factory that hands out the same fresh fake per creation.
pub struct FixedRunFactory {
    make: Arc<RunBuilder>,
}

impl FixedRunFactory {
    pub fn new(make: impl Fn(&WorkerSpec) -> Arc<dyn WorkerRun> + Send + Sync + 'static) -> Self {
        let make: Arc<RunBuilder> = Arc::new(make);
        Self { make }
    }
}

impl RunFactory for FixedRunFactory {
    fn create(&self, spec: &WorkerSpec) -> Arc<dyn WorkerRun> {
        (self.make)(spec)
    }
}

/// A single autonomous clone in a colony.
pub struct Worker {
    id: String,
    task: String,
    colony_id: String,
    stream_id: String,
    run: Arc<dyn WorkerRun>,
    persistent: bool,
    storage_path: Option<PathBuf>,
    profile_name: String,
    integrations: BTreeMap<String, String>,
    browser_profile: String,
    batch_id: String,
    batch_index: i64,
    batch_size: i64,
    worker_seq: i64,
    goal: Option<String>,
    event_bus: Option<Arc<EventBus>>,

    status: Mutex<WorkerStatus>,
    result: Mutex<Option<WorkerResult>>,
    explicit_report: Mutex<Option<ExplicitReport>>,
    started: Mutex<Option<(f64, Instant)>>,
    finished_at: Mutex<Option<f64>>,
    budget_pinned: AtomicBool,
    finished: AtomicBool,
    cancelled: AtomicBool,
    done: Notify,
    cancel: Notify,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Worker {
    /// Construct a worker. The run is created by the caller's factory.
    pub fn new(
        spec: WorkerSpec,
        run: Arc<dyn WorkerRun>,
        colony_id: impl Into<String>,
        event_bus: Option<Arc<EventBus>>,
    ) -> Self {
        Self {
            id: spec.worker_id,
            task: spec.task,
            colony_id: colony_id.into(),
            stream_id: spec.stream_id,
            run,
            persistent: false,
            storage_path: spec.storage_path,
            profile_name: spec.profile_name,
            integrations: spec.integrations,
            browser_profile: if spec.browser_profile.is_empty() {
                "default".to_string()
            } else {
                spec.browser_profile
            },
            batch_id: spec.batch_id,
            batch_index: spec.batch_index,
            batch_size: spec.batch_size,
            worker_seq: spec.worker_seq,
            goal: spec.goal,
            event_bus,
            status: Mutex::new(WorkerStatus::Pending),
            result: Mutex::new(None),
            explicit_report: Mutex::new(None),
            started: Mutex::new(None),
            finished_at: Mutex::new(None),
            budget_pinned: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            done: Notify::new(),
            cancel: Notify::new(),
            handle: Mutex::new(None),
        }
    }

    /// Mark this worker persistent (the overseer). Must be called before it is
    /// started.
    pub fn set_persistent(&mut self, persistent: bool) {
        self.persistent = persistent;
        if persistent {
            self.budget_pinned.store(true, Ordering::SeqCst);
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn task(&self) -> &str {
        &self.task
    }

    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    pub fn colony_id(&self) -> &str {
        &self.colony_id
    }

    pub fn is_persistent(&self) -> bool {
        self.persistent
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    pub fn integrations(&self) -> &BTreeMap<String, String> {
        &self.integrations
    }

    pub fn browser_profile(&self) -> &str {
        &self.browser_profile
    }

    pub fn storage_path(&self) -> Option<&Path> {
        self.storage_path.as_deref()
    }

    pub fn status(&self) -> WorkerStatus {
        *self
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn set_status(&self, status: WorkerStatus) {
        *self
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = status;
    }

    pub fn is_active(&self) -> bool {
        self.status().is_active()
    }

    pub fn is_queued(&self) -> bool {
        self.status() == WorkerStatus::Queued
    }

    pub fn budget_pinned(&self) -> bool {
        self.budget_pinned.load(Ordering::SeqCst)
    }

    pub fn set_budget_pinned(&self, pinned: bool) {
        self.budget_pinned.store(pinned, Ordering::SeqCst);
    }

    pub fn result(&self) -> Option<WorkerResult> {
        self.result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// If the worker has finished, its result; otherwise `None`.
    pub fn finished_result(&self) -> Option<WorkerResult> {
        self.finished
            .load(Ordering::SeqCst)
            .then(|| self.result())
            .flatten()
    }

    pub fn info(&self) -> WorkerInfo {
        WorkerInfo {
            id: self.id.clone(),
            task: self.task.clone(),
            status: self.status(),
            started_at: self
                .started
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .map(|(wall, _)| wall)
                .unwrap_or(0.0),
            result: self.result(),
            profile_name: self.profile_name.clone(),
            batch_id: self.batch_id.clone(),
            batch_index: self.batch_index,
            batch_size: self.batch_size,
            worker_seq: self.worker_seq,
        }
    }

    pub fn batch_id(&self) -> &str {
        &self.batch_id
    }

    pub fn batch_index(&self) -> i64 {
        self.batch_index
    }

    pub fn batch_size(&self) -> i64 {
        self.batch_size
    }

    pub fn worker_seq(&self) -> i64 {
        self.worker_seq
    }

    pub fn goal(&self) -> Option<&str> {
        self.goal.as_deref()
    }

    /// `{storage}/conversations/parts`, or `""` without storage.
    pub fn output_file(&self) -> String {
        match &self.storage_path {
            Some(path) => path
                .join("conversations")
                .join("parts")
                .to_string_lossy()
                .into_owned(),
            None => String::new(),
        }
    }

    /// Wall-clock start time (epoch seconds), zero before start.
    pub fn started_at_wall(&self) -> f64 {
        self.started
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .map(|(wall, _)| wall)
            .unwrap_or(0.0)
    }

    pub fn finished_at_wall(&self) -> Option<f64> {
        *self
            .finished_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Seconds since the worker started (monotonic); `0.0` before start.
    pub fn elapsed_seconds(&self) -> f64 {
        self.started
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .map(|(_, instant)| instant.elapsed().as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn effective_budget(&self) -> i64 {
        self.run.effective_budget()
    }

    pub fn apply_lifetime_budget_cap(&self, cap: i64) {
        self.run.apply_lifetime_budget_cap(cap);
    }

    /// Cumulative tool calls the run dispatched.
    pub fn tool_calls_used(&self) -> i64 {
        self.run.tool_calls_used()
    }

    /// Whether the framework cut the run off via the lifetime budget.
    pub fn budget_limited(&self) -> bool {
        self.run.budget_limited()
    }

    pub fn tokens_used(&self) -> i64 {
        self.run.tokens_used()
    }

    /// Store the LLM's `report_to_parent` payload.
    pub fn record_explicit_report(&self, status: &str, summary: &str, data: Map<String, Value>) {
        *self
            .explicit_report
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(ExplicitReport {
            status: status.to_string(),
            summary: summary.to_string(),
            data,
        });
    }

    pub fn explicit_report(&self) -> Option<ExplicitReport> {
        self.explicit_report
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Inject a message (persistent workers / overseer chat).
    pub fn inject(&self, message: &str) -> bool {
        if !self.is_active() {
            return false;
        }
        self.run.inject(message)
    }

    /// Signal cancellation and wait (bounded) for the run to unwind.
    ///
    /// Returns `true` when the worker exited on its own after the cancel,
    /// `false` when it had to be force-marked terminal.
    pub async fn stop(&self, timeout: Duration) -> bool {
        if !self.is_active() {
            return true;
        }
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel.notify_one();

        let handle = self
            .handle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        let Some(mut handle) = handle else {
            // Never started (queued, or spawned but not admitted).
            self.force_terminal_stopped("Worker was stopped before it started running.");
            return true;
        };

        let clean = match tokio::time::timeout(timeout, &mut handle).await {
            Ok(_) => true,
            Err(_) => {
                handle.abort();
                let _ = handle.await;
                self.force_terminal_stopped("Worker did not exit within the stop timeout.");
                false
            }
        };
        if self.is_active() {
            self.force_terminal_stopped("Worker missed the stop sweep.");
            return false;
        }
        clean
    }

    /// Await the worker's terminal state.
    pub async fn wait_done(&self) {
        loop {
            let notified = self.done.notified();
            if self.finished.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    /// Attach the background task handle (called by the runtime).
    pub(crate) fn set_handle(&self, handle: JoinHandle<()>) {
        *self
            .handle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(handle);
    }

    /// Run the lifecycle: status transitions, result construction, events.
    ///
    /// Called inside the runtime's spawned task, so cancellation is a
    /// `select!` on the cancel notify.
    pub async fn run_lifecycle(&self) {
        self.set_status(WorkerStatus::Running);
        let started_instant = Instant::now();
        *self
            .started
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) =
            Some((crate::clock::epoch_seconds(), started_instant));

        let outcome = if self.cancelled.load(Ordering::SeqCst) {
            None
        } else {
            tokio::select! {
                outcome = self.run.run() => Some(outcome),
                _ = self.cancel.notified() => None,
            }
        };
        let duration = started_instant.elapsed().as_secs_f64();

        if let Some(outcome) = outcome {
            let default_status = if outcome.success { "success" } else { "failed" };
            let result = self.build_result(outcome, duration, default_status);
            let status = if result.status == "failed" {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Completed
            };
            self.set_status(status);
            *self
                .result
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(result);
            self.finish();
            self.emit_terminal_events(true).await;
        } else {
            let explicit = self.explicit_report();
            let result = match explicit {
                Some(report) => WorkerResult {
                    error: Some("Worker stopped by queen after reporting".to_string()),
                    duration_seconds: duration,
                    status: report.status,
                    summary: report.summary,
                    data: report.data,
                    tool_calls_used: self.run.tool_calls_used(),
                    budget_limited: self.run.budget_limited(),
                    budget_pinned: self.budget_pinned(),
                    ..WorkerResult::default()
                },
                None => WorkerResult {
                    error: Some("Worker stopped by queen".to_string()),
                    duration_seconds: duration,
                    status: "stopped".to_string(),
                    summary: "Worker was cancelled before completion.".to_string(),
                    tool_calls_used: self.run.tool_calls_used(),
                    budget_limited: self.run.budget_limited(),
                    budget_pinned: self.budget_pinned(),
                    ..WorkerResult::default()
                },
            };
            self.set_status(WorkerStatus::Stopped);
            *self
                .result
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(result);
            self.finish();
            self.emit_terminal_events(false).await;
        }
    }

    fn finish(&self) {
        *self
            .finished_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(crate::clock::epoch_seconds());
        self.finished.store(true, Ordering::SeqCst);
        self.done.notify_waiters();
    }

    fn force_terminal_stopped(&self, summary: &str) {
        if self.finished.swap(true, Ordering::SeqCst) {
            // Already terminal; an explicit report, if any, already won.
            return;
        }
        self.set_status(WorkerStatus::Stopped);
        let result = WorkerResult {
            error: Some("Worker stopped by queen".to_string()),
            status: "stopped".to_string(),
            summary: summary.to_string(),
            tool_calls_used: self.run.tool_calls_used(),
            budget_limited: self.run.budget_limited(),
            budget_pinned: self.budget_pinned(),
            ..WorkerResult::default()
        };
        *self
            .result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(result);
        *self
            .finished_at
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(crate::clock::epoch_seconds());
        self.done.notify_waiters();
    }

    fn build_result(
        &self,
        outcome: RunOutcome,
        duration: f64,
        default_status: &str,
    ) -> WorkerResult {
        let explicit = self.explicit_report();
        if let Some(report) = explicit {
            return WorkerResult {
                output: outcome.output,
                error: outcome.error,
                tokens_used: outcome.tokens_used,
                duration_seconds: duration,
                status: report.status,
                summary: report.summary,
                data: report.data,
                tool_calls_used: outcome.tool_calls_used,
                budget_limited: outcome.budget_limited,
                budget_pinned: self.budget_pinned(),
            };
        }
        let task_excerpt: String = self.task.chars().take(80).collect();
        let (status, summary, data) = if outcome.success {
            let mut data = outcome.output.clone();
            data.insert("no_explicit_report".to_string(), Value::Bool(true));
            (
                "partial".to_string(),
                format!(
                    "Worker terminated without calling report_to_parent. Task: '{task_excerpt}'. \
                     Iteration / grace budget exhausted, or the agent yielded an empty turn."
                ),
                data,
            )
        } else {
            let mut data = Map::new();
            data.insert("no_explicit_report".to_string(), Value::Bool(true));
            (
                default_status.to_string(),
                format!(
                    "Task '{task_excerpt}' failed: {}",
                    outcome.error.as_deref().unwrap_or("unknown")
                ),
                data,
            )
        };
        WorkerResult {
            output: outcome.output,
            error: outcome.error,
            tokens_used: outcome.tokens_used,
            duration_seconds: duration,
            status,
            summary,
            data,
            tool_calls_used: outcome.tool_calls_used,
            budget_limited: outcome.budget_limited,
            budget_pinned: self.budget_pinned(),
        }
    }

    /// The `SUBAGENT_REPORT` data payload for the current result.
    pub fn report_payload(&self, force_status: Option<&str>) -> Option<Map<String, Value>> {
        let result = self.result()?;
        let mut data = Map::new();
        data.insert("worker_id".to_string(), Value::String(self.id.clone()));
        data.insert(
            "colony_id".to_string(),
            Value::String(self.colony_id.clone()),
        );
        data.insert("task".to_string(), Value::String(self.task.clone()));
        data.insert(
            "status".to_string(),
            Value::String(force_status.unwrap_or(&result.status).to_string()),
        );
        data.insert("summary".to_string(), Value::String(result.summary.clone()));
        data.insert("data".to_string(), Value::Object(result.data.clone()));
        data.insert(
            "error".to_string(),
            result
                .error
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        data.insert(
            "duration_seconds".to_string(),
            Value::from(result.duration_seconds),
        );
        data.insert("tokens_used".to_string(), Value::from(result.tokens_used));
        data.insert(
            "tool_calls_used".to_string(),
            Value::from(result.tool_calls_used),
        );
        data.insert(
            "budget_limited".to_string(),
            Value::Bool(result.budget_limited),
        );
        data.insert(
            "tool_call_lifetime_budget".to_string(),
            Value::from(self.effective_budget()),
        );
        data.insert(
            "budget_pinned".to_string(),
            Value::Bool(self.budget_pinned()),
        );
        data.insert("batch_id".to_string(), Value::String(self.batch_id.clone()));
        data.insert("batch_index".to_string(), Value::from(self.batch_index));
        data.insert("batch_size".to_string(), Value::from(self.batch_size));
        data.insert("output_file".to_string(), Value::String(self.output_file()));
        Some(data)
    }

    async fn emit_terminal_events(&self, outcome_present: bool) {
        let Some(bus) = &self.event_bus else {
            return;
        };
        if outcome_present {
            let Some(result) = self.result() else {
                return;
            };
            let lifecycle = if result.status == "failed" {
                EventType::ExecutionFailed
            } else {
                EventType::ExecutionCompleted
            };
            let mut data = Map::new();
            data.insert("worker_id".to_string(), Value::String(self.id.clone()));
            data.insert(
                "colony_id".to_string(),
                Value::String(self.colony_id.clone()),
            );
            data.insert("task".to_string(), Value::String(self.task.clone()));
            data.insert(
                "success".to_string(),
                Value::Bool(result.status != "failed"),
            );
            data.insert(
                "error".to_string(),
                result
                    .error
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            let output_keys: Vec<Value> = result
                .output
                .keys()
                .map(|key| Value::String(key.clone()))
                .collect();
            data.insert("output_keys".to_string(), Value::Array(output_keys));
            self.publish(bus, lifecycle, data).await;
        }
        if let Some(payload) = self.report_payload(None) {
            self.publish(bus, EventType::SubagentReport, payload).await;
        }
    }

    /// Publish a synthesised `stopped` report for a worker that never ran.
    pub async fn publish_stopped_report(&self, summary: &str) {
        let Some(bus) = &self.event_bus else {
            return;
        };
        let mut data = Map::new();
        data.insert("worker_id".to_string(), Value::String(self.id.clone()));
        data.insert(
            "colony_id".to_string(),
            Value::String(self.colony_id.clone()),
        );
        data.insert("task".to_string(), Value::String(self.task.clone()));
        data.insert("status".to_string(), Value::String("stopped".to_string()));
        data.insert("summary".to_string(), Value::String(summary.to_string()));
        data.insert("data".to_string(), Value::Object(Map::new()));
        data.insert("error".to_string(), Value::Null);
        data.insert("duration_seconds".to_string(), Value::from(0.0));
        data.insert("tokens_used".to_string(), Value::from(0));
        data.insert("batch_id".to_string(), Value::String(self.batch_id.clone()));
        data.insert("batch_index".to_string(), Value::from(self.batch_index));
        data.insert("batch_size".to_string(), Value::from(self.batch_size));
        data.insert("output_file".to_string(), Value::String(self.output_file()));
        self.publish(bus, EventType::SubagentReport, data).await;
    }

    async fn publish(&self, bus: &Arc<EventBus>, event_type: EventType, data: Map<String, Value>) {
        let mut event = AgentEvent::new(event_type, self.stream_id.clone());
        event.node_id = Some(self.id.clone());
        event.execution_id = Some(self.id.clone());
        event.colony_id = Some(self.colony_id.clone());
        event.data = data;
        bus.publish(event).await;
    }

    /// Pre-populate the worker's conversation parts before it starts.
    ///
    /// Parity: `Worker.seed_conversation`.
    pub fn seed_conversation(&self, messages: &[Map<String, Value>]) -> ColonyResult<()> {
        if self.status() != WorkerStatus::Pending {
            return Err(crate::error::ColonyError::runtime(format!(
                "seed_conversation must be called before start_background (worker {} is {})",
                self.id,
                self.status()
            )));
        }
        let Some(storage) = &self.storage_path else {
            return Err(crate::error::ColonyError::runtime(format!(
                "seed_conversation requires storage_path to be set on Worker {}; \
                 construct Worker with storage_path=...",
                self.id
            )));
        };
        let parts_dir = storage.join("conversations").join("parts");
        std::fs::create_dir_all(&parts_dir)?;
        for (index, message) in messages.iter().enumerate() {
            let mut message = message.clone();
            if !message.contains_key("seq") {
                message.insert("seq".to_string(), Value::from(index as i64));
            }
            if !message.contains_key("agent_id") {
                message.insert("agent_id".to_string(), Value::String(self.id.clone()));
            }
            let seq = message
                .get("seq")
                .cloned()
                .unwrap_or(Value::from(index as i64));
            let seq_number = seq.as_i64().unwrap_or(index as i64);
            let part_file = parts_dir.join(format!("{seq_number:010}.json"));
            let rendered = hive_tracker::pyjson::dumps(&Value::Object(message), false);
            std::fs::write(part_file, rendered)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ImmediateRun {
        outcome: Mutex<Option<RunOutcome>>,
        cap: Mutex<i64>,
        injected: Mutex<Vec<String>>,
        calls: i64,
    }

    impl ImmediateRun {
        fn new(outcome: RunOutcome) -> Self {
            let calls = outcome.tool_calls_used;
            Self {
                outcome: Mutex::new(Some(outcome)),
                cap: Mutex::new(0),
                injected: Mutex::new(Vec::new()),
                calls,
            }
        }
    }

    #[async_trait]
    impl WorkerRun for ImmediateRun {
        async fn run(&self) -> RunOutcome {
            self.outcome
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .take()
                .unwrap_or_default()
        }
        fn apply_lifetime_budget_cap(&self, cap: i64) {
            *self.cap.lock().unwrap_or_else(|poison| poison.into_inner()) = cap;
        }
        fn effective_budget(&self) -> i64 {
            *self.cap.lock().unwrap_or_else(|poison| poison.into_inner())
        }
        fn tool_calls_used(&self) -> i64 {
            self.calls
        }
        fn inject(&self, message: &str) -> bool {
            self.injected
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(message.to_string());
            true
        }
    }

    fn spec(task: &str, storage: Option<PathBuf>) -> WorkerSpec {
        WorkerSpec {
            worker_id: "w1".to_string(),
            task: task.to_string(),
            storage_path: storage,
            stream_id: "worker:w1".to_string(),
            ..WorkerSpec::default()
        }
    }

    fn worker(outcome: RunOutcome) -> Worker {
        Worker::new(
            spec("task", None),
            Arc::new(ImmediateRun::new(outcome)),
            "colony",
            None,
        )
    }

    #[tokio::test]
    async fn run_success_synthesises_partial_without_report() {
        let worker = worker(RunOutcome {
            success: true,
            output: Map::from_iter([("k".to_string(), Value::from(1))]),
            ..RunOutcome::default()
        });
        worker.run_lifecycle().await;
        assert_eq!(worker.status(), WorkerStatus::Completed);
        let result = worker.result().unwrap_or_else(|| panic!("result"));
        assert_eq!(result.status, "partial");
        assert_eq!(
            result.data.get("no_explicit_report"),
            Some(&Value::Bool(true))
        );
        assert!(result.summary.contains("without calling report_to_parent"));
    }

    #[tokio::test]
    async fn explicit_report_wins_over_synthesis() {
        let worker = worker(RunOutcome {
            success: true,
            ..RunOutcome::default()
        });
        worker.record_explicit_report(
            "success",
            "did it",
            Map::from_iter([("n".to_string(), Value::from(3))]),
        );
        worker.run_lifecycle().await;
        let result = worker.result().unwrap_or_else(|| panic!("result"));
        assert_eq!(result.status, "success");
        assert_eq!(result.summary, "did it");
        assert_eq!(result.data.get("n"), Some(&Value::from(3)));
    }

    #[tokio::test]
    async fn failure_result_uses_default_status() {
        let worker = worker(RunOutcome {
            success: false,
            error: Some("boom".to_string()),
            ..RunOutcome::default()
        });
        worker.run_lifecycle().await;
        assert_eq!(worker.status(), WorkerStatus::Failed);
        let result = worker.result().unwrap_or_else(|| panic!("result"));
        assert_eq!(result.status, "failed");
        assert!(result.summary.contains("failed: boom"));
    }

    #[tokio::test]
    async fn stopped_without_explicit_report_uses_canned_summary() {
        let worker = worker(RunOutcome::default());
        worker.set_status(WorkerStatus::Running);
        worker.cancelled.store(true, Ordering::SeqCst);
        worker.run_lifecycle().await;
        assert_eq!(worker.status(), WorkerStatus::Stopped);
        let result = worker.result().unwrap_or_else(|| panic!("result"));
        assert_eq!(result.status, "stopped");
        assert_eq!(result.summary, "Worker was cancelled before completion.");
    }

    #[test]
    fn seed_conversation_writes_numbered_parts() {
        let temp = tempfile::TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let worker = Worker::new(
            spec("task", Some(temp.path().to_path_buf())),
            Arc::new(ImmediateRun::new(RunOutcome::default())),
            "colony",
            None,
        );
        let messages = vec![
            Map::from_iter([
                ("role".to_string(), Value::from("user")),
                ("content".to_string(), Value::from("hi")),
            ]),
            Map::from_iter([
                ("seq".to_string(), Value::from(5)),
                ("role".to_string(), Value::from("assistant")),
            ]),
        ];
        worker
            .seed_conversation(&messages)
            .unwrap_or_else(|error| panic!("seed: {error}"));
        let parts = temp.path().join("conversations").join("parts");
        assert!(parts.join("0000000000.json").exists());
        assert!(parts.join("0000000005.json").exists());
        let first = std::fs::read_to_string(parts.join("0000000000.json"))
            .unwrap_or_else(|error| panic!("read: {error}"));
        assert!(first.contains("\"agent_id\": \"w1\""));
        assert!(first.contains("\"seq\": 0"));
    }

    #[test]
    fn seed_conversation_requires_pending_and_storage() {
        let worker = Worker::new(
            spec("t", None),
            Arc::new(ImmediateRun::new(RunOutcome::default())),
            "c",
            None,
        );
        let error = worker.seed_conversation(&[]).unwrap_err();
        assert!(error.to_string().contains("requires storage_path"));

        let temp = tempfile::TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let worker = Worker::new(
            spec("t", Some(temp.path().to_path_buf())),
            Arc::new(ImmediateRun::new(RunOutcome::default())),
            "c",
            None,
        );
        worker.set_status(WorkerStatus::Running);
        let error = worker.seed_conversation(&[]).unwrap_err();
        assert!(error.to_string().contains("before start_background"));
    }

    #[tokio::test]
    async fn report_payload_carries_telemetry() {
        let worker = worker(RunOutcome {
            success: true,
            tokens_used: 7,
            tool_calls_used: 4,
            ..RunOutcome::default()
        });
        worker.run_lifecycle().await;
        let payload = worker
            .report_payload(None)
            .unwrap_or_else(|| panic!("payload"));
        assert_eq!(payload.get("worker_id"), Some(&Value::from("w1")));
        assert_eq!(payload.get("colony_id"), Some(&Value::from("colony")));
        assert_eq!(payload.get("tool_calls_used"), Some(&Value::from(4)));
        assert_eq!(payload.get("tokens_used"), Some(&Value::from(7)));
        assert!(payload.contains_key("duration_seconds"));
        assert_eq!(payload.get("budget_pinned"), Some(&Value::Bool(false)));
    }

    #[test]
    fn output_file_uses_conversation_parts_dir() {
        let temp = tempfile::TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let worker = Worker::new(
            spec("t", Some(temp.path().to_path_buf())),
            Arc::new(ImmediateRun::new(RunOutcome::default())),
            "c",
            None,
        );
        assert!(worker.output_file().ends_with("conversations/parts"));
        let no_storage = worker_without_storage();
        assert_eq!(no_storage.output_file(), "");
    }

    fn worker_without_storage() -> Worker {
        Worker::new(
            spec("t", None),
            Arc::new(ImmediateRun::new(RunOutcome::default())),
            "c",
            None,
        )
    }

    #[test]
    fn status_helpers_match_upstream() {
        assert!(WorkerStatus::Queued.is_active());
        assert!(WorkerStatus::Pending.is_active());
        assert!(WorkerStatus::Running.is_active());
        assert!(!WorkerStatus::Completed.is_active());
        assert!(WorkerStatus::Stopped.is_terminal());
        assert_eq!(WorkerStatus::Completed.report_status(), "success");
        assert_eq!(WorkerStatus::Failed.report_status(), "failed");
        assert_eq!(WorkerStatus::Queued.report_status(), "");
    }
}
