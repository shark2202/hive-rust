//! Live worker control seam: list, stop, stop-all, stream and reap timeline.
//!
//! Trace: SRV-04, RT-11 (GAP-03). Upstream:
//! `framework/server/routes_workers.py` (`handle_live_workers_stream`,
//! `handle_stop_live_worker`, `handle_stop_all_live_workers`,
//! `handle_worker_reap_timeline`) and `framework/server/routes_colony_workers.py`
//! (`handle_list_workers`, `_worker_info_to_dict`); reference
//! `go_hive/go-hive/internal/server/routes_workers.go`
//! (`LiveWorkerRuntime`, `buildLiveWorkersPayload`).
//!
//! The routes in [`crate::routes::workers`] depend on the [`WorkerControl`]
//! trait. The server runtime injects an implementation with
//! [`crate::GroupState::with_worker_control`]; without one, worker-control
//! routes keep answering the explicit `503` from `routes::UNIMPLEMENTED`
//! (R-021: never a fabricated success).
//!
//! [`DiskWorkerControl`] is the default, testable layer. It reads the same
//! on-disk worker directories as the list route ([`hive_colony`]
//! `colony_workers_dir` plus the legacy session-local tree), records stop
//! state in `control.json`, publishes a `subagent_report` event on the
//! injected [`hive_eventbus::EventBus`], and signals recorded process groups.
//!
//! Stop semantics: `SIGTERM`, wait up to the grace period (5 s by default),
//! then `SIGKILL`. Signals are delivered through the safe `kill(1)` command
//! because `std::process` exposes no cross-process signal API without
//! `unsafe`; no `unsafe` block is used anywhere in this crate.
//!
//! SSE event names (`worker.started`, `worker.output`, `worker.question`,
//! `worker.completed`, `worker.failed`) are rendered by the routes through
//! [`hive_server::sse::SseFrame`], so the `event:`/`data:` line order and
//! compact JSON spelling follow `contracts/sse-frames/` canonical rules.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant, UNIX_EPOCH};

use async_trait::async_trait;
use hive_colony::{colony_id_for_session_dir, iter_queen_session_dirs};
use hive_eventbus::{AgentEvent, EventBus, EventType, SubscriptionFilters, handler};
use hive_home::Home;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::util::now_seconds;

/// Default SIGTERM→SIGKILL grace window (upstream stops workers in 10 s, but
/// the GAP-03 draft fixes the kill escalation at 5 s).
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// How often the process group is probed during the grace window.
pub const STOP_PROBE: Duration = Duration::from_millis(50);
/// Per-stream event queue depth (slow clients drop rather than block).
pub const EVENT_QUEUE: usize = 1024;

const TASK_EXCERPT: usize = 400;
const ACTIVE_STATUSES: [&str; 3] = ["queued", "pending", "running"];

/// The worker-control failure paths the routes map to HTTP statuses.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkerControlError {
    /// Worker (or session) has no live entry: `404`.
    #[error("{0}")]
    NotFound(String),
    /// The control layer cannot perform this operation honestly: `503`.
    #[error("{0}")]
    Unsupported(String),
    /// A runtime failure (I/O, kill): `500`.
    #[error("{0}")]
    Runtime(String),
}

/// One live-registry row, matching `_build_live_workers_payload` and
/// `_worker_info_to_dict`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerSummary {
    pub worker_id: String,
    pub task: String,
    pub status: String,
    pub is_active: bool,
    pub duration_seconds: f64,
    pub started_at: f64,
    pub profile_name: String,
    pub batch_id: String,
    pub batch_index: i64,
    pub batch_size: i64,
    pub worker_seq: i64,
    pub result_status: Option<String>,
    pub result_summary: Option<String>,
    pub explicit_report: Option<Value>,
}

impl WorkerSummary {
    /// Upstream payload shape (live list / stream snapshot rows).
    pub fn to_value(&self) -> Value {
        json!({
            "worker_id": self.worker_id.clone(),
            "task": self.task.clone(),
            "status": self.status.clone(),
            "is_active": self.is_active,
            "duration_seconds": self.duration_seconds,
            "explicit_report": self.explicit_report.clone().unwrap_or(Value::Null),
            "result_status": self.result_status.clone().map(Value::String).unwrap_or(Value::Null),
            "result_summary": self.result_summary.clone().map(Value::String).unwrap_or(Value::Null),
            "started_at": self.started_at,
            "profile_name": self.profile_name.clone(),
            "batch": {
                "batch_id": self.batch_id.clone(),
                "batch_index": self.batch_index,
                "batch_size": self.batch_size,
                "worker_seq": self.worker_seq,
            },
        })
    }
}

/// One lifecycle frame on `GET .../workers/stream`.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerEvent {
    /// `worker.started`
    Started {
        worker_id: String,
        task: String,
        status: String,
        is_active: bool,
        started_at: f64,
        profile_name: String,
    },
    /// `worker.output`
    Output {
        worker_id: String,
        content: String,
        seq: i64,
    },
    /// `worker.question`
    Question {
        worker_id: String,
        request_id: Option<String>,
        question: String,
    },
    /// `worker.completed`
    Completed {
        worker_id: String,
        status: String,
        summary: Option<String>,
        result: Option<Value>,
    },
    /// `worker.failed`
    Failed {
        worker_id: String,
        status: String,
        error: String,
    },
}

impl WorkerEvent {
    /// The five upstream-compatible event names, in lifecycle order.
    pub const EVENT_NAMES: [&'static str; 5] = [
        "worker.started",
        "worker.output",
        "worker.question",
        "worker.completed",
        "worker.failed",
    ];

    /// SSE `event:` line value.
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::Started { .. } => "worker.started",
            Self::Output { .. } => "worker.output",
            Self::Question { .. } => "worker.question",
            Self::Completed { .. } => "worker.completed",
            Self::Failed { .. } => "worker.failed",
        }
    }

    /// SSE `data:` payload. Field sets mirror the upstream worker rows/frames;
    /// volatile values keep their JSON spelling (canonical frame rule).
    pub fn payload(&self) -> Value {
        match self {
            Self::Started {
                worker_id,
                task,
                status,
                is_active,
                started_at,
                profile_name,
            } => json!({
                "worker_id": worker_id,
                "task": task,
                "status": status,
                "is_active": is_active,
                "started_at": started_at,
                "profile_name": profile_name,
            }),
            Self::Output {
                worker_id,
                content,
                seq,
            } => json!({
                "worker_id": worker_id,
                "content": content,
                "seq": seq,
            }),
            Self::Question {
                worker_id,
                request_id,
                question,
            } => json!({
                "worker_id": worker_id,
                "request_id": request_id.clone().map(Value::String).unwrap_or(Value::Null),
                "question": question,
            }),
            Self::Completed {
                worker_id,
                status,
                summary,
                result,
            } => json!({
                "worker_id": worker_id,
                "status": status,
                "summary": summary.clone().map(Value::String).unwrap_or(Value::Null),
                "result": result.clone().unwrap_or(Value::Null),
            }),
            Self::Failed {
                worker_id,
                status,
                error,
            } => json!({
                "worker_id": worker_id,
                "status": status,
                "error": error,
            }),
        }
    }

    /// Worker id carried by the event.
    pub fn worker_id(&self) -> &str {
        match self {
            Self::Started { worker_id, .. }
            | Self::Output { worker_id, .. }
            | Self::Question { worker_id, .. }
            | Self::Completed { worker_id, .. }
            | Self::Failed { worker_id, .. } => worker_id,
        }
    }

    /// Translate one bus event into a lifecycle frame.
    ///
    /// `subagent_report` is the terminal shape workers actually publish; its
    /// `status` distinguishes completion from failure (`stopped` remains a
    /// completed terminal state, matching upstream's synthesised report).
    pub fn from_agent_event(event: &AgentEvent) -> Option<Self> {
        let worker_id = event
            .data
            .get("worker_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| event.node_id.clone())
            .or_else(|| event.execution_id.clone())?;

        let data_str = |key: &str| {
            event
                .data
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };

        match event.event_type {
            EventType::ExecutionStarted | EventType::NodeLoopStarted | EventType::StreamStarted => {
                Some(Self::Started {
                    worker_id,
                    task: truncate_chars(data_str("task").unwrap_or_default(), TASK_EXCERPT),
                    status: data_str("status").unwrap_or_else(|| "running".to_string()),
                    is_active: true,
                    started_at: event
                        .data
                        .get("started_at")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                    profile_name: data_str("profile_name").unwrap_or_default(),
                })
            }
            EventType::LlmTextDelta | EventType::ClientOutputDelta => {
                let content = data_str("text")
                    .or_else(|| data_str("delta"))
                    .or_else(|| data_str("content"))
                    .unwrap_or_default();
                Some(Self::Output {
                    worker_id,
                    content,
                    seq: event.seq,
                })
            }
            EventType::ClientInputRequested | EventType::EscalationRequested => {
                Some(Self::Question {
                    worker_id,
                    request_id: data_str("request_id"),
                    question: data_str("question")
                        .or_else(|| data_str("prompt"))
                        .unwrap_or_default(),
                })
            }
            EventType::ExecutionCompleted | EventType::WorkerCompleted => Some(Self::Completed {
                worker_id,
                status: data_str("status").unwrap_or_else(|| "completed".to_string()),
                summary: data_str("summary"),
                result: event.data.get("result").cloned(),
            }),
            EventType::ExecutionFailed | EventType::WorkerFailed => Some(Self::Failed {
                worker_id,
                status: data_str("status").unwrap_or_else(|| "failed".to_string()),
                error: data_str("error").unwrap_or_default(),
            }),
            EventType::SubagentReport => {
                let status = data_str("status").unwrap_or_else(|| "completed".to_string());
                if status == "failed" || status == "timeout" {
                    Some(Self::Failed {
                        worker_id,
                        status,
                        error: data_str("error").unwrap_or_default(),
                    })
                } else {
                    Some(Self::Completed {
                        worker_id,
                        status,
                        summary: data_str("summary"),
                        result: event.data.get("result").cloned(),
                    })
                }
            }
            _ => None,
        }
    }
}

/// A worker-event receiver plus optional disconnect cleanup.
///
/// The cleanup closure runs when the SSE body (and therefore this stream) is
/// dropped, so an axum client disconnect unsubscribes from the event bus
/// instead of leaving a handler behind.
pub struct WorkerEventStream {
    receiver: mpsc::Receiver<WorkerEvent>,
    cleanup: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl WorkerEventStream {
    /// Wrap a bare receiver (fake implementations, tests).
    pub fn from_receiver(receiver: mpsc::Receiver<WorkerEvent>) -> Self {
        Self {
            receiver,
            cleanup: None,
        }
    }

    /// Wrap a receiver with a drop-time cleanup callback.
    pub fn with_cleanup(
        receiver: mpsc::Receiver<WorkerEvent>,
        cleanup: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            receiver,
            cleanup: Some(Box::new(cleanup)),
        }
    }

    /// Await the next event; `None` when the producer closed.
    pub async fn recv(&mut self) -> Option<WorkerEvent> {
        self.receiver.recv().await
    }

    /// Poll the next event (used by the SSE body stream).
    pub fn poll_recv(&mut self, context: &mut Context<'_>) -> Poll<Option<WorkerEvent>> {
        self.receiver.poll_recv(context)
    }
}

impl Drop for WorkerEventStream {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
    }
}

/// One stop request's outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct StopOutcome {
    pub worker_id: String,
    pub stopped: bool,
    pub status: String,
    pub reason: Option<String>,
    pub forced: bool,
    pub mechanism: Option<String>,
}

impl StopOutcome {
    /// Upstream's "already terminated" envelope (`stopped: false` + reason).
    pub fn already_terminated(worker_id: impl Into<String>, status: impl Into<String>) -> Self {
        Self {
            worker_id: worker_id.into(),
            stopped: false,
            status: status.into(),
            reason: Some("Worker already terminated".to_string()),
            forced: false,
            mechanism: None,
        }
    }

    /// Detail object returned alongside `stopped: true`.
    pub fn to_detail_value(&self) -> Value {
        json!({
            "worker_id": self.worker_id,
            "status": self.status,
            "stopped": self.stopped,
            "forced": self.forced,
            "mechanism": self.mechanism.clone().map(Value::String).unwrap_or(Value::Null),
            "reason": self.reason.clone().map(Value::String).unwrap_or(Value::Null),
        })
    }
}

/// The stop-all sweep summary (same key set as `hive_colony::StopSummary`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopAllOutcome {
    pub stopped: Vec<String>,
    pub queued_cancelled: usize,
    pub timed_out: Vec<String>,
    pub errors: Vec<(String, String)>,
}

impl StopAllOutcome {
    pub fn to_value(&self) -> Value {
        json!({
            "stopped": self.stopped.clone(),
            "stopped_count": self.stopped.len() as u64,
            "queued_cancelled": self.queued_cancelled as u64,
            "timed_out": self.timed_out.clone(),
            "errors": if self.errors.is_empty() {
                Value::Null
            } else {
                Value::Array(
                    self.errors
                        .iter()
                        .map(|(worker_id, error)| json!({"worker_id": worker_id, "error": error}))
                        .collect(),
                )
            },
        })
    }
}

/// A signal delivered to a process or process group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessSignal {
    Term,
    Kill,
    Zero,
}

/// What a stop targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessTarget {
    /// A process group (negative pid to `kill(1)`).
    Group(i32),
    /// A single pid when no process group was recorded.
    Pid(u32),
}

impl ProcessTarget {
    fn kill_operand(self) -> String {
        match self {
            Self::Group(group) => format!("-{group}"),
            Self::Pid(pid) => pid.to_string(),
        }
    }
}

/// Process signalling seam (tests inject a recorder; the default uses
/// `kill(1)` through `tokio::process`).
#[async_trait]
pub trait ProcessSignaller: Send + Sync {
    /// Deliver `signal` to `target`; an already-gone target may error.
    async fn signal(&self, target: ProcessTarget, signal: ProcessSignal) -> Result<(), String>;

    /// Whether the target currently exists.
    async fn alive(&self, target: ProcessTarget) -> bool;
}

/// The OS signaller: `/bin/kill` (or `kill` from `PATH`) with `-TERM`,
/// `-KILL` and `-0`.
#[derive(Debug, Default)]
pub struct OsProcessSignaller;

#[cfg(unix)]
#[async_trait]
impl ProcessSignaller for OsProcessSignaller {
    async fn signal(&self, target: ProcessTarget, signal: ProcessSignal) -> Result<(), String> {
        let flag = match signal {
            ProcessSignal::Term => "-TERM",
            ProcessSignal::Kill => "-KILL",
            ProcessSignal::Zero => "-0",
        };
        let output = tokio::process::Command::new("kill")
            .arg(flag)
            .arg(target.kill_operand())
            .output()
            .await
            .map_err(|error| format!("kill: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        if message.is_empty() {
            Err(format!("kill exited with {}", output.status))
        } else {
            Err(message.to_string())
        }
    }

    async fn alive(&self, target: ProcessTarget) -> bool {
        let output = tokio::process::Command::new("kill")
            .arg("-0")
            .arg(target.kill_operand())
            .output()
            .await;
        match output {
            Ok(output) if output.status.success() => true,
            Ok(output) => {
                // EPERM still means the process/group exists (e.g. a group
                // left over from a dropped child); only ESRCH is "dead".
                let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
                stderr.contains("not permitted")
            }
            Err(_) => false,
        }
    }
}

#[cfg(not(unix))]
#[async_trait]
impl ProcessSignaller for OsProcessSignaller {
    async fn signal(&self, _target: ProcessTarget, _signal: ProcessSignal) -> Result<(), String> {
        Err("process-group stop is only supported on unix".to_string())
    }

    async fn alive(&self, _target: ProcessTarget) -> bool {
        false
    }
}

/// The seam the worker-control routes call.
#[async_trait]
pub trait WorkerControl: Send + Sync {
    /// Live workers for a session (queued/pending/running entries only).
    async fn list_live(&self, session_id: &str) -> Vec<WorkerSummary>;

    /// Stop one worker: SIGTERM → grace → SIGKILL.
    async fn stop(
        &self,
        session_id: &str,
        worker_id: &str,
    ) -> Result<StopOutcome, WorkerControlError>;

    /// Stop every live worker in the session.
    async fn stop_all(&self, session_id: &str) -> StopAllOutcome;

    /// Subscribe to the session's worker lifecycle frames.
    fn stream(&self, session_id: &str) -> WorkerEventStream;

    /// Worker shutdown timestamps. Implementations without the hooks answer
    /// [`WorkerControlError::Unsupported`] and the route keeps its `503`.
    async fn reap_timeline(
        &self,
        _session_id: &str,
        _worker_id: &str,
    ) -> Result<Value, WorkerControlError> {
        Err(WorkerControlError::Unsupported(
            "reap timeline is not available for this worker control".to_string(),
        ))
    }
}

/// A worker directory found under either the colony or legacy layout.
#[derive(Clone, Debug)]
struct WorkerDir {
    colony_id: Option<String>,
    path: PathBuf,
}

/// Default control layer backed by the on-disk worker tree and the event bus.
pub struct DiskWorkerControl {
    home: Home,
    event_bus: Option<Arc<EventBus>>,
    signaller: Arc<dyn ProcessSignaller>,
    grace: Duration,
    probe: Duration,
}

impl DiskWorkerControl {
    /// Disk control over `home` with the OS signaller and no event bus.
    pub fn new(home: Home) -> Self {
        Self {
            home,
            event_bus: None,
            signaller: Arc::new(OsProcessSignaller),
            grace: STOP_GRACE,
            probe: STOP_PROBE,
        }
    }

    /// Publish stop/reap events on `bus`.
    pub fn with_event_bus(mut self, bus: Arc<EventBus>) -> Self {
        self.event_bus = Some(bus);
        self
    }

    /// Replace the process signaller (tests record instead of killing).
    pub fn with_signaller(mut self, signaller: Arc<dyn ProcessSignaller>) -> Self {
        self.signaller = signaller;
        self
    }

    /// Override the SIGTERM grace window (tests use milliseconds).
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Override the grace-window probe cadence.
    pub fn with_probe(mut self, probe: Duration) -> Self {
        self.probe = probe;
        self
    }

    /// Colonies owning `session_id` (a colony session even before any worker
    /// exists), including the `meta.json` fallback used by the list route.
    fn session_colony_ids(&self, session_id: &str) -> Vec<String> {
        let session_dirs = iter_queen_session_dirs(&self.home, session_id);
        let mut colony_ids: Vec<String> = session_dirs
            .iter()
            .filter_map(|dir| colony_id_for_session_dir(dir))
            .collect();
        for dir in &session_dirs {
            if let Some(meta) = read_json(&dir.join("meta.json"))
                && let Some(colony_id) = meta.get("colony_id").and_then(Value::as_str)
                && !colony_id.is_empty()
                && !colony_ids.iter().any(|known| known == colony_id)
            {
                colony_ids.push(colony_id.to_string());
            }
        }
        colony_ids
    }

    /// Worker directories for `session_id`, current layout first then legacy.
    fn worker_dirs(&self, session_id: &str) -> Vec<(String, WorkerDir)> {
        let session_dirs = iter_queen_session_dirs(&self.home, session_id);
        let colony_ids = self.session_colony_ids(session_id);

        let mut out = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for colony_id in colony_ids {
            let workers_dir = self.home.colony_workers_dir(&colony_id);
            let Ok(entries) = fs::read_dir(&workers_dir) else {
                continue;
            };
            let mut entries: Vec<_> = entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .collect();
            entries.sort_by_key(|entry| std::cmp::Reverse(mtime_seconds(&entry.path()) as u64));
            for entry in entries {
                let worker_id = entry.file_name().to_string_lossy().into_owned();
                if seen.contains(&worker_id) {
                    continue;
                }
                let Some(meta) = read_json(&entry.path().join("meta.json")) else {
                    continue;
                };
                if meta.get("queen_session_id").and_then(Value::as_str) != Some(session_id) {
                    continue;
                }
                seen.insert(worker_id.clone());
                out.push((
                    worker_id,
                    WorkerDir {
                        colony_id: Some(colony_id.clone()),
                        path: entry.path(),
                    },
                ));
            }
        }

        for dir in &session_dirs {
            let workers_dir = dir.join("workers");
            let Ok(entries) = fs::read_dir(&workers_dir) else {
                continue;
            };
            let mut entries: Vec<_> = entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .collect();
            entries.sort_by_key(|entry| std::cmp::Reverse(mtime_seconds(&entry.path()) as u64));
            for entry in entries {
                let worker_id = entry.file_name().to_string_lossy().into_owned();
                if !seen.insert(worker_id.clone()) {
                    continue;
                }
                out.push((
                    worker_id,
                    WorkerDir {
                        colony_id: None,
                        path: entry.path(),
                    },
                ));
            }
        }

        out
    }

    fn find_worker(&self, session_id: &str, worker_id: &str) -> Option<WorkerDir> {
        self.worker_dirs(session_id)
            .into_iter()
            .find(|(id, _)| id == worker_id)
            .map(|(_, dir)| dir)
    }

    fn summary_for(&self, worker_id: &str, dir: &WorkerDir) -> WorkerSummary {
        let meta = read_json(&dir.path.join("meta.json")).unwrap_or(Value::Null);
        let result = read_json(&dir.path.join("result.json"));
        let control = read_json(&dir.path.join("control.json"));

        let mut status = "unknown".to_string();
        let mut result_status = None;
        let mut result_summary = None;
        if let Some(value) = control
            .as_ref()
            .and_then(|value| value.get("status"))
            .and_then(Value::as_str)
        {
            status = value.to_string();
        } else if let Some(value) = result.as_ref() {
            result_status = value
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_owned);
            result_summary = value
                .get("summary")
                .and_then(Value::as_str)
                .map(str::to_owned);
            status = if result_status.as_deref() == Some("failed") {
                "failed".to_string()
            } else {
                "completed".to_string()
            };
        } else if let Some(value) = meta.get("status").and_then(Value::as_str) {
            status = value.to_string();
        }

        let started_at = meta
            .get("spawned_at")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| mtime_seconds(&dir.path));
        let mut summary = WorkerSummary {
            worker_id: worker_id.to_string(),
            task: truncate_chars(
                meta.get("task")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                TASK_EXCERPT,
            ),
            is_active: status_is_active(&status),
            duration_seconds: duration_seconds(started_at),
            started_at,
            profile_name: meta
                .get("profile_name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            batch_id: meta
                .get("batch_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            batch_index: meta.get("batch_index").and_then(Value::as_i64).unwrap_or(0),
            batch_size: meta.get("batch_size").and_then(Value::as_i64).unwrap_or(0),
            worker_seq: meta.get("worker_seq").and_then(Value::as_i64).unwrap_or(0),
            result_status,
            result_summary,
            explicit_report: meta.get("explicit_report").cloned(),
            status,
        };
        summary.duration_seconds = duration_seconds(summary.started_at);
        summary
    }

    /// Sync active-worker list used to seed a fresh stream.
    fn active_summaries(&self, session_id: &str) -> Vec<WorkerSummary> {
        let mut workers: Vec<WorkerSummary> = self
            .worker_dirs(session_id)
            .into_iter()
            .map(|(worker_id, dir)| self.summary_for(&worker_id, &dir))
            .filter(|summary| summary.is_active)
            .collect();
        sort_summaries(&mut workers);
        workers
    }

    async fn record_stop(
        &self,
        dir: &Path,
        worker_id: &str,
        target: ProcessTarget,
        forced: bool,
        previous_status: &str,
    ) -> Result<(), WorkerControlError> {
        let mechanism = match target {
            ProcessTarget::Group(_) => "process_group",
            ProcessTarget::Pid(_) => "process",
        };
        let control = json!({
            "worker_id": worker_id,
            "status": "stopped",
            "stopped_at": now_seconds(),
            "mechanism": mechanism,
            "forced": forced,
            "signal": if forced { "SIGKILL" } else { "SIGTERM" },
        });
        let rendered = serde_json::to_vec_pretty(&control)
            .map_err(|error| WorkerControlError::Runtime(error.to_string()))?;
        fs::write(dir.join("control.json"), rendered)
            .map_err(|error| WorkerControlError::Runtime(error.to_string()))?;

        // Terminal tombstone for readers that only look at result.json. An
        // existing result wins (the worker won the race and reported itself).
        let result_path = dir.join("result.json");
        if !result_path.exists() {
            let result = json!({
                "status": "stopped",
                "summary": "Worker stopped by queen.",
                "error": "Worker stopped by queen",
                "previous_status": previous_status,
                "duration_seconds": 0.0,
                "tokens_used": 0,
                "tool_calls_used": 0,
                "budget_limited": false,
            });
            let rendered = serde_json::to_vec_pretty(&result)
                .map_err(|error| WorkerControlError::Runtime(error.to_string()))?;
            fs::write(result_path, rendered)
                .map_err(|error| WorkerControlError::Runtime(error.to_string()))?;
        }
        Ok(())
    }

    async fn publish_stopped(
        &self,
        colony_id: Option<&str>,
        worker_id: &str,
        target: ProcessTarget,
        forced: bool,
    ) {
        let Some(bus) = &self.event_bus else {
            return;
        };
        let mut event = AgentEvent::new(EventType::SubagentReport, format!("worker:{worker_id}"));
        event.node_id = Some(worker_id.to_string());
        event.execution_id = Some(worker_id.to_string());
        event.colony_id = colony_id.map(str::to_owned);
        let mut data = Map::new();
        data.insert(
            "worker_id".to_string(),
            Value::String(worker_id.to_string()),
        );
        data.insert("status".to_string(), Value::String("stopped".to_string()));
        data.insert(
            "summary".to_string(),
            Value::String("Worker stopped by queen.".to_string()),
        );
        data.insert("error".to_string(), Value::Null);
        data.insert("forced".to_string(), Value::Bool(forced));
        data.insert(
            "mechanism".to_string(),
            Value::String(
                match target {
                    ProcessTarget::Group(_) => "process_group",
                    ProcessTarget::Pid(_) => "process",
                }
                .to_string(),
            ),
        );
        data.insert(
            "signal".to_string(),
            Value::String(if forced { "SIGKILL" } else { "SIGTERM" }.to_string()),
        );
        event.data = data;
        bus.publish(event).await;
    }
}

#[async_trait]
impl WorkerControl for DiskWorkerControl {
    async fn list_live(&self, session_id: &str) -> Vec<WorkerSummary> {
        let mut workers = Vec::new();
        for (worker_id, dir) in self.worker_dirs(session_id) {
            let mut summary = self.summary_for(&worker_id, &dir);
            if summary.status == "unknown" {
                let meta = read_json(&dir.path.join("meta.json")).unwrap_or(Value::Null);
                if let Some(target) = process_target(&meta)
                    && self.signaller.alive(target).await
                {
                    summary.status = "running".to_string();
                    summary.is_active = true;
                    summary.duration_seconds = duration_seconds(summary.started_at);
                }
            }
            if summary.is_active {
                workers.push(summary);
            }
        }
        sort_summaries(&mut workers);
        workers
    }

    async fn stop(
        &self,
        session_id: &str,
        worker_id: &str,
    ) -> Result<StopOutcome, WorkerControlError> {
        let Some(dir) = self.find_worker(session_id, worker_id) else {
            return Err(WorkerControlError::NotFound(format!(
                "Worker '{worker_id}' not found"
            )));
        };
        let meta = read_json(&dir.path.join("meta.json")).unwrap_or(Value::Null);
        let summary = self.summary_for(worker_id, &dir);

        if !summary.is_active {
            return Ok(StopOutcome::already_terminated(worker_id, summary.status));
        }

        let Some(target) = process_target(&meta) else {
            return Err(WorkerControlError::Unsupported(format!(
                "worker '{worker_id}' has no recorded process group; the live colony runtime \
                 owns in-process stop"
            )));
        };

        if !self.signaller.alive(target).await {
            return Ok(StopOutcome::already_terminated(worker_id, summary.status));
        }

        if let Err(error) = self.signaller.signal(target, ProcessSignal::Term).await
            && self.signaller.alive(target).await
        {
            return Err(WorkerControlError::Runtime(error));
        }

        let deadline = Instant::now() + self.grace;
        let mut forced = false;
        while self.signaller.alive(target).await {
            if Instant::now() >= deadline {
                forced = true;
                let _ = self.signaller.signal(target, ProcessSignal::Kill).await;
                break;
            }
            tokio::time::sleep(self.probe).await;
        }

        self.record_stop(&dir.path, worker_id, target, forced, &summary.status)
            .await?;
        self.publish_stopped(dir.colony_id.as_deref(), worker_id, target, forced)
            .await;

        Ok(StopOutcome {
            worker_id: worker_id.to_string(),
            stopped: true,
            status: "stopped".to_string(),
            reason: None,
            forced,
            mechanism: Some(
                match target {
                    ProcessTarget::Group(_) => "process_group",
                    ProcessTarget::Pid(_) => "process",
                }
                .to_string(),
            ),
        })
    }

    async fn stop_all(&self, session_id: &str) -> StopAllOutcome {
        let workers = self.list_live(session_id).await;
        let results = futures::future::join_all(
            workers
                .iter()
                .map(|worker| self.stop(session_id, &worker.worker_id)),
        )
        .await;
        let mut outcome = StopAllOutcome::default();
        for (worker, result) in workers.iter().zip(results) {
            match result {
                Ok(detail) if detail.stopped => {
                    outcome.stopped.push(detail.worker_id.clone());
                    if detail.forced {
                        outcome.timed_out.push(detail.worker_id);
                    }
                }
                Ok(_) => {}
                Err(error) => outcome
                    .errors
                    .push((worker.worker_id.clone(), error.to_string())),
            }
        }
        outcome
    }

    fn stream(&self, session_id: &str) -> WorkerEventStream {
        let (sender, receiver) = mpsc::channel(EVENT_QUEUE);
        let seeded = self.active_summaries(session_id);
        for worker in &seeded {
            let event = WorkerEvent::Started {
                worker_id: worker.worker_id.clone(),
                task: worker.task.clone(),
                status: worker.status.clone(),
                is_active: worker.is_active,
                started_at: worker.started_at,
                profile_name: worker.profile_name.clone(),
            };
            let _ = sender.try_send(event);
        }

        let Some(bus) = self.event_bus.clone() else {
            return WorkerEventStream::from_receiver(receiver);
        };

        let colonies: Arc<BTreeSet<String>> =
            Arc::new(self.session_colony_ids(session_id).into_iter().collect());
        let workers: Arc<HashSet<String>> =
            Arc::new(seeded.into_iter().map(|w| w.worker_id).collect());
        let event_handler = handler(move |event: AgentEvent| {
            let sender = sender.clone();
            let colonies = Arc::clone(&colonies);
            let workers = Arc::clone(&workers);
            async move {
                let Some(mapped) = WorkerEvent::from_agent_event(&event) else {
                    return;
                };
                if !colonies.is_empty() {
                    let belongs = event
                        .colony_id
                        .as_deref()
                        .is_some_and(|colony| colonies.contains(colony));
                    if !belongs {
                        return;
                    }
                } else if !workers.contains(mapped.worker_id()) {
                    // DM/no-colony session: only workers observed at subscribe
                    // time may emit frames; never leak another session's
                    // events.
                    return;
                }
                // A slow client drops frames instead of blocking the bus.
                let _ = sender.try_send(mapped);
            }
        });
        let subscription = bus.subscribe(
            WORKER_EVENT_TYPES,
            event_handler,
            SubscriptionFilters::default(),
        );
        WorkerEventStream::with_cleanup(receiver, move || {
            bus.unsubscribe(&subscription);
        })
    }

    async fn reap_timeline(
        &self,
        session_id: &str,
        worker_id: &str,
    ) -> Result<Value, WorkerControlError> {
        let Some(dir) = self.find_worker(session_id, worker_id) else {
            return Err(WorkerControlError::NotFound(format!(
                "Worker '{worker_id}' not found"
            )));
        };
        let meta = read_json(&dir.path.join("meta.json")).unwrap_or(Value::Null);
        let result = read_json(&dir.path.join("result.json"));
        let control = read_json(&dir.path.join("control.json"));
        let summary = self.summary_for(worker_id, &dir);

        let timestamp = |key: &str| {
            control
                .as_ref()
                .and_then(|value| value.get(key).and_then(Value::as_f64))
                .or_else(|| {
                    result
                        .as_ref()
                        .and_then(|value| value.get(key).and_then(Value::as_f64))
                })
                .or_else(|| meta.get(key).and_then(Value::as_f64))
        };
        let report_at = timestamp("report_published_at");
        let done_at = timestamp("done_callback_at");
        let sched_at = timestamp("reap_scheduled_at");
        let reaped_at = timestamp("reap_completed_at");
        let ordering_ok = [
            (report_at, done_at),
            (done_at, sched_at),
            (sched_at, reaped_at),
        ]
        .into_iter()
        .all(|(start, end)| match (start, end) {
            (Some(start), Some(end)) => start <= end,
            _ => true,
        });
        let delta = |start: Option<f64>, end: Option<f64>| match (start, end) {
            (Some(start), Some(end)) => {
                Value::from(((end - start) * 1000.0 * 1000.0).round() / 1000.0)
            }
            _ => Value::Null,
        };
        let reap_result = control
            .as_ref()
            .and_then(|value| value.get("reap_result").cloned())
            .or_else(|| {
                result
                    .as_ref()
                    .and_then(|value| value.get("reap_result").cloned())
            })
            .or_else(|| meta.get("reap_result").cloned())
            .unwrap_or(Value::Null);

        Ok(json!({
            "worker_id": worker_id,
            "status": summary.status,
            "profile_name": worker_id,
            "timestamps": {
                "report_published_at": report_at,
                "done_callback_at": done_at,
                "reap_scheduled_at": sched_at,
                "reap_completed_at": reaped_at,
            },
            "deltas_ms": {
                "report_to_done_callback": delta(report_at, done_at),
                "done_callback_to_reap_scheduled": delta(done_at, sched_at),
                "reap_scheduled_to_completed": delta(sched_at, reaped_at),
                "report_to_reap_completed": delta(report_at, reaped_at),
            },
            "ordering_ok": ordering_ok,
            "reap_result": reap_result,
        }))
    }
}

/// Event types that produce lifecycle frames.
const WORKER_EVENT_TYPES: [EventType; 12] = [
    EventType::ExecutionStarted,
    EventType::NodeLoopStarted,
    EventType::StreamStarted,
    EventType::LlmTextDelta,
    EventType::ClientOutputDelta,
    EventType::ClientInputRequested,
    EventType::EscalationRequested,
    EventType::ExecutionCompleted,
    EventType::ExecutionFailed,
    EventType::WorkerCompleted,
    EventType::WorkerFailed,
    EventType::SubagentReport,
];

fn status_is_active(status: &str) -> bool {
    ACTIVE_STATUSES.contains(&status)
}

fn duration_seconds(started_at: f64) -> f64 {
    if started_at <= 0.0 {
        return 0.0;
    }
    ((now_seconds() - started_at).max(0.0) * 10.0).round() / 10.0
}

fn sort_summaries(workers: &mut [WorkerSummary]) {
    workers.sort_by(|left, right| {
        right
            .is_active
            .cmp(&left.is_active)
            .then_with(|| right.duration_seconds.total_cmp(&left.duration_seconds))
    });
}

fn truncate_chars(text: String, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text;
    }
    text.chars().take(limit).collect()
}

fn process_target(meta: &Value) -> Option<ProcessTarget> {
    for key in ["process_group", "pgid", "process_group_id"] {
        if let Some(group) = meta.get(key).and_then(Value::as_i64)
            && let Ok(group) = i32::try_from(group)
            && group > 0
        {
            return Some(ProcessTarget::Group(group));
        }
    }
    meta.get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
        .map(ProcessTarget::Pid)
}

fn mtime_seconds(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as f64 / 1_000_000_000.0)
        .unwrap_or(0.0)
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    fn home() -> (TempDir, Home) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let home = Home::new(temp.path().join("hive"));
        (temp, home)
    }

    fn colony_session(home: &Home, session_id: &str) {
        let dir = home
            .colonies_dir()
            .join("demo")
            .join("queens")
            .join("queen_growth")
            .join("sessions")
            .join(session_id);
        fs::create_dir_all(dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
    }

    fn worker_dir(home: &Home, worker_id: &str) -> PathBuf {
        let dir = home.colony_workers_dir("demo").join(worker_id);
        fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("mkdir: {error}"));
        dir
    }

    fn write(path: &Path, value: &Value) {
        fs::write(path, serde_json::to_vec(value).unwrap_or_default())
            .unwrap_or_else(|error| panic!("write: {error}"));
    }

    fn meta(dir: &Path, extra: Value) {
        let mut value = json!({
            "worker_id": "w1",
            "queen_session_id": "session_1",
            "task": "do the thing",
            "spawned_at": 10.0,
            "profile_name": "default",
        });
        if let (Some(base), Value::Object(extra)) = (value.as_object_mut(), extra) {
            base.extend(extra);
        }
        write(&dir.join("meta.json"), &value);
    }

    #[test]
    fn lifecycle_event_names_and_payloads_are_stable() {
        assert_eq!(
            WorkerEvent::EVENT_NAMES,
            [
                "worker.started",
                "worker.output",
                "worker.question",
                "worker.completed",
                "worker.failed"
            ]
        );

        let started = WorkerEvent::Started {
            worker_id: "w1".into(),
            task: "task".into(),
            status: "running".into(),
            is_active: true,
            started_at: 1.5,
            profile_name: "default".into(),
        };
        assert_eq!(started.event_name(), "worker.started");
        assert_eq!(started.payload()["started_at"], json!(1.5));

        let output = WorkerEvent::Output {
            worker_id: "w1".into(),
            content: "hi".into(),
            seq: 7,
        };
        assert_eq!(output.event_name(), "worker.output");
        assert_eq!(output.payload()["seq"], json!(7));

        let question = WorkerEvent::Question {
            worker_id: "w1".into(),
            request_id: Some("r1".into()),
            question: "which?".into(),
        };
        assert_eq!(question.payload()["request_id"], json!("r1"));

        let completed = WorkerEvent::Completed {
            worker_id: "w1".into(),
            status: "success".into(),
            summary: Some("done".into()),
            result: Some(json!({"n": 1})),
        };
        assert_eq!(completed.payload()["summary"], json!("done"));

        let failed = WorkerEvent::Failed {
            worker_id: "w1".into(),
            status: "failed".into(),
            error: "boom".into(),
        };
        assert_eq!(failed.payload()["error"], json!("boom"));
    }

    #[test]
    fn bus_events_map_to_lifecycle_frames() {
        let mut started = AgentEvent::new(EventType::NodeLoopStarted, "worker:w1");
        started.node_id = Some("w1".into());
        started
            .data
            .insert("task".into(), Value::String("do it".into()));
        assert!(matches!(
            WorkerEvent::from_agent_event(&started),
            Some(WorkerEvent::Started { worker_id, .. }) if worker_id == "w1"
        ));

        let mut output = AgentEvent::new(EventType::ClientOutputDelta, "worker:w1");
        output
            .data
            .insert("worker_id".into(), Value::String("w1".into()));
        output
            .data
            .insert("text".into(), Value::String("chunk".into()));
        output.seq = 9;
        assert!(matches!(
            WorkerEvent::from_agent_event(&output),
            Some(WorkerEvent::Output { content, seq, .. }) if content == "chunk" && seq == 9
        ));

        let mut question = AgentEvent::new(EventType::ClientInputRequested, "worker:w1");
        question
            .data
            .insert("worker_id".into(), Value::String("w1".into()));
        question
            .data
            .insert("question".into(), Value::String("pick".into()));
        question
            .data
            .insert("request_id".into(), Value::String("r1".into()));
        assert!(matches!(
            WorkerEvent::from_agent_event(&question),
            Some(WorkerEvent::Question { request_id: Some(id), .. }) if id == "r1"
        ));

        let mut report = AgentEvent::new(EventType::SubagentReport, "worker:w1");
        report
            .data
            .insert("worker_id".into(), Value::String("w1".into()));
        report
            .data
            .insert("status".into(), Value::String("success".into()));
        report
            .data
            .insert("summary".into(), Value::String("done".into()));
        assert!(matches!(
            WorkerEvent::from_agent_event(&report),
            Some(WorkerEvent::Completed { summary: Some(text), .. }) if text == "done"
        ));

        report
            .data
            .insert("status".into(), Value::String("failed".into()));
        report
            .data
            .insert("error".into(), Value::String("boom".into()));
        assert!(matches!(
            WorkerEvent::from_agent_event(&report),
            Some(WorkerEvent::Failed { error, .. }) if error == "boom"
        ));

        let unrelated = AgentEvent::new(EventType::TaskCreated, "worker:w1");
        assert!(WorkerEvent::from_agent_event(&unrelated).is_none());
    }

    #[tokio::test]
    async fn event_stream_drop_runs_cleanup() {
        let (_sender, receiver) = mpsc::channel(1);
        let cleaned = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cleaned);
        let stream = WorkerEventStream::with_cleanup(receiver, move || {
            flag.store(true, Ordering::SeqCst);
        });
        drop(stream);
        assert!(cleaned.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn disk_control_lists_recorded_active_workers() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(&dir, json!({}));
        write(&dir.join("control.json"), &json!({"status": "running"}));

        let control = DiskWorkerControl::new(home);
        let workers = control.list_live("session_1").await;
        assert_eq!(workers.len(), 1);
        assert_eq!(workers[0].worker_id, "w1");
        assert!(workers[0].is_active);
        assert_eq!(workers[0].status, "running");

        let error = control.stop("session_1", "w1").await.unwrap_err();
        assert!(matches!(error, WorkerControlError::Unsupported(_)));
        assert!(error.to_string().contains("no recorded process group"));
    }

    #[tokio::test]
    async fn disk_control_completed_workers_are_not_live() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(&dir, json!({}));
        write(&dir.join("result.json"), &json!({"status": "completed"}));

        let control = DiskWorkerControl::new(home);
        assert!(control.list_live("session_1").await.is_empty());
        let outcome = control
            .stop("session_1", "w1")
            .await
            .unwrap_or_else(|error| panic!("stop: {error}"));
        assert!(!outcome.stopped);
        assert_eq!(outcome.reason.as_deref(), Some("Worker already terminated"));
    }

    #[derive(Default)]
    struct FakeSignaller {
        alive: AtomicBool,
        terminate: AtomicBool,
        signals: Mutex<Vec<(ProcessTarget, ProcessSignal)>>,
    }

    impl FakeSignaller {
        fn new(alive: bool, terminate: bool) -> Self {
            Self {
                alive: AtomicBool::new(alive),
                terminate: AtomicBool::new(terminate),
                signals: Mutex::new(Vec::new()),
            }
        }

        fn signals(&self) -> Vec<(ProcessTarget, ProcessSignal)> {
            self.signals
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        }
    }

    #[async_trait]
    impl ProcessSignaller for FakeSignaller {
        async fn signal(&self, target: ProcessTarget, signal: ProcessSignal) -> Result<(), String> {
            self.signals
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push((target, signal));
            match signal {
                ProcessSignal::Term if self.terminate.load(Ordering::SeqCst) => {
                    self.alive.store(false, Ordering::SeqCst);
                }
                ProcessSignal::Kill => self.alive.store(false, Ordering::SeqCst),
                _ => {}
            }
            Ok(())
        }

        async fn alive(&self, _target: ProcessTarget) -> bool {
            self.alive.load(Ordering::SeqCst)
        }
    }

    #[tokio::test]
    async fn stop_signals_group_and_writes_terminal_state() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(&dir, json!({"process_group": 4242}));
        write(&dir.join("control.json"), &json!({"status": "running"}));

        let signaller = Arc::new(FakeSignaller::new(true, true));
        let control = DiskWorkerControl::new(home)
            .with_signaller(signaller.clone() as Arc<dyn ProcessSignaller>);
        let outcome = control
            .stop("session_1", "w1")
            .await
            .unwrap_or_else(|error| panic!("stop: {error}"));
        assert!(outcome.stopped);
        assert!(!outcome.forced);
        assert_eq!(outcome.mechanism.as_deref(), Some("process_group"));
        assert_eq!(
            signaller.signals(),
            vec![(ProcessTarget::Group(4242), ProcessSignal::Term)]
        );

        let control_file: Value =
            serde_json::from_slice(&fs::read(dir.join("control.json")).unwrap()).unwrap();
        assert_eq!(control_file["status"], json!("stopped"));
        assert_eq!(control_file["forced"], json!(false));
        let result: Value =
            serde_json::from_slice(&fs::read(dir.join("result.json")).unwrap()).unwrap();
        assert_eq!(result["status"], json!("stopped"));
    }

    #[tokio::test]
    async fn stop_escalates_to_kill_after_grace() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(&dir, json!({"pgid": 5151}));
        write(&dir.join("control.json"), &json!({"status": "running"}));

        let signaller = Arc::new(FakeSignaller::new(true, false));
        let control = DiskWorkerControl::new(home)
            .with_signaller(signaller.clone() as Arc<dyn ProcessSignaller>)
            .with_grace(Duration::from_millis(5))
            .with_probe(Duration::from_millis(1));
        let outcome = control
            .stop("session_1", "w1")
            .await
            .unwrap_or_else(|error| panic!("stop: {error}"));
        assert!(outcome.stopped);
        assert!(outcome.forced);
        assert_eq!(
            signaller.signals(),
            vec![
                (ProcessTarget::Group(5151), ProcessSignal::Term),
                (ProcessTarget::Group(5151), ProcessSignal::Kill),
            ]
        );
        let control_file: Value =
            serde_json::from_slice(&fs::read(dir.join("control.json")).unwrap()).unwrap();
        assert_eq!(control_file["signal"], json!("SIGKILL"));
    }

    #[tokio::test]
    async fn stopped_event_is_published_on_the_bus() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(&dir, json!({"process_group": 6161}));
        write(&dir.join("control.json"), &json!({"status": "running"}));

        let bus = Arc::new(EventBus::with_max_history(64));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        bus.subscribe(
            [EventType::SubagentReport],
            handler(move |event| {
                let sink = Arc::clone(&sink);
                async move {
                    sink.lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(event);
                }
            }),
            SubscriptionFilters::default(),
        );

        let signaller = Arc::new(FakeSignaller::new(true, true));
        let control = DiskWorkerControl::new(home)
            .with_event_bus(bus)
            .with_signaller(signaller as Arc<dyn ProcessSignaller>);
        control
            .stop("session_1", "w1")
            .await
            .unwrap_or_else(|error| panic!("stop: {error}"));

        let events = seen.lock().unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data["worker_id"], json!("w1"));
        assert_eq!(events[0].data["status"], json!("stopped"));
        assert_eq!(events[0].colony_id.as_deref(), Some("demo"));
    }

    #[tokio::test]
    async fn stream_seeds_active_workers_maps_bus_and_unsubscribes() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(&dir, json!({}));
        write(&dir.join("control.json"), &json!({"status": "running"}));

        let bus = Arc::new(EventBus::with_max_history(64));
        let control = DiskWorkerControl::new(home).with_event_bus(Arc::clone(&bus));
        let mut stream = control.stream("session_1");
        assert_eq!(bus.subscription_count(), 1);
        assert!(matches!(
            stream.recv().await,
            Some(WorkerEvent::Started { worker_id, .. }) if worker_id == "w1"
        ));

        let mut event = AgentEvent::new(EventType::ClientOutputDelta, "worker:w1");
        event.colony_id = Some("demo".into());
        event
            .data
            .insert("worker_id".into(), Value::String("w1".into()));
        event
            .data
            .insert("text".into(), Value::String("hello".into()));
        bus.publish(event).await;
        assert!(matches!(
            stream.recv().await,
            Some(WorkerEvent::Output { content, .. }) if content == "hello"
        ));

        drop(stream);
        assert_eq!(bus.subscription_count(), 0);
    }

    #[tokio::test]
    async fn stream_filters_by_session_colony_before_any_worker_exists() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");

        let bus = Arc::new(EventBus::with_max_history(64));
        let control = DiskWorkerControl::new(home).with_event_bus(Arc::clone(&bus));
        let mut stream = control.stream("session_1");

        let mut own = AgentEvent::new(EventType::ClientOutputDelta, "worker:w_new");
        own.colony_id = Some("demo".into());
        own.data
            .insert("worker_id".into(), Value::String("w_new".into()));
        own.data.insert("text".into(), Value::String("mine".into()));
        bus.publish(own).await;
        assert!(matches!(
            stream.recv().await,
            Some(WorkerEvent::Output { worker_id, content, .. })
                if worker_id == "w_new" && content == "mine"
        ));

        let mut foreign = AgentEvent::new(EventType::ClientOutputDelta, "worker:w_other");
        foreign.colony_id = Some("other".into());
        foreign
            .data
            .insert("worker_id".into(), Value::String("w_other".into()));
        foreign
            .data
            .insert("text".into(), Value::String("theirs".into()));
        bus.publish(foreign).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), stream.recv())
                .await
                .is_err(),
            "foreign colony event leaked into the session stream"
        );

        drop(stream);
        assert_eq!(bus.subscription_count(), 0);
    }

    #[tokio::test]
    async fn reap_timeline_reports_recorded_timestamps() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");
        meta(
            &dir,
            json!({
                "report_published_at": 10.0,
                "done_callback_at": 11.0,
                "reap_scheduled_at": 12.0,
                "reap_completed_at": 13.0,
                "reap_result": {"ok": true},
            }),
        );

        let control = DiskWorkerControl::new(home);
        let timeline = control
            .reap_timeline("session_1", "w1")
            .await
            .unwrap_or_else(|error| panic!("timeline: {error}"));
        assert_eq!(timeline["ordering_ok"], json!(true));
        assert_eq!(
            timeline["deltas_ms"]["report_to_done_callback"],
            json!(1000.0)
        );
        assert_eq!(timeline["reap_result"], json!({"ok": true}));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn os_signaller_kills_a_sigterm_ignoring_process_group() {
        let (_temp, home) = home();
        colony_session(&home, "session_1");
        let dir = worker_dir(&home, "w1");

        // Readiness barrier: the shell must have installed the TERM trap and
        // started `sleep` before the test sends SIGTERM.
        let ready = dir.join("ready");
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "trap '' TERM; touch '{}'; sleep 30",
                ready.to_string_lossy()
            ))
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|error| panic!("spawn: {error}"));
        for _ in 0..200 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ready.exists(), "child did not become ready");
        let pgid = child.id().unwrap_or_default();
        meta(&dir, json!({"process_group": pgid}));
        write(&dir.join("control.json"), &json!({"status": "running"}));

        let control = DiskWorkerControl::new(home)
            .with_grace(Duration::from_millis(100))
            .with_probe(Duration::from_millis(10));
        let outcome = control
            .stop("session_1", "w1")
            .await
            .unwrap_or_else(|error| panic!("stop: {error}"));
        assert!(outcome.stopped);
        assert!(outcome.forced);

        let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .unwrap_or_else(|_| panic!("child did not exit"))
            .unwrap_or_else(|error| panic!("wait: {error}"));
        assert!(!status.success());
    }
}
