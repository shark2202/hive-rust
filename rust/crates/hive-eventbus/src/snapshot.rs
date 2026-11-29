//! Session snapshot projection and request-resolution bookkeeping.
//!
//! Parity: `framework/host/event_bus.py::compute_session_snapshot` and
//! `collect_resolved_request_seqs`; `go_hive/go-hive/internal/eventbus/snapshot.go`.
//! Activity comes *only* from the sticky loop-state cell — never re-derived
//! from side-effect events. The only override is the staleness backstop.

use std::collections::BTreeSet;

use chrono::NaiveDateTime;
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::bus::{EventBus, lock};
use crate::event::{format_iso, optional_string};
use crate::event_type::EventType;

/// Sticky copy of the loop's last `LOOP_STATE_CHANGED` announcement.
#[derive(Clone, Debug)]
pub struct LoopStateCell {
    /// `LoopActivity` value.
    pub activity: Option<Value>,
    /// Granular park reason.
    pub park_reason: Option<Value>,
    /// Granular interrupt cause.
    pub interrupt_cause: Option<Value>,
    /// Outstanding questions, when parked on user input.
    pub questions: Option<Value>,
    /// Announcing stream.
    pub stream_id: String,
    /// Announcing node.
    pub node_id: Option<String>,
    /// Announcing execution.
    pub execution_id: Option<String>,
    /// Announcement timestamp.
    pub at: NaiveDateTime,
    /// Announcement sequence number.
    pub seq: i64,
}

/// The `session_snapshot` payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionSnapshot {
    /// Bus sequence counter at snapshot time.
    pub snapshot_seq: i64,
    /// Authoritative loop activity (`executing` / `awaiting_user` /
    /// `interrupted`), or `null` before the loop announces.
    pub activity: Option<String>,
    /// `activity == "executing"`.
    pub is_executing: bool,
    /// `activity == "awaiting_user"`.
    pub awaiting_input: bool,
    /// `activity == "interrupted"` (including the stale backstop).
    pub interrupted: bool,
    /// Interrupt cause when interrupted.
    pub interrupt_cause: Option<String>,
    /// Execution currently in flight.
    pub current_execution_id: Option<String>,
    /// Tool calls started and not yet completed.
    pub current_tool_calls: Vec<Map<String, Value>>,
    /// `interrupted` / `awaiting_input` / `tool` / `llm`.
    pub queen_busy_reason: Option<String>,
    /// Park reason when awaiting input or interrupted.
    pub park_reason: Option<String>,
    /// Questions awaiting an answer.
    pub pending_questions: Option<Value>,
    /// Sequence of the latest still-open input request.
    pub last_event_seq: Option<i64>,
    /// Timestamp of the newest event (any stream).
    pub last_event_at: Option<String>,
    /// Timestamp of the newest non-worker event.
    pub last_queen_event_at: Option<String>,
}

const STALENESS_WINDOW: chrono::TimeDelta = chrono::TimeDelta::seconds(300);

impl EventBus {
    /// Project the queen's current state from retained history + the loop cell.
    // Parity: framework/host/event_bus.py::compute_session_snapshot
    pub fn compute_session_snapshot(&self) -> SessionSnapshot {
        let (history, snapshot_seq, cell) = {
            let core = lock(&self.core);
            (
                core.history.clone(),
                core.seq_counter,
                core.latest_loop_state.clone(),
            )
        };

        let mut open_tools: IndexMap<String, Map<String, Value>> = IndexMap::new();
        let mut current_execution_id: Option<String> = None;
        let mut last_event_ts: Option<NaiveDateTime> = None;
        let mut last_queen_event_ts: Option<NaiveDateTime> = None;
        let mut last_unresolved_req_seq: Option<i64> = None;
        let mut pending_questions: Option<Value> = None;

        for event in &history {
            last_event_ts = Some(event.timestamp);
            let stream = if event.stream_id.is_empty() {
                "queen"
            } else {
                event.stream_id.as_str()
            };
            if stream.starts_with("worker") {
                continue;
            }
            last_queen_event_ts = Some(event.timestamp);

            match event.event_type {
                EventType::ExecutionStarted => {
                    current_execution_id = event.execution_id.clone();
                }
                EventType::ExecutionCompleted | EventType::ExecutionFailed => {
                    current_execution_id = None;
                    open_tools.clear();
                }
                EventType::ToolCallStarted => {
                    if let Some(tool_use_id) = event
                        .data
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                    {
                        let mut entry = Map::new();
                        entry.insert("id".to_string(), Value::String(tool_use_id.to_string()));
                        entry.insert(
                            "name".to_string(),
                            event.data.get("tool_name").cloned().unwrap_or(Value::Null),
                        );
                        entry.insert(
                            "started_at".to_string(),
                            Value::String(format_iso(event.timestamp)),
                        );
                        entry.insert(
                            "execution_id".to_string(),
                            optional_string(&event.execution_id),
                        );
                        entry.insert("seq".to_string(), Value::from(event.seq));
                        open_tools.insert(tool_use_id.to_string(), entry);
                    }
                }
                EventType::ToolCallCompleted => {
                    if let Some(tool_use_id) = event
                        .data
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                    {
                        open_tools.shift_remove(tool_use_id);
                    }
                }
                EventType::ClientInputRequested => {
                    last_unresolved_req_seq = Some(event.seq);
                    pending_questions = match event.data.get("questions") {
                        Some(Value::Array(questions)) => Some(Value::Array(questions.clone())),
                        _ => None,
                    };
                }
                EventType::ClientInputReceived => {
                    last_unresolved_req_seq = None;
                    pending_questions = None;
                }
                _ => {}
            }
        }

        let mut activity = cell
            .as_ref()
            .and_then(|cell| cell.activity.as_ref())
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut park_reason = cell
            .as_ref()
            .and_then(|cell| cell.park_reason.as_ref())
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut interrupt_cause = cell
            .as_ref()
            .and_then(|cell| cell.interrupt_cause.as_ref())
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(Value::Array(questions)) =
            cell.as_ref().and_then(|cell| cell.questions.as_ref())
        {
            pending_questions = Some(Value::Array(questions.clone()));
        }

        let mut is_executing = activity.as_deref() == Some("executing");
        let awaiting_input = activity.as_deref() == Some("awaiting_user");
        let mut interrupted = activity.as_deref() == Some("interrupted");

        if !is_executing {
            open_tools.clear();
        }

        if is_executing
            && let Some(last_queen_event_ts) = last_queen_event_ts
            && self.clock.now() - last_queen_event_ts > STALENESS_WINDOW
        {
            is_executing = false;
            interrupted = true;
            activity = Some("interrupted".to_string());
            interrupt_cause = Some("stale".to_string());
            current_execution_id = None;
            open_tools.clear();
        }

        let queen_busy_reason = if interrupted {
            Some("interrupted".to_string())
        } else if awaiting_input {
            Some("awaiting_input".to_string())
        } else if is_executing {
            Some(if open_tools.is_empty() { "llm" } else { "tool" }.to_string())
        } else {
            None
        };

        SessionSnapshot {
            snapshot_seq,
            activity,
            is_executing,
            awaiting_input,
            interrupted,
            interrupt_cause: if interrupted { interrupt_cause } else { None },
            current_execution_id,
            current_tool_calls: open_tools.values().cloned().collect(),
            queen_busy_reason,
            park_reason: if awaiting_input || interrupted {
                park_reason.take()
            } else {
                None
            },
            pending_questions: if awaiting_input {
                pending_questions
            } else {
                None
            },
            last_event_seq: last_unresolved_req_seq,
            last_event_at: last_event_ts.map(format_iso),
            last_queen_event_at: last_queen_event_ts.map(format_iso),
        }
    }

    /// Sequence numbers of `CLIENT_INPUT_REQUESTED` events already answered by
    /// a later `CLIENT_INPUT_RECEIVED`.
    // Parity: framework/host/event_bus.py::collect_resolved_request_seqs
    pub fn collect_resolved_request_seqs(&self) -> BTreeSet<i64> {
        let history = lock(&self.core).history.clone();
        let mut resolved = BTreeSet::new();
        let mut unresolved = BTreeSet::new();
        for event in &history {
            match event.event_type {
                EventType::ClientInputRequested => {
                    unresolved.insert(event.seq);
                }
                EventType::ClientInputReceived => {
                    resolved.extend(unresolved.iter().copied());
                    unresolved.clear();
                }
                _ => {}
            }
        }
        resolved
    }
}
