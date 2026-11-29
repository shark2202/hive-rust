//! Task-list snapshot and archive routes (`/api/sessions/{id}/tasks*`).
//!
//! Trace: SRV-06. Upstream: `framework/server/routes_tasks.py`;
//! reference `go_hive/go-hive/internal/server/routes_tasks.go`.
//! Contract: `contracts/openapi.json` `/api/sessions/{session_id}/tasks`,
//! `/tasks/unarchive`, `/tasks/clear-completed`.
//!
//! The store is `HIVE_HOME`'s per-session `tasks.json` via [`hive_tasks`].
//! Event emission (`task_updated` SSE) belongs to the runtime bus, which this
//! crate does not own; the persisted state and the response are unchanged
//! (the bus is a side channel).

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::{Map, Value, json};

use hive_tasks::TaskStore;

use crate::GroupState;
use crate::util::{
    bad_request, internal_with, json, ok, parse_json_or_empty, validate_path_segment,
};

/// Register the task group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/sessions/{session_id}/tasks", get(get_task_list))
        .route(
            "/api/sessions/{session_id}/tasks/unarchive",
            post(unarchive_task_list),
        )
        .route(
            "/api/sessions/{session_id}/tasks/clear-completed",
            post(clear_completed_tasks),
        )
}

fn store(state: &GroupState) -> TaskStore {
    TaskStore::from_home(state.home())
}

/// Record serialization matches `tasks/events.py::_serialize_record` exactly:
/// the struct's field order is the wire order.
pub(crate) fn serialize_record(record: &hive_tasks::TaskRecord) -> Value {
    serde_json::to_value(record).unwrap_or(Value::Null)
}

fn session_or_error(session_id: &str) -> Result<(), Response> {
    if session_id.is_empty() {
        return Err(bad_request("session_id required"));
    }
    // Parity-exempt: upstream passes the match value straight to the store;
    // this port refuses separators/traversal before any filesystem join
    // (R-016). The client message is the shared 400 shape.
    if !validate_path_segment(session_id) {
        return Err(bad_request("Invalid session_id"));
    }
    Ok(())
}

async fn get_task_list(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(response) = session_or_error(&session_id) {
        return response;
    }
    let store = store(&state);
    if !store.list_exists(&session_id) {
        // Upstream keeps a three-key 404 body, not the bare error envelope.
        return json(
            axum::http::StatusCode::NOT_FOUND,
            json!({
                "error": format!("Task list for session '{session_id}' not found"),
                "session_id": session_id,
                "tasks": [],
            }),
        );
    }

    // Sweep stale in_progress → abandoned before serializing. Upstream also
    // emits task_updated for each flip; without the bus the sweep itself is
    // still persisted and observable in this response.
    if let Ok(_swept) = store.sweep_idle_tasks(&session_id) {
        // Events intentionally not published (no event bus in this crate).
    }

    let meta = store.get_meta(&session_id);
    let role = meta
        .as_ref()
        .map(|meta| meta.role.clone())
        .unwrap_or_else(|| "session".to_string());
    let meta_value = meta
        .as_ref()
        .map(|meta| serde_json::to_value(meta).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    let tasks: Vec<Value> = store
        .list_tasks(&session_id, false)
        .iter()
        .map(serialize_record)
        .collect();

    ok(json!({
        "session_id": session_id,
        "role": role,
        "meta": meta_value,
        "tasks": tasks,
    }))
}

/// Best-effort body: empty or malformed is `{}` (upstream `_read_json_body`).
fn best_effort_object(body: &Bytes) -> Map<String, Value> {
    if body.is_empty() {
        return Map::new();
    }
    match parse_json_or_empty(body) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

async fn unarchive_task_list(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = session_or_error(&session_id) {
        return response;
    }
    let body = best_effort_object(&body);
    let task_ids = body.get("task_ids");
    let ids: Option<Vec<i64>> = match task_ids {
        Some(Value::Array(items)) if items.iter().all(Value::is_i64) => {
            Some(items.iter().filter_map(Value::as_i64).collect())
        }
        _ => None,
    };
    let Some(ids) = ids else {
        return json(
            axum::http::StatusCode::BAD_REQUEST,
            json!({
                "error": "task_ids must be a list of integers",
                "session_id": session_id,
            }),
        );
    };

    match store(&state).unarchive_tasks(&session_id, &ids) {
        Ok(restored) => ok(json!({ "session_id": session_id, "restored": restored })),
        Err(_) => internal_with("Internal server error"),
    }
}

async fn clear_completed_tasks(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(response) = session_or_error(&session_id) {
        return response;
    }
    match store(&state).archive_completed_tasks(&session_id) {
        Ok(archived) => {
            let ids: Vec<i64> = archived.iter().map(|record| record.id).collect();
            ok(json!({ "session_id": session_id, "archived": ids }))
        }
        Err(_) => internal_with("Internal server error"),
    }
}
