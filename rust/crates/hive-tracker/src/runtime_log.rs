//! Three-level runtime logs: schemas, JSONL store and logger.
//!
//! Trace: DATA-05. Parity: `framework/tracker/runtime_log_schemas.py`,
//! `framework/tracker/runtime_log_store.py`,
//! `framework/tracker/runtime_logger.py`.
//!
//! * L1 `summary.json` — per-run pass/fail, token counts, timing (written once
//!   at `end_run`).
//! * L2 `details.jsonl` — per-node completion (appended immediately).
//! * L3 `tool_logs.jsonl` — per-step tool/LLM data (appended immediately).
//!
//! Storage layout:
//! `{base}/sessions/{session_id}/logs/` (preferred) or the deprecated
//! `{base}/runs/{run_id}/`. When `base` is itself named `runtime_logs`, the
//! sessions root is its parent, mirroring the upstream work-dir layout.
//!
//! Upstream's async `end_run`/`load_*` are synchronous here (ADR-003 boundary:
//! file content/shape, not the coroutine).

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pyjson;
use crate::timeutil::{now_utc_iso, random_hex8, random_hex16, utc_run_timestamp};
use crate::trace::trace_value;

/// A single tool call within a step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCallLog {
    /// Tool-use id.
    #[serde(default)]
    pub tool_use_id: String,
    /// Tool name.
    #[serde(default)]
    pub tool_name: String,
    /// Tool input.
    #[serde(default)]
    pub tool_input: serde_json::Map<String, Value>,
    /// Tool result text.
    #[serde(default)]
    pub result: String,
    /// Whether the tool call failed.
    #[serde(default)]
    pub is_error: bool,
    /// ISO timestamp when execution started.
    #[serde(default)]
    pub start_timestamp: String,
    /// Wall-clock duration in seconds.
    #[serde(default)]
    pub duration_s: f64,
}

/// Full tool and LLM detail for one step within a node.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStepLog {
    /// Node id.
    #[serde(default)]
    pub node_id: String,
    /// Node type (`"event_loop"` is the only valid type).
    #[serde(default)]
    pub node_type: String,
    /// Iteration number (`0` for single-step nodes).
    #[serde(default)]
    pub step_index: i64,
    /// Assistant text.
    #[serde(default)]
    pub llm_text: String,
    /// Tool calls made in this step.
    #[serde(default)]
    pub tool_calls: Vec<ToolCallLog>,
    /// Input tokens.
    #[serde(default)]
    pub input_tokens: i64,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: i64,
    /// Latency.
    #[serde(default)]
    pub latency_ms: i64,
    /// `ACCEPT`/`RETRY`/`ESCALATE`/`CONTINUE`.
    #[serde(default)]
    pub verdict: String,
    /// Judge feedback.
    #[serde(default)]
    pub verdict_feedback: String,
    /// Error message if the step failed.
    #[serde(default)]
    pub error: String,
    /// Stack trace if an exception occurred.
    #[serde(default)]
    pub stacktrace: String,
    /// True when the step did not complete normally.
    #[serde(default)]
    pub is_partial: bool,
    /// OTel trace id.
    #[serde(default)]
    pub trace_id: String,
    /// 16-hex span id.
    #[serde(default)]
    pub span_id: String,
    /// Optional parent span.
    #[serde(default)]
    pub parent_span_id: String,
    /// Session/run correlation id.
    #[serde(default)]
    pub execution_id: String,
}

/// Per-node completion result and attention flags.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeDetail {
    /// Node id.
    #[serde(default)]
    pub node_id: String,
    /// Node name.
    #[serde(default)]
    pub node_name: String,
    /// Node type.
    #[serde(default)]
    pub node_type: String,
    /// Whether the node succeeded.
    #[serde(default = "default_success")]
    pub success: bool,
    /// Error message.
    #[serde(default)]
    pub error: Option<String>,
    /// Stack trace.
    #[serde(default)]
    pub stacktrace: String,
    /// Steps executed.
    #[serde(default)]
    pub total_steps: i64,
    /// Combined tokens.
    #[serde(default)]
    pub tokens_used: i64,
    /// Input tokens.
    #[serde(default)]
    pub input_tokens: i64,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: i64,
    /// Latency.
    #[serde(default)]
    pub latency_ms: i64,
    /// Retry attempt number.
    #[serde(default = "default_attempt")]
    pub attempt: i64,
    /// `success`/`failure`/`stalled`/`escalated`/`paused`/`guard_failure`.
    #[serde(default)]
    pub exit_status: String,
    /// ACCEPT count.
    #[serde(default)]
    pub accept_count: i64,
    /// RETRY count.
    #[serde(default)]
    pub retry_count: i64,
    /// ESCALATE count.
    #[serde(default)]
    pub escalate_count: i64,
    /// CONTINUE count.
    #[serde(default)]
    pub continue_count: i64,
    /// Whether a human should look.
    #[serde(default)]
    pub needs_attention: bool,
    /// Why attention is needed.
    #[serde(default)]
    pub attention_reasons: Vec<String>,
    /// OTel trace id.
    #[serde(default)]
    pub trace_id: String,
    /// Optional node-level span.
    #[serde(default)]
    pub span_id: String,
}

fn default_success() -> bool {
    true
}

fn default_attempt() -> i64 {
    1
}

impl Default for NodeDetail {
    fn default() -> Self {
        Self {
            node_id: String::new(),
            node_name: String::new(),
            node_type: String::new(),
            success: true,
            error: None,
            stacktrace: String::new(),
            total_steps: 0,
            tokens_used: 0,
            input_tokens: 0,
            output_tokens: 0,
            latency_ms: 0,
            attempt: 1,
            exit_status: String::new(),
            accept_count: 0,
            retry_count: 0,
            escalate_count: 0,
            continue_count: 0,
            needs_attention: false,
            attention_reasons: Vec::new(),
            trace_id: String::new(),
            span_id: String::new(),
        }
    }
}

/// Run-level summary for a full graph execution.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunSummaryLog {
    /// Run id.
    #[serde(default)]
    pub run_id: String,
    /// Agent id.
    #[serde(default)]
    pub agent_id: String,
    /// Goal id.
    #[serde(default)]
    pub goal_id: String,
    /// `success`/`failure`/`degraded`.
    #[serde(default)]
    pub status: String,
    /// Nodes executed.
    #[serde(default)]
    pub total_nodes_executed: i64,
    /// Node path.
    #[serde(default)]
    pub node_path: Vec<String>,
    /// Total input tokens.
    #[serde(default)]
    pub total_input_tokens: i64,
    /// Total output tokens.
    #[serde(default)]
    pub total_output_tokens: i64,
    /// Whether attention is needed.
    #[serde(default)]
    pub needs_attention: bool,
    /// Attention reasons.
    #[serde(default)]
    pub attention_reasons: Vec<String>,
    /// ISO start timestamp.
    #[serde(default)]
    pub started_at: String,
    /// Duration.
    #[serde(default)]
    pub duration_ms: i64,
    /// `clean`/`degraded`/`failed`.
    #[serde(default)]
    pub execution_quality: String,
    /// OTel trace id.
    #[serde(default)]
    pub trace_id: String,
    /// Execution id.
    #[serde(default)]
    pub execution_id: String,
}

impl RunSummaryLog {
    fn in_progress(run_id: &str) -> Self {
        Self {
            run_id: run_id.to_string(),
            status: "in_progress".to_string(),
            started_at: infer_started_at(run_id),
            ..Self::default()
        }
    }
}

/// Level 2 container: all node details for a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunDetailsLog {
    /// Run id.
    #[serde(default)]
    pub run_id: String,
    /// Nodes.
    #[serde(default)]
    pub nodes: Vec<NodeDetail>,
}

/// Level 3 container: all step logs for a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunToolLogs {
    /// Run id.
    #[serde(default)]
    pub run_id: String,
    /// Steps.
    #[serde(default)]
    pub steps: Vec<NodeStepLog>,
}

/// File-based runtime log store.
#[derive(Clone, Debug)]
pub struct RuntimeLogStore {
    base_path: PathBuf,
}

impl RuntimeLogStore {
    /// Store rooted at `base_path` (typically `<work_dir>/runtime_logs`).
    pub fn new(base_path: impl Into<PathBuf>) -> Self {
        Self {
            base_path: base_path.into(),
        }
    }

    /// The configured base path.
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    fn sessions_root(&self) -> PathBuf {
        if self.base_path.file_name().and_then(|name| name.to_str()) == Some("runtime_logs") {
            self.base_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.base_path.clone())
        } else {
            self.base_path.clone()
        }
    }

    fn session_logs_dir(&self, run_id: &str) -> PathBuf {
        self.sessions_root()
            .join("sessions")
            .join(run_id)
            .join("logs")
    }

    fn legacy_run_dir(&self, run_id: &str) -> PathBuf {
        self.base_path.join("runs").join(run_id)
    }

    fn run_dir(&self, run_id: &str) -> PathBuf {
        let session_dir = self.session_logs_dir(run_id);
        if session_dir.exists() || run_id.starts_with("session_") {
            session_dir
        } else {
            self.legacy_run_dir(run_id)
        }
    }

    /// Create the run directory immediately.
    pub fn ensure_run_dir(&self, run_id: &str) -> std::io::Result<()> {
        fs::create_dir_all(self.run_dir(run_id))
    }

    /// Create the unified session-backed log directory immediately.
    pub fn ensure_session_run_dir(&self, run_id: &str) -> std::io::Result<()> {
        fs::create_dir_all(self.session_logs_dir(run_id))
    }

    /// Append one JSONL line to `tool_logs.jsonl`.
    pub fn append_step(&self, run_id: &str, step: &NodeStepLog) -> std::io::Result<()> {
        self.append_jsonl(&self.run_dir(run_id).join("tool_logs.jsonl"), step)
    }

    /// Append one JSONL line to `details.jsonl`.
    pub fn append_node_detail(&self, run_id: &str, detail: &NodeDetail) -> std::io::Result<()> {
        self.append_jsonl(&self.run_dir(run_id).join("details.jsonl"), detail)
    }

    fn append_jsonl<T: Serialize>(&self, path: &Path, value: &T) -> std::io::Result<()> {
        let value = serde_json::to_value(value).map_err(std::io::Error::other)?;
        // Python: `json.dumps(record, ensure_ascii=True) + "\n"` (default
        // separators, ASCII-escaped).
        let mut line = pyjson::dumps(&value, true);
        line.push('\n');
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(line.as_bytes())
    }

    /// Read `details.jsonl` back into a list, skipping corrupt lines.
    pub fn read_node_details_sync(&self, run_id: &str) -> Vec<NodeDetail> {
        read_jsonl(&self.run_dir(run_id).join("details.jsonl"))
    }

    /// Write `summary.json` atomically (two-space JSON, no trailing newline).
    pub fn save_summary(&self, run_id: &str, summary: &RunSummaryLog) -> std::io::Result<()> {
        let run_dir = self.run_dir(run_id);
        fs::create_dir_all(&run_dir)?;
        let path = run_dir.join("summary.json");
        let value = serde_json::to_value(summary).map_err(std::io::Error::other)?;
        let content = pyjson::pretty(&value);
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, content)?;
        match fs::rename(&temporary, &path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                Err(error)
            }
        }
    }

    /// Load the L1 summary for a run.
    pub fn load_summary(&self, run_id: &str) -> Option<RunSummaryLog> {
        let text = fs::read_to_string(self.run_dir(run_id).join("summary.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Load L2 details, or `None` when `details.jsonl` is absent.
    pub fn load_details(&self, run_id: &str) -> Option<RunDetailsLog> {
        let path = self.run_dir(run_id).join("details.jsonl");
        if !path.exists() {
            return None;
        }
        Some(RunDetailsLog {
            run_id: run_id.to_string(),
            nodes: read_jsonl(&path),
        })
    }

    /// Load L3 tool logs, or `None` when `tool_logs.jsonl` is absent.
    pub fn load_tool_logs(&self, run_id: &str) -> Option<RunToolLogs> {
        let path = self.run_dir(run_id).join("tool_logs.jsonl");
        if !path.exists() {
            return None;
        }
        Some(RunToolLogs {
            run_id: run_id.to_string(),
            steps: read_jsonl(&path),
        })
    }

    /// Scan both layouts, load summaries, filter and sort newest-first.
    ///
    /// Directories without `summary.json` are in-progress runs and get a
    /// synthetic summary with `status = "in_progress"`.
    pub fn list_runs(
        &self,
        status: &str,
        needs_attention: Option<bool>,
        limit: usize,
    ) -> Vec<RunSummaryLog> {
        let mut summaries = Vec::new();
        for run_id in self.scan_run_dirs() {
            let summary = match self.load_summary(&run_id) {
                Some(summary) => summary,
                None => {
                    if !self.run_dir(&run_id).is_dir() {
                        continue;
                    }
                    RunSummaryLog::in_progress(&run_id)
                }
            };
            if !status.is_empty() && status != "needs_attention" && summary.status != status {
                continue;
            }
            if status == "needs_attention" && !summary.needs_attention {
                continue;
            }
            if let Some(wanted) = needs_attention
                && summary.needs_attention != wanted
            {
                continue;
            }
            summaries.push(summary);
        }
        summaries.sort_by(|left, right| right.started_at.cmp(&left.started_at));
        summaries.truncate(limit);
        summaries
    }

    fn scan_run_dirs(&self) -> Vec<String> {
        let mut run_ids = Vec::new();
        let sessions_dir = self.sessions_root().join("sessions");
        if let Ok(entries) = fs::read_dir(&sessions_dir) {
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir()
                    && path.join("logs").is_dir()
                    && let Some(name) = path.file_name().and_then(|name| name.to_str())
                {
                    run_ids.push(name.to_string());
                }
            }
        }
        if let Ok(entries) = fs::read_dir(self.base_path.join("runs")) {
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir()
                    && let Some(name) = path.file_name().and_then(|name| name.to_str())
                {
                    run_ids.push(name.to_string());
                }
            }
        }
        run_ids
    }
}

fn read_jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<T>(line) {
            results.push(value);
        }
    }
    results
}

/// Best-effort ISO timestamp from a legacy run id (`20250101T120000_abc12345`).
pub fn infer_started_at(run_id: &str) -> String {
    let Some(prefix) = run_id.split('_').next() else {
        return String::new();
    };
    match chrono::NaiveDateTime::parse_from_str(prefix, "%Y%m%dT%H%M%S") {
        Ok(parsed) => parsed.format("%Y-%m-%dT%H:%M:%S+00:00").to_string(),
        Err(_) => String::new(),
    }
}

/// One tool-call input for [`RuntimeLogger::log_step`].
#[derive(Clone, Debug, Default)]
pub struct ToolCallInput {
    /// Tool-use id.
    pub tool_use_id: String,
    /// Tool name.
    pub tool_name: String,
    /// Tool input.
    pub tool_input: serde_json::Map<String, Value>,
    /// Result text (upstream reads `content`).
    pub content: String,
    /// Failure flag.
    pub is_error: bool,
    /// Start timestamp.
    pub start_timestamp: String,
    /// Duration in seconds.
    pub duration_s: f64,
}

/// Arguments for [`RuntimeLogger::log_step`].
#[derive(Clone, Debug, Default)]
pub struct StepLogInput {
    /// Node id.
    pub node_id: String,
    /// Node type.
    pub node_type: String,
    /// Step index.
    pub step_index: i64,
    /// Assistant text.
    pub llm_text: String,
    /// Tool calls.
    pub tool_calls: Vec<ToolCallInput>,
    /// Input tokens.
    pub input_tokens: i64,
    /// Output tokens.
    pub output_tokens: i64,
    /// Latency.
    pub latency_ms: i64,
    /// Verdict.
    pub verdict: String,
    /// Verdict feedback.
    pub verdict_feedback: String,
    /// Error message.
    pub error: String,
    /// Stack trace.
    pub stacktrace: String,
    /// Partial flag.
    pub is_partial: bool,
}

/// Arguments for [`RuntimeLogger::log_node_complete`].
#[derive(Clone, Debug)]
pub struct NodeCompleteInput {
    /// Node id.
    pub node_id: String,
    /// Node name.
    pub node_name: String,
    /// Node type.
    pub node_type: String,
    /// Success flag.
    pub success: bool,
    /// Error message.
    pub error: Option<String>,
    /// Stack trace.
    pub stacktrace: String,
    /// Steps executed.
    pub total_steps: i64,
    /// Combined tokens.
    pub tokens_used: i64,
    /// Input tokens.
    pub input_tokens: i64,
    /// Output tokens.
    pub output_tokens: i64,
    /// Latency.
    pub latency_ms: i64,
    /// Attempt number.
    pub attempt: i64,
    /// Exit status.
    pub exit_status: String,
    /// ACCEPT count.
    pub accept_count: i64,
    /// RETRY count.
    pub retry_count: i64,
    /// ESCALATE count.
    pub escalate_count: i64,
    /// CONTINUE count.
    pub continue_count: i64,
}

impl Default for NodeCompleteInput {
    fn default() -> Self {
        Self {
            node_id: String::new(),
            node_name: String::new(),
            node_type: String::new(),
            success: true,
            error: None,
            stacktrace: String::new(),
            total_steps: 0,
            tokens_used: 0,
            input_tokens: 0,
            output_tokens: 0,
            latency_ms: 0,
            attempt: 1,
            exit_status: String::new(),
            accept_count: 0,
            retry_count: 0,
            escalate_count: 0,
            continue_count: 0,
        }
    }
}

/// Arguments for [`RuntimeLogger::ensure_node_logged`].
#[derive(Clone, Debug)]
pub struct EnsureNodeInput {
    /// Node id.
    pub node_id: String,
    /// Node name.
    pub node_name: String,
    /// Node type.
    pub node_type: String,
    /// Success flag.
    pub success: bool,
    /// Error message.
    pub error: Option<String>,
    /// Stack trace.
    pub stacktrace: String,
    /// Combined tokens.
    pub tokens_used: i64,
    /// Latency.
    pub latency_ms: i64,
}

impl Default for EnsureNodeInput {
    fn default() -> Self {
        Self {
            node_id: String::new(),
            node_name: String::new(),
            node_type: String::new(),
            success: true,
            error: None,
            stacktrace: String::new(),
            tokens_used: 0,
            latency_ms: 0,
        }
    }
}

#[derive(Debug, Default)]
struct LoggerState {
    run_id: String,
    goal_id: String,
    started_at: String,
    logged_node_ids: BTreeSet<String>,
}

fn lock_state(state: &Mutex<LoggerState>) -> MutexGuard<'_, LoggerState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Captures runtime data during graph execution and appends it immediately.
#[derive(Debug)]
pub struct RuntimeLogger {
    store: RuntimeLogStore,
    agent_id: String,
    state: Mutex<LoggerState>,
}

impl RuntimeLogger {
    /// New logger over `store`.
    pub fn new(store: RuntimeLogStore, agent_id: &str) -> Self {
        Self {
            store,
            agent_id: agent_id.to_string(),
            state: Mutex::new(LoggerState::default()),
        }
    }

    /// The backing store.
    pub fn store(&self) -> &RuntimeLogStore {
        &self.store
    }

    /// Start a run, ensure its directory exists, and return the run id.
    ///
    /// With a `session_id` the session-backed layout is used and the id is the
    /// session id; otherwise a `%Y%m%dT%H%M%S_<8 hex>` legacy id is generated.
    pub fn start_run(&self, goal_id: &str, session_id: &str) -> String {
        let run_id = if !session_id.is_empty() {
            let _ = self.store.ensure_session_run_dir(session_id);
            session_id.to_string()
        } else {
            let run_id = format!("{}_{}", utc_run_timestamp(), random_hex8());
            let _ = self.store.ensure_run_dir(&run_id);
            run_id
        };
        let mut state = lock_state(&self.state);
        state.run_id = run_id.clone();
        state.goal_id = goal_id.to_string();
        state.started_at = now_utc_iso();
        state.logged_node_ids.clear();
        run_id
    }

    /// Record one step within a node (sync JSONL append).
    pub fn log_step(&self, input: StepLogInput) -> std::io::Result<()> {
        let tool_calls: Vec<ToolCallLog> = input
            .tool_calls
            .into_iter()
            .map(|call| ToolCallLog {
                tool_use_id: call.tool_use_id,
                tool_name: call.tool_name,
                tool_input: call.tool_input,
                result: call.content,
                is_error: call.is_error,
                start_timestamp: call.start_timestamp,
                duration_s: call.duration_s,
            })
            .collect();
        let step = NodeStepLog {
            node_id: input.node_id,
            node_type: input.node_type,
            step_index: input.step_index,
            llm_text: input.llm_text,
            tool_calls,
            input_tokens: input.input_tokens,
            output_tokens: input.output_tokens,
            latency_ms: input.latency_ms,
            verdict: input.verdict,
            verdict_feedback: input.verdict_feedback,
            error: input.error,
            stacktrace: input.stacktrace,
            is_partial: input.is_partial,
            trace_id: trace_value("trace_id"),
            span_id: random_hex16(),
            parent_span_id: String::new(),
            execution_id: trace_value("execution_id"),
        };
        let state = lock_state(&self.state);
        self.store.append_step(&state.run_id, &step)
    }

    /// Record completion of a node, computing attention flags.
    pub fn log_node_complete(&self, input: NodeCompleteInput) -> std::io::Result<()> {
        let mut needs_attention = !input.success;
        let mut attention_reasons = Vec::new();
        if !input.success
            && let Some(error) = input.error.as_deref().filter(|error| !error.is_empty())
        {
            attention_reasons.push(format!("Node {} failed: {error}", input.node_id));
        }
        if input.retry_count > 3 {
            needs_attention = true;
            attention_reasons.push(format!("Excessive retries: {}", input.retry_count));
        }
        if input.escalate_count > 2 {
            needs_attention = true;
            attention_reasons.push(format!("Excessive escalations: {}", input.escalate_count));
        }
        if input.latency_ms > 60_000 {
            needs_attention = true;
            attention_reasons.push(format!("High latency: {}ms", input.latency_ms));
        }
        if input.tokens_used > 100_000 {
            needs_attention = true;
            attention_reasons.push(format!("High token usage: {}", input.tokens_used));
        }
        if input.total_steps > 20 {
            needs_attention = true;
            attention_reasons.push(format!("Many iterations: {}", input.total_steps));
        }

        let detail = NodeDetail {
            node_id: input.node_id.clone(),
            node_name: input.node_name,
            node_type: input.node_type,
            success: input.success,
            error: input.error,
            stacktrace: input.stacktrace,
            total_steps: input.total_steps,
            tokens_used: input.tokens_used,
            input_tokens: input.input_tokens,
            output_tokens: input.output_tokens,
            latency_ms: input.latency_ms,
            attempt: input.attempt,
            exit_status: input.exit_status,
            accept_count: input.accept_count,
            retry_count: input.retry_count,
            escalate_count: input.escalate_count,
            continue_count: input.continue_count,
            needs_attention,
            attention_reasons,
            trace_id: trace_value("trace_id"),
            span_id: random_hex16(),
        };
        let mut state = lock_state(&self.state);
        self.store.append_node_detail(&state.run_id, &detail)?;
        state.logged_node_ids.insert(input.node_id);
        Ok(())
    }

    /// Ensure a node has an L2 entry (no-op when it already logged itself).
    pub fn ensure_node_logged(&self, input: EnsureNodeInput) -> std::io::Result<()> {
        if lock_state(&self.state)
            .logged_node_ids
            .contains(&input.node_id)
        {
            return Ok(());
        }
        self.log_node_complete(NodeCompleteInput {
            node_id: input.node_id,
            node_name: input.node_name,
            node_type: input.node_type,
            success: input.success,
            error: input.error,
            stacktrace: input.stacktrace,
            tokens_used: input.tokens_used,
            latency_ms: input.latency_ms,
            ..NodeCompleteInput::default()
        })
    }

    /// Read L2 from disk, aggregate into L1, and write `summary.json`.
    ///
    /// Logging failure never propagates to the caller (upstream catches all).
    pub fn end_run(
        &self,
        status: &str,
        duration_ms: i64,
        node_path: Option<Vec<String>>,
        execution_quality: &str,
    ) {
        let (run_id, goal_id, started_at) = {
            let state = lock_state(&self.state);
            (
                state.run_id.clone(),
                state.goal_id.clone(),
                state.started_at.clone(),
            )
        };
        let details = self.store.read_node_details_sync(&run_id);
        let total_input: i64 = details.iter().map(|node| node.input_tokens).sum();
        let total_output: i64 = details.iter().map(|node| node.output_tokens).sum();
        let needs_attention = details.iter().any(|node| node.needs_attention);
        let attention_reasons: Vec<String> = details
            .iter()
            .flat_map(|node| node.attention_reasons.iter().cloned())
            .collect();
        let summary = RunSummaryLog {
            run_id: run_id.clone(),
            agent_id: self.agent_id.clone(),
            goal_id,
            status: status.to_string(),
            total_nodes_executed: details.len() as i64,
            node_path: node_path.unwrap_or_default(),
            total_input_tokens: total_input,
            total_output_tokens: total_output,
            needs_attention,
            attention_reasons,
            started_at,
            duration_ms,
            execution_quality: execution_quality.to_string(),
            trace_id: trace_value("trace_id"),
            execution_id: trace_value("execution_id"),
        };
        let _ = self.store.save_summary(&run_id, &summary);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn store() -> (TempDir, RuntimeLogStore) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let store = RuntimeLogStore::new(temp.path().join("logs"));
        (temp, store)
    }

    // Parity: core/tests/test_runtime_logger.py::TestRuntimeLogStore::test_ensure_run_dir_creates_directory
    #[test]
    fn ensure_run_dir_creates_session_layout() {
        let (temp, store) = store();
        store
            .ensure_run_dir("session_20250101_000000_test0001")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        assert!(
            temp.path()
                .join("logs")
                .join("sessions")
                .join("session_20250101_000000_test0001")
                .join("logs")
                .is_dir()
        );
    }

    // Parity: test_append_and_load_details
    #[test]
    fn append_and_load_details() {
        let (_temp, store) = store();
        store
            .ensure_run_dir("session_x")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        let first = NodeDetail {
            node_id: "node-1".to_string(),
            node_name: "Search Node".to_string(),
            node_type: "event_loop".to_string(),
            exit_status: "success".to_string(),
            accept_count: 1,
            retry_count: 1,
            ..NodeDetail::default()
        };
        let second = NodeDetail {
            node_id: "node-2".to_string(),
            node_name: "Process Node".to_string(),
            node_type: "event_loop".to_string(),
            ..NodeDetail::default()
        };
        store
            .append_node_detail("session_x", &first)
            .unwrap_or_else(|error| panic!("append: {error}"));
        store
            .append_node_detail("session_x", &second)
            .unwrap_or_else(|error| panic!("append: {error}"));
        let loaded = store
            .load_details("session_x")
            .unwrap_or_else(|| panic!("details"));
        assert_eq!(loaded.nodes.len(), 2);
        assert_eq!(loaded.nodes[0].exit_status, "success");
        assert_eq!(loaded.nodes[1].node_type, "event_loop");
    }

    // Parity: test_append_and_load_tool_logs
    #[test]
    fn append_and_load_tool_logs() {
        let (_temp, store) = store();
        store
            .ensure_run_dir("session_x")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        let step = NodeStepLog {
            node_id: "node-1".to_string(),
            node_type: "event_loop".to_string(),
            llm_text: "I will search for the data.".to_string(),
            tool_calls: vec![ToolCallLog {
                tool_use_id: "tc_1".to_string(),
                tool_name: "web_search".to_string(),
                tool_input: serde_json::Map::from_iter([("query".to_string(), json!("test"))]),
                result: "Found 3 results".to_string(),
                ..ToolCallLog::default()
            }],
            input_tokens: 100,
            output_tokens: 50,
            latency_ms: 1200,
            verdict: "CONTINUE".to_string(),
            ..NodeStepLog::default()
        };
        store
            .append_step("session_x", &step)
            .unwrap_or_else(|error| panic!("append: {error}"));
        let loaded = store
            .load_tool_logs("session_x")
            .unwrap_or_else(|| panic!("logs"));
        assert_eq!(loaded.steps.len(), 1);
        assert_eq!(loaded.steps[0].tool_calls[0].tool_name, "web_search");
        assert_eq!(loaded.steps[0].input_tokens, 100);
    }

    // Parity: test_save_and_load_summary
    #[test]
    fn save_and_load_summary() {
        let (temp, store) = store();
        let summary = RunSummaryLog {
            run_id: "session_x".to_string(),
            agent_id: "agent-a".to_string(),
            goal_id: "goal-1".to_string(),
            status: "success".to_string(),
            total_nodes_executed: 3,
            node_path: vec!["node-1".to_string(), "node-2".to_string()],
            started_at: "2025-01-01T00:00:00".to_string(),
            duration_ms: 5000,
            execution_quality: "clean".to_string(),
            ..RunSummaryLog::default()
        };
        store
            .save_summary("session_x", &summary)
            .unwrap_or_else(|error| panic!("save: {error}"));
        let loaded = store
            .load_summary("session_x")
            .unwrap_or_else(|| panic!("summary"));
        assert_eq!(loaded.run_id, "session_x");
        assert_eq!(loaded.goal_id, "goal-1");
        assert_eq!(loaded.execution_quality, "clean");
        let path = temp
            .path()
            .join("logs")
            .join("sessions")
            .join("session_x")
            .join("logs")
            .join("summary.json");
        assert!(path.exists());
        assert!(!fs::read_to_string(path).unwrap_or_default().ends_with('\n'));
    }

    // Parity: test_load_missing_run_returns_none
    #[test]
    fn missing_run_loads_none() {
        let (_temp, store) = store();
        assert!(store.load_summary("session_missing").is_none());
        assert!(store.load_details("session_missing").is_none());
        assert!(store.load_tool_logs("session_missing").is_none());
    }

    // Parity: test_list_runs_with_filter / sorted / limit / in_progress
    #[test]
    fn list_runs_filters_sorts_limits_and_includes_in_progress() {
        let (_temp, store) = store();
        for (index, (run_id, status, attention)) in [
            ("session_20250101_000000_ok", "success", false),
            ("session_20250101_000001_fail", "failure", true),
            ("session_20250101_000002_other", "success", false),
        ]
        .into_iter()
        .enumerate()
        {
            store
                .ensure_run_dir(run_id)
                .unwrap_or_else(|error| panic!("ensure: {error}"));
            store
                .save_summary(
                    run_id,
                    &RunSummaryLog {
                        run_id: run_id.to_string(),
                        status: status.to_string(),
                        needs_attention: attention,
                        started_at: format!("2025-01-01T00:00:0{index}"),
                        ..RunSummaryLog::default()
                    },
                )
                .unwrap_or_else(|error| panic!("save: {error}"));
        }
        store
            .ensure_run_dir("session_20250101_000003_active")
            .unwrap_or_else(|error| panic!("ensure: {error}"));

        let all = store.list_runs("", None, 20);
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].run_id, "session_20250101_000002_other");
        assert!(all.iter().any(|run| run.status == "in_progress"));

        let successes = store.list_runs("success", None, 20);
        assert_eq!(successes.len(), 2);
        let attention_runs = store.list_runs("needs_attention", None, 20);
        assert_eq!(attention_runs.len(), 1);
        assert_eq!(attention_runs[0].run_id, "session_20250101_000001_fail");
        assert_eq!(store.list_runs("", Some(false), 20).len(), 3);
        assert_eq!(store.list_runs("", None, 2).len(), 2);
    }

    // Parity: test_corrupt_jsonl_line_skipped
    #[test]
    fn corrupt_jsonl_lines_are_skipped() {
        let (temp, store) = store();
        store
            .ensure_run_dir("session_corrupt")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        let path = temp
            .path()
            .join("logs")
            .join("sessions")
            .join("session_corrupt")
            .join("logs")
            .join("details.jsonl");
        let valid = |node: &str| {
            serde_json::to_string(&NodeDetail {
                node_id: node.to_string(),
                ..NodeDetail::default()
            })
            .unwrap_or_default()
        };
        fs::write(
            &path,
            format!("{}\n{{corrupt line\n{}\n", valid("n1"), valid("n2")),
        )
        .unwrap_or_else(|error| panic!("write: {error}"));
        let details = store.read_node_details_sync("session_corrupt");
        assert_eq!(details.len(), 2);
        assert_eq!(details[1].node_id, "n2");
    }

    // Parity: framework/tracker/runtime_log_store.py::_get_run_dir
    #[test]
    fn session_suffix_ids_use_session_layout_without_existing_dir() {
        let (temp, store) = store();
        store
            .ensure_run_dir("session_fresh")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        assert!(
            temp.path()
                .join("logs")
                .join("sessions")
                .join("session_fresh")
                .join("logs")
                .is_dir()
        );
    }

    // Parity: test_start_run_returns_run_id / creates_directory
    #[test]
    fn logger_start_run_creates_directory() {
        let (temp, store) = store();
        let logger = RuntimeLogger::new(store, "test-agent");
        let run_id = logger.start_run("goal-1", "");
        assert!(run_id.contains('_'));
        assert!(!run_id.starts_with("session_"));
        assert!(temp.path().join("logs").join("runs").join(&run_id).is_dir());

        let session = logger.start_run("goal-1", "session_20250101_000000_abc");
        assert_eq!(session, "session_20250101_000000_abc");
    }

    // Parity: test_log_step_writes_to_disk_immediately
    #[test]
    fn logger_log_step_writes_immediately() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_log_step");
        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                node_type: "event_loop".to_string(),
                llm_text: "Searching.".to_string(),
                input_tokens: 100,
                output_tokens: 50,
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        let logs = store
            .load_tool_logs(&run_id)
            .unwrap_or_else(|| panic!("logs"));
        assert_eq!(logs.steps.len(), 1);
        assert_eq!(logs.steps[0].node_id, "node-1");
        assert_eq!(logs.steps[0].input_tokens, 100);
        assert_eq!(logs.steps[0].span_id.len(), 16);
    }

    // Parity: test_full_lifecycle
    #[test]
    fn logger_full_lifecycle_aggregates_summary() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_full_lifecycle");

        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                node_type: "event_loop".to_string(),
                step_index: 0,
                verdict: "RETRY".to_string(),
                verdict_feedback: "Missing output keys".to_string(),
                tool_calls: vec![ToolCallInput {
                    tool_use_id: "tc_1".to_string(),
                    tool_name: "web_search".to_string(),
                    tool_input: serde_json::Map::from_iter([("query".to_string(), json!("test"))]),
                    content: "Found data".to_string(),
                    ..ToolCallInput::default()
                }],
                llm_text: "Let me search.".to_string(),
                input_tokens: 100,
                output_tokens: 50,
                latency_ms: 1000,
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                node_type: "event_loop".to_string(),
                step_index: 2,
                verdict: "ACCEPT".to_string(),
                llm_text: "Here is your result.".to_string(),
                input_tokens: 170,
                output_tokens: 70,
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        logger
            .log_node_complete(NodeCompleteInput {
                node_id: "node-1".to_string(),
                node_name: "Search Node".to_string(),
                node_type: "event_loop".to_string(),
                success: true,
                total_steps: 2,
                tokens_used: 390,
                input_tokens: 270,
                output_tokens: 120,
                latency_ms: 2300,
                exit_status: "success".to_string(),
                accept_count: 1,
                retry_count: 1,
                continue_count: 1,
                ..NodeCompleteInput::default()
            })
            .unwrap_or_else(|error| panic!("complete: {error}"));
        logger.end_run("success", 2300, Some(vec!["node-1".to_string()]), "clean");

        let summary = store
            .load_summary(&run_id)
            .unwrap_or_else(|| panic!("summary"));
        assert_eq!(summary.status, "success");
        assert_eq!(summary.total_nodes_executed, 1);
        assert_eq!(summary.total_input_tokens, 270);
        assert_eq!(summary.total_output_tokens, 120);
        assert!(!summary.needs_attention);
        assert_eq!(summary.execution_quality, "clean");
        assert_eq!(summary.node_path, vec!["node-1"]);
        let details = store
            .load_details(&run_id)
            .unwrap_or_else(|| panic!("details"));
        assert_eq!(details.nodes[0].exit_status, "success");
        assert_eq!(details.nodes[0].accept_count, 1);
        let logs = store
            .load_tool_logs(&run_id)
            .unwrap_or_else(|| panic!("logs"));
        assert_eq!(logs.steps.len(), 2);
        assert_eq!(logs.steps[0].verdict, "RETRY");
        assert_eq!(logs.steps[1].verdict, "ACCEPT");
    }

    // Parity: test_trace_context_populated_in_l1_l2_l3
    #[test]
    fn trace_context_flows_into_all_levels() {
        crate::trace::clear_trace_context();
        crate::trace::set_trace_context(&[
            ("trace_id", "a1b2c3d4e5f6789012345678abcdef01"),
            ("execution_id", "b2c3d4e5f6789012345678abcdef0123"),
        ]);
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_trace");
        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        logger
            .log_node_complete(NodeCompleteInput {
                node_id: "node-1".to_string(),
                ..NodeCompleteInput::default()
            })
            .unwrap_or_else(|error| panic!("complete: {error}"));
        logger.end_run("success", 100, Some(vec!["node-1".to_string()]), "clean");

        let steps = store
            .load_tool_logs(&run_id)
            .unwrap_or_else(|| panic!("logs"));
        assert_eq!(steps.steps[0].trace_id, "a1b2c3d4e5f6789012345678abcdef01");
        assert_eq!(
            steps.steps[0].execution_id,
            "b2c3d4e5f6789012345678abcdef0123"
        );
        assert_eq!(steps.steps[0].span_id.len(), 16);
        let details = store
            .load_details(&run_id)
            .unwrap_or_else(|| panic!("details"));
        assert_eq!(
            details.nodes[0].trace_id,
            "a1b2c3d4e5f6789012345678abcdef01"
        );
        let summary = store
            .load_summary(&run_id)
            .unwrap_or_else(|| panic!("summary"));
        assert_eq!(summary.trace_id, "a1b2c3d4e5f6789012345678abcdef01");
        assert_eq!(summary.execution_id, "b2c3d4e5f6789012345678abcdef0123");

        crate::trace::clear_trace_context();
        let run_id = logger.start_run("goal-1", "session_no_trace");
        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        logger.end_run("success", 1, None, "");
        let steps = store
            .load_tool_logs(&run_id)
            .unwrap_or_else(|| panic!("logs"));
        assert_eq!(steps.steps[0].trace_id, "");
        assert_eq!(steps.steps[0].execution_id, "");
    }

    // Parity: test_failed_node_needs_attention
    #[test]
    fn failed_node_needs_attention() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_attention");
        logger
            .log_node_complete(NodeCompleteInput {
                node_id: "node-1".to_string(),
                success: false,
                error: Some("Judge escalated: Cannot proceed".to_string()),
                exit_status: "escalated".to_string(),
                escalate_count: 1,
                ..NodeCompleteInput::default()
            })
            .unwrap_or_else(|error| panic!("complete: {error}"));
        logger.end_run("failure", 300, Some(vec!["node-1".to_string()]), "failed");
        let summary = store
            .load_summary(&run_id)
            .unwrap_or_else(|| panic!("summary"));
        assert!(summary.needs_attention);
        assert!(
            summary
                .attention_reasons
                .iter()
                .any(|reason| reason.to_lowercase().contains("failed")
                    || reason.to_lowercase().contains("escalat"))
        );
    }

    // Parity: test_attention_flags_* (retry/latency/tokens/iterations)
    #[test]
    fn attention_flag_thresholds() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_flags");
        for (node, input) in [
            (
                "retry",
                NodeCompleteInput {
                    node_id: "retry".to_string(),
                    retry_count: 5,
                    ..NodeCompleteInput::default()
                },
            ),
            (
                "latency",
                NodeCompleteInput {
                    node_id: "latency".to_string(),
                    latency_ms: 65_000,
                    ..NodeCompleteInput::default()
                },
            ),
            (
                "tokens",
                NodeCompleteInput {
                    node_id: "tokens".to_string(),
                    tokens_used: 150_000,
                    ..NodeCompleteInput::default()
                },
            ),
            (
                "steps",
                NodeCompleteInput {
                    node_id: "steps".to_string(),
                    total_steps: 25,
                    ..NodeCompleteInput::default()
                },
            ),
        ] {
            logger
                .log_node_complete(input)
                .unwrap_or_else(|error| panic!("{node}: {error}"));
        }
        let details = store
            .load_details(&run_id)
            .unwrap_or_else(|| panic!("details"));
        assert!(details.nodes.iter().all(|node| node.needs_attention));
        let reasons: Vec<String> = details
            .nodes
            .iter()
            .flat_map(|node| node.attention_reasons.clone())
            .collect();
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("Excessive retries"))
        );
        assert!(reasons.iter().any(|reason| reason.contains("High latency")));
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("High token usage"))
        );
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("Many iterations"))
        );
    }

    // Parity: test_ensure_node_logged_no_op_if_already_logged / creates_entry
    #[test]
    fn ensure_node_logged_is_idempotent() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_ensure");
        logger
            .log_node_complete(NodeCompleteInput {
                node_id: "node-1".to_string(),
                node_name: "Search".to_string(),
                node_type: "event_loop".to_string(),
                ..NodeCompleteInput::default()
            })
            .unwrap_or_else(|error| panic!("complete: {error}"));
        logger
            .ensure_node_logged(EnsureNodeInput {
                node_id: "node-1".to_string(),
                node_name: "Search".to_string(),
                node_type: "event_loop".to_string(),
                ..EnsureNodeInput::default()
            })
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        assert_eq!(store.read_node_details_sync(&run_id).len(), 1);

        logger
            .ensure_node_logged(EnsureNodeInput {
                node_id: "node-2".to_string(),
                node_name: "Crash".to_string(),
                node_type: "event_loop".to_string(),
                success: false,
                error: Some("Crashed".to_string()),
                ..EnsureNodeInput::default()
            })
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        let details = store.read_node_details_sync(&run_id);
        assert_eq!(details.len(), 2);
        assert_eq!(details[1].error.as_deref(), Some("Crashed"));
        assert!(details[1].needs_attention);
    }

    // Parity: test_crash_resilience_l2_l3_survive
    #[test]
    fn crash_resilience_keeps_l2_l3_without_summary() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_crash");
        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                llm_text: "Working...".to_string(),
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        logger
            .log_node_complete(NodeCompleteInput {
                node_id: "node-1".to_string(),
                ..NodeCompleteInput::default()
            })
            .unwrap_or_else(|error| panic!("complete: {error}"));
        assert_eq!(
            store.load_details(&run_id).map(|log| log.nodes.len()),
            Some(1)
        );
        assert_eq!(
            store.load_tool_logs(&run_id).map(|log| log.steps.len()),
            Some(1)
        );
        assert!(store.load_summary(&run_id).is_none());
    }

    // Parity: test_log_step_with_error_and_stacktrace / node stacktrace
    #[test]
    fn error_and_stacktrace_are_preserved() {
        let (_temp, store) = store();
        let logger = RuntimeLogger::new(store.clone(), "test-agent");
        let run_id = logger.start_run("goal-1", "session_errors");
        logger
            .log_step(StepLogInput {
                node_id: "node-1".to_string(),
                error: "LLM call failed: Connection timeout".to_string(),
                stacktrace: "Traceback ... TimeoutError()".to_string(),
                is_partial: true,
                ..StepLogInput::default()
            })
            .unwrap_or_else(|error| panic!("log: {error}"));
        logger
            .log_node_complete(NodeCompleteInput {
                node_id: "node-1".to_string(),
                success: false,
                error: Some("Node crashed".to_string()),
                stacktrace: "Traceback ... RuntimeError('crash')".to_string(),
                ..NodeCompleteInput::default()
            })
            .unwrap_or_else(|error| panic!("complete: {error}"));
        let steps = store
            .load_tool_logs(&run_id)
            .unwrap_or_else(|| panic!("logs"));
        assert!(steps.steps[0].is_partial);
        assert!(steps.steps[0].stacktrace.contains("TimeoutError"));
        let details = store
            .load_details(&run_id)
            .unwrap_or_else(|| panic!("details"));
        assert!(details.nodes[0].stacktrace.contains("RuntimeError"));
    }

    // Parity: test_end_run_does_not_propagate_exceptions
    #[test]
    fn end_run_never_propagates_failures() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let store = RuntimeLogStore::new(temp.path().join("logs"));
        let logger = RuntimeLogger::new(store, "test-agent");
        let run_id = logger.start_run("goal-1", "session_bad");
        // Make summary.json a directory so the atomic rename fails.
        let summary_path = temp
            .path()
            .join("logs")
            .join("sessions")
            .join(&run_id)
            .join("logs")
            .join("summary.json");
        fs::create_dir_all(&summary_path).unwrap_or_else(|error| panic!("mkdir: {error}"));
        logger.end_run("success", 100, None, "");
        assert!(summary_path.is_dir());
    }

    // Parity-exempt: regression pin for a re-entrant Mutex acquisition in
    // end_run (two guard temporaries in one expression). A regression fails
    // after the timeout instead of hanging the whole suite.
    #[test]
    fn end_run_does_not_reentrantly_lock() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        let (_temp, store) = store();
        let logger = Arc::new(RuntimeLogger::new(store, "test-agent"));
        logger.start_run("goal-1", "session_no_deadlock");
        let (finished, wait) = mpsc::channel();
        let clone = Arc::clone(&logger);
        std::thread::spawn(move || {
            clone.end_run("success", 1, Some(vec!["node-1".to_string()]), "clean");
            let _ = finished.send(());
        });
        wait.recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("end_run deadlocked on its own Mutex"));
    }

    // Parity: framework/tracker/runtime_log_store.py::_infer_started_at
    #[test]
    fn infer_started_at_parses_legacy_ids() {
        assert_eq!(
            infer_started_at("20250101T120000_abcdef12"),
            "2025-01-01T12:00:00+00:00"
        );
        assert_eq!(infer_started_at("not-a-timestamp"), "");
    }

    // Parity: framework/tracker/runtime_log_store.py::_scan_run_dirs
    #[test]
    fn legacy_runs_layout_is_readable() {
        let (temp, store) = store();
        let run_dir = temp.path().join("logs").join("runs").join("legacy-run");
        fs::create_dir_all(&run_dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
        fs::write(
            run_dir.join("summary.json"),
            r#"{"run_id":"legacy-run","status":"success","started_at":"2025-01-01T00:00:00"}"#,
        )
        .unwrap_or_else(|error| panic!("write: {error}"));
        let summary = store
            .load_summary("legacy-run")
            .unwrap_or_else(|| panic!("summary"));
        assert_eq!(summary.status, "success");
        assert_eq!(store.list_runs("", None, 10).len(), 1);
    }

    // Parity: framework/tracker/runtime_log_store.py::append_step
    #[test]
    fn jsonl_uses_python_spacing_and_ascii_escaping() {
        let (temp, store) = store();
        store
            .ensure_run_dir("session_json")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        store
            .append_step(
                "session_json",
                &NodeStepLog {
                    node_id: "n".to_string(),
                    llm_text: "héllo".to_string(),
                    ..NodeStepLog::default()
                },
            )
            .unwrap_or_else(|error| panic!("append: {error}"));
        let raw = fs::read_to_string(
            temp.path()
                .join("logs")
                .join("sessions")
                .join("session_json")
                .join("logs")
                .join("tool_logs.jsonl"),
        )
        .unwrap_or_else(|error| panic!("read: {error}"));
        assert!(raw.contains("\"node_id\": \"n\""), "{raw}");
        assert!(raw.contains("h\\u00e9llo"), "{raw}");
    }

    // Parity: framework/tracker/runtime_log_store.py::_session_logs_dir
    #[test]
    fn session_named_base_uses_parent_for_sessions_root() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let store = RuntimeLogStore::new(temp.path().join("runtime_logs"));
        store
            .ensure_session_run_dir("session_parent")
            .unwrap_or_else(|error| panic!("ensure: {error}"));
        assert!(
            temp.path()
                .join("sessions")
                .join("session_parent")
                .join("logs")
                .is_dir()
        );
    }
}
