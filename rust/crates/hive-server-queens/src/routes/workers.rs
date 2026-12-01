//! Worker routes (`/api/sessions/{id}/workers*`).
//!
//! Trace: SRV-04. Upstream: `framework/server/routes_colony_workers.py`,
//! `routes_workers.py`; reference `go_hive/go-hive/internal/server/
//! routes_workers.go`, `routes/colony_workers`. Contract:
//! `contracts/openapi.json` `/api/sessions/{session_id}/workers*`.
//!
//! Reads fall back to the on-disk run directory exactly like upstream's
//! historical path: `meta.json`, `result.json` and the `conversations/parts/`
//! transcript. Live/in-memory operations (list merge, stop, stream, reap
//! timeline) go through the injected [`crate::worker_control::WorkerControl`];
//! without one they keep the explicit `503` inventory answer (R-021).

use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderValue;
use axum::response::Response;
use axum::routing::{get, post};
use futures::Stream;
use hive_colony::{colony_id_for_session_dir, iter_queen_session_dirs};
use hive_server::sse::{SseFrame, keepalive_frame};
use hive_tasks::TaskStore;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, Interval, interval_at};

use crate::GroupState;
use crate::util::{not_found, ok, unavailable, validate_path_segment, validate_worker_id};
use crate::worker_control::{WorkerControlError, WorkerEventStream};

const CONVERSATION_MAX_PARTS: usize = 2000;
const CONVERSATION_CONTENT_CAP: usize = 20_000;
/// Idle heartbeat cadence, matching the shared SSE transport.
const WORKER_STREAM_HEARTBEAT: Duration = Duration::from_secs(15);

/// Register the worker group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/sessions/{session_id}/workers", get(list_workers))
        .route(
            "/api/sessions/{session_id}/workers/stream",
            get(stream_workers),
        )
        .route(
            "/api/sessions/{session_id}/workers/stop-all",
            post(stop_all_workers),
        )
        .route(
            "/api/sessions/{session_id}/workers/{worker_id}",
            get(get_worker),
        )
        .route(
            "/api/sessions/{session_id}/workers/{worker_id}/conversation",
            get(get_worker_conversation),
        )
        .route(
            "/api/sessions/{session_id}/workers/{worker_id}/stop",
            post(stop_worker),
        )
        .route(
            "/api/sessions/{session_id}/workers/{worker_id}/reap-timeline",
            get(reap_timeline),
        )
}

/// `503` reason used when no [`WorkerControl`] is injected (R-021).
const WORKER_RUNTIME_REASON: &str =
    "colony runtime is not wired in this build; worker control needs the live runtime";

/// `GET /api/sessions/{session_id}/workers`: live registry first, then the
/// colony and legacy on-disk worker trees (upstream merges both).
async fn list_workers(
    State(state): State<GroupState>,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    if !validate_path_segment(&session_id) {
        return session_not_found(&session_id);
    }
    let directories = session_dirs(&state, &session_id);
    if directories.is_empty() {
        return session_not_found(&session_id);
    }

    let mut workers: Vec<Value> = Vec::new();
    let mut known: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Live registry first (upstream merges `runtime.list_workers()` before the
    // disk walks and suppresses duplicate ids).
    if let Some(control) = state.worker_control() {
        for summary in control.list_live(&session_id).await {
            known.insert(summary.worker_id.clone());
            workers.push(summary.to_value());
        }
    }

    // Current layout: <colony>/workers/<worker_id>/, filtered by meta.json's
    // queen_session_id so concurrent queen sessions don't see each other.
    let mut colony_ids: Vec<String> = directories
        .iter()
        .filter_map(|dir| colony_id_for_session_dir(dir))
        .collect();
    for dir in &directories {
        if let Some(meta) = read_json(&dir.join("meta.json"))
            && let Some(colony_id) = meta.get("colony_id").and_then(Value::as_str)
            && !colony_id.is_empty()
            && !colony_ids.iter().any(|known| known == colony_id)
        {
            colony_ids.push(colony_id.to_string());
        }
    }
    for colony_id in colony_ids {
        let workers_dir = state.home().colony_workers_dir(&colony_id);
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
            if known.contains(&worker_id) {
                continue;
            }
            let Some(meta) = read_json(&entry.path().join("meta.json")) else {
                continue;
            };
            if meta.get("queen_session_id").and_then(Value::as_str) != Some(session_id.as_str()) {
                continue;
            }
            workers.push(historical_worker(&worker_id, &entry.path(), Some(&meta)));
            known.insert(worker_id);
        }
    }

    // Legacy layout: <queen session dir>/workers/<worker_id>/.
    for dir in &directories {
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
            if known.contains(&worker_id) {
                continue;
            }
            workers.push(historical_worker(&worker_id, &entry.path(), None));
            known.insert(worker_id);
        }
    }

    let store = TaskStore::from_home(state.home());
    for worker in &mut workers {
        if worker.get("status").and_then(Value::as_str) == Some("historical") {
            continue;
        }
        let worker_id = worker
            .get("worker_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let tasks = store.list_tasks(worker_id, false);
        if !tasks.is_empty() {
            worker["task_summary"] = json!({
                "total": tasks.iter().filter(|task| task.status != hive_tasks::TaskStatus::Archived).count(),
                "completed": tasks.iter().filter(|task| task.status == hive_tasks::TaskStatus::Completed).count(),
                "in_progress": tasks.iter().filter(|task| task.status == hive_tasks::TaskStatus::InProgress).count(),
                "pending": tasks.iter().filter(|task| task.status == hive_tasks::TaskStatus::Pending).count(),
            });
        }
    }

    ok(json!({ "workers": workers }))
}

/// `GET /api/sessions/{session_id}/workers/stream`: lifecycle SSE frames.
///
/// Frames are `worker.started` / `worker.output` / `worker.question` /
/// `worker.completed` / `worker.failed`; [`SseFrame`] keeps the canonical
/// `event` then `data` line order and compact JSON spelling from
/// `contracts/sse-frames/`. Dropping the body (client disconnect) drops the
/// [`WorkerEventStream`], which unsubscribes from the event bus.
async fn stream_workers(
    State(state): State<GroupState>,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    if !validate_path_segment(&session_id) || session_dirs(&state, &session_id).is_empty() {
        return session_not_found(&session_id);
    }
    let Some(control) = state.worker_control() else {
        return unavailable(WORKER_RUNTIME_REASON);
    };
    let events = control.stream(&session_id);
    worker_sse_response(events)
}

fn worker_sse_response(events: WorkerEventStream) -> Response {
    let body = Body::from_stream(WorkerSseStream::new(events));
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    // Upstream routes_workers.py sends this exact cache directive.
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("keep-alive"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

/// One lifecycle frame per event plus an idle `: keepalive` comment.
struct WorkerSseStream {
    events: WorkerEventStream,
    heartbeat: Interval,
    finished: bool,
}

impl WorkerSseStream {
    fn new(events: WorkerEventStream) -> Self {
        Self {
            events,
            heartbeat: interval_at(
                Instant::now() + WORKER_STREAM_HEARTBEAT,
                WORKER_STREAM_HEARTBEAT,
            ),
            finished: false,
        }
    }
}

impl Stream for WorkerSseStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.finished {
            return Poll::Ready(None);
        }
        match this.events.poll_recv(context) {
            Poll::Ready(Some(event)) => {
                let frame = SseFrame::event(event.event_name(), event.payload());
                Poll::Ready(Some(Ok(frame.to_bytes())))
            }
            Poll::Ready(None) => {
                this.finished = true;
                Poll::Ready(None)
            }
            Poll::Pending => match this.heartbeat.poll_tick(context) {
                Poll::Ready(_) => Poll::Ready(Some(Ok(keepalive_frame()))),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

/// `POST /api/sessions/{session_id}/workers/{worker_id}/stop`.
async fn stop_worker(
    State(state): State<GroupState>,
    AxumPath((session_id, worker_id)): AxumPath<(String, String)>,
) -> Response {
    if !validate_path_segment(&session_id) || session_dirs(&state, &session_id).is_empty() {
        return session_not_found(&session_id);
    }
    if !validate_worker_id(&worker_id) {
        return worker_not_found(&worker_id);
    }
    let Some(control) = state.worker_control() else {
        return unavailable(WORKER_RUNTIME_REASON);
    };
    match control.stop(&session_id, &worker_id).await {
        Ok(outcome) if outcome.stopped => ok(json!({
            "stopped": true,
            "worker_id": worker_id,
            "detail": outcome.to_detail_value(),
        })),
        Ok(outcome) => ok(json!({
            "stopped": false,
            "reason": outcome.reason.clone().unwrap_or_else(|| "Worker already terminated".to_string()),
            "worker_id": worker_id,
            "status": outcome.status,
        })),
        Err(WorkerControlError::NotFound(message)) => not_found(message),
        Err(WorkerControlError::Unsupported(message)) => unavailable(message),
        Err(WorkerControlError::Runtime(message)) => crate::util::json(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            json!({"stopped": false, "error": message, "worker_id": worker_id}),
        ),
    }
}

/// `POST /api/sessions/{session_id}/workers/stop-all`.
async fn stop_all_workers(
    State(state): State<GroupState>,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    if !validate_path_segment(&session_id) || session_dirs(&state, &session_id).is_empty() {
        return session_not_found(&session_id);
    }
    let Some(control) = state.worker_control() else {
        return unavailable(WORKER_RUNTIME_REASON);
    };
    ok(control.stop_all(&session_id).await.to_value())
}

/// `GET /api/sessions/{session_id}/workers/{worker_id}/reap-timeline`.
async fn reap_timeline(
    State(state): State<GroupState>,
    AxumPath((session_id, worker_id)): AxumPath<(String, String)>,
) -> Response {
    if !validate_path_segment(&session_id) || session_dirs(&state, &session_id).is_empty() {
        return session_not_found(&session_id);
    }
    if !validate_worker_id(&worker_id) {
        return worker_not_found(&worker_id);
    }
    let Some(control) = state.worker_control() else {
        return unavailable(WORKER_RUNTIME_REASON);
    };
    match control.reap_timeline(&session_id, &worker_id).await {
        Ok(value) => ok(value),
        Err(WorkerControlError::NotFound(message)) => not_found(message),
        Err(WorkerControlError::Unsupported(message)) => unavailable(message),
        Err(WorkerControlError::Runtime(message)) => crate::util::internal_with(message),
    }
}

fn historical_worker(worker_id: &str, dir: &Path, meta: Option<&Value>) -> Value {
    let task = meta
        .and_then(|meta| meta.get("task"))
        .filter(|value| crate::util::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::String(extract_historical_task(dir)));
    let goal = meta
        .and_then(|meta| meta.get("goal"))
        .cloned()
        .unwrap_or(Value::Null);
    let started_at = meta
        .and_then(|meta| meta.get("spawned_at"))
        .filter(|value| crate::util::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::from(mtime_seconds(dir)));
    let profile_name = meta
        .and_then(|meta| meta.get("profile_name"))
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let batch = meta
        .map(|meta| {
            json!({
                "batch_id": meta.get("batch_id").cloned().unwrap_or(Value::String(String::new())),
                "batch_index": meta.get("batch_index").cloned().unwrap_or(Value::from(0)),
                "batch_size": meta.get("batch_size").cloned().unwrap_or(Value::from(0)),
                "worker_seq": meta.get("worker_seq").cloned().unwrap_or(Value::from(0)),
            })
        })
        .unwrap_or_else(|| json!({"batch_id":"","batch_index":0,"batch_size":0,"worker_seq":0}));
    json!({
        "worker_id": worker_id,
        "task": task,
        "goal": goal,
        "status": "historical",
        "started_at": started_at,
        "result": Value::Null,
        "profile_name": profile_name,
        "batch": batch,
    })
}

fn session_not_found(session_id: &str) -> Response {
    not_found(format!("Session '{session_id}' not found"))
}

fn worker_not_found(worker_id: &str) -> Response {
    not_found(format!("unknown worker: {worker_id}"))
}

fn session_dirs(state: &GroupState, session_id: &str) -> Vec<PathBuf> {
    iter_queen_session_dirs(state.home(), session_id)
}

fn resolve_worker_dir(
    state: &GroupState,
    session_dirs: &[PathBuf],
    worker_id: &str,
) -> Option<PathBuf> {
    if !validate_worker_id(worker_id) {
        return None;
    }
    // Current layout: <colony>/workers/<worker_id>/.
    for directory in session_dirs {
        if let Some(colony_id) = colony_id_for_session_dir(directory) {
            let candidate = state.home().colony_workers_dir(&colony_id).join(worker_id);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    // Legacy layout: <session dir>/workers/<worker_id>/.
    for directory in session_dirs {
        let candidate = directory.join("workers").join(worker_id);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn mtime_seconds(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as f64 / 1_000_000_000.0)
        .unwrap_or(0.0)
}

/// `_extract_historical_task`: the first non-greeting user message (≤5 parts).
fn extract_historical_task(worker_dir: &Path) -> String {
    let parts_dir = worker_dir.join("conversations").join("parts");
    if !parts_dir.exists() {
        return String::new();
    }
    for index in 0..5 {
        let path = parts_dir.join(format!("{index:010}.json"));
        if !path.exists() {
            break;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if data.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(content) = data.get("content").and_then(Value::as_str) else {
            continue;
        };
        let text = content.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("hello") {
            continue;
        }
        return text.chars().take(400).collect();
    }
    String::new()
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// `_read_worker_from_disk`.
fn read_worker(state: &GroupState, worker_id: &str, worker_dir: &Path) -> Value {
    let meta = read_json(&worker_dir.join("meta.json"))
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let result = read_json(&worker_dir.join("result.json")).unwrap_or(Value::Null);

    let task = meta
        .get("task")
        .filter(|value| crate::util::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::String(extract_historical_task(worker_dir)));
    let goal = meta
        .get("goal")
        .filter(|value| crate::util::truthy(value))
        .cloned()
        .unwrap_or(Value::Null);
    let started_at = meta
        .get("spawned_at")
        .filter(|value| crate::util::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::from(mtime_seconds(worker_dir)));

    let tasks: Vec<Value> = TaskStore::from_home(state.home())
        .list_tasks(worker_id, false)
        .iter()
        .map(|record| serde_json::to_value(record).unwrap_or(Value::Null))
        .collect();

    json!({
        "worker_id": worker_id,
        "task": task,
        "goal": goal,
        "status": "historical",
        "started_at": started_at,
        "result": result,
        "profile_name": meta.get("profile_name").filter(|value| crate::util::truthy(value)).cloned().unwrap_or_else(|| Value::String(String::new())),
        "batch": {
            "batch_id": meta.get("batch_id").filter(|value| crate::util::truthy(value)).cloned().unwrap_or_else(|| Value::String(String::new())),
            "batch_index": meta.get("batch_index").filter(|value| crate::util::truthy(value)).cloned().unwrap_or(Value::from(0)),
            "batch_size": meta.get("batch_size").filter(|value| crate::util::truthy(value)).cloned().unwrap_or(Value::from(0)),
            "worker_seq": meta.get("worker_seq").filter(|value| crate::util::truthy(value)).cloned().unwrap_or(Value::from(0)),
        },
        "tasks": tasks,
    })
}

async fn get_worker(
    State(state): State<GroupState>,
    AxumPath((session_id, worker_id)): AxumPath<(String, String)>,
) -> Response {
    if !validate_path_segment(&session_id) {
        return session_not_found(&session_id);
    }
    let directories = session_dirs(&state, &session_id);
    if directories.is_empty() {
        return session_not_found(&session_id);
    }
    let Some(worker_dir) = resolve_worker_dir(&state, &directories, &worker_id) else {
        return worker_not_found(&worker_id);
    };
    ok(json!({ "worker": read_worker(&state, &worker_id, &worker_dir) }))
}

/// Truncate by characters (`text[:limit] + "…[truncated]"`).
fn clip_content(content: &str) -> String {
    if content.chars().count() <= CONVERSATION_CONTENT_CAP {
        return content.to_string();
    }
    let head: String = content.chars().take(CONVERSATION_CONTENT_CAP).collect();
    format!("{head}\n…[truncated]")
}

fn read_conversation(worker_dir: &Path) -> Value {
    let parts_dir = worker_dir.join("conversations").join("parts");
    if !parts_dir.is_dir() {
        return json!({ "messages": [], "total": 0, "truncated": false });
    }
    let Ok(entries) = fs::read_dir(&parts_dir) else {
        return json!({ "messages": [], "total": 0, "truncated": false });
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .map(|entry| entry.path())
        .collect();
    files.sort();
    let total = files.len();
    let truncated = total > CONVERSATION_MAX_PARTS;

    let mut messages: Vec<Value> = Vec::new();
    for path in files.iter().take(CONVERSATION_MAX_PARTS) {
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(object) = data.as_object() else {
            continue;
        };
        let content = match object.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => serde_json::to_string(other).unwrap_or_default(),
        };
        let mut message = Map::new();
        message.insert(
            "seq".into(),
            object.get("seq").cloned().unwrap_or(Value::from(0)),
        );
        message.insert(
            "role".into(),
            Value::String(
                object
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        message.insert("content".into(), Value::String(clip_content(&content)));
        if let Some(Value::Array(calls)) = object.get("tool_calls")
            && !calls.is_empty()
        {
            let mapped: Vec<Value> = calls
                .iter()
                .filter_map(|call| {
                    let call = call.as_object()?;
                    let function = call.get("function").and_then(Value::as_object);
                    Some(json!({
                        "name": function.and_then(|function| function.get("name")).and_then(Value::as_str).unwrap_or(""),
                        "arguments": function.and_then(|function| function.get("arguments")).and_then(Value::as_str).unwrap_or(""),
                    }))
                })
                .collect();
            message.insert("tool_calls".into(), Value::Array(mapped));
        }
        if let Some(tool_use_id) = object.get("tool_use_id")
            && crate::util::truthy(tool_use_id)
        {
            message.insert("tool_use_id".into(), tool_use_id.clone());
        }
        messages.push(Value::Object(message));
    }

    json!({
        "messages": messages,
        "total": total,
        "truncated": truncated,
    })
}

async fn get_worker_conversation(
    State(state): State<GroupState>,
    AxumPath((session_id, worker_id)): AxumPath<(String, String)>,
) -> Response {
    if !validate_path_segment(&session_id) {
        return session_not_found(&session_id);
    }
    let directories = session_dirs(&state, &session_id);
    if directories.is_empty() {
        return session_not_found(&session_id);
    }
    let Some(worker_dir) = resolve_worker_dir(&state, &directories, &worker_id) else {
        return worker_not_found(&worker_id);
    };
    let mut result = read_conversation(&worker_dir);
    if let Some(object) = result.as_object_mut() {
        object.insert("worker_id".into(), Value::String(worker_id));
    }
    ok(result)
}
