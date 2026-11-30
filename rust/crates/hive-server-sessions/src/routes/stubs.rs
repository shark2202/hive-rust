//! Chat, execution-control, colony and trigger routes.
//!
//! Trace: SRV-03/SRV-08. Parity: `framework/server/routes_execution.py` —
//! `handle_chat`, `handle_queen_context`, `handle_record_user_message`,
//! `handle_cancel_queen`, `handle_session_presence`,
//! `handle_mark_colony_spawned`; `routes_sessions.py` — colony load/unload,
//! triggers, `handle_session_live_tools`; reference
//! `go_hive/go-hive/internal/server/chat_routes.go`,
//! `routes_session_detail.go`, `routes_session_triggers.go`.
//!
//! Operations that need the running queen/colony runtime are registered but
//! answer `501` with the upstream envelope instead of pretending a turn ran
//! (R-021). The deterministic parts (body validation, 404/409 locks, disk
//! transcript writes) are implemented.

use std::io::Write;
use std::path::Path as FsPath;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use hive_eventbus::{AgentEvent, EventType};
use serde_json::{Map, Value, json};

use crate::paths;
use crate::state::{GroupState, LiveSession};

fn not_implemented(message: impl Into<String>) -> crate::routes::ApiError {
    crate::routes::ApiError::new(StatusCode::NOT_IMPLEMENTED, message)
}

fn session_not_found(session_id: &str) -> crate::routes::ApiError {
    crate::routes::ApiError::not_found(format!("Session '{session_id}' not found"))
}

pub(crate) fn live_session(
    state: &GroupState,
    session_id: &str,
) -> Result<LiveSession, crate::routes::ApiError> {
    state
        .live
        .as_ref()
        .and_then(|runtime| runtime.get(session_id))
        .ok_or_else(|| session_not_found(session_id))
}

fn parse_json_object(body: &Bytes) -> Result<Map<String, Value>, crate::routes::ApiError> {
    let value = if body.is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_slice::<Value>(body).map_err(|_| crate::routes::ApiError::internal())?
    };
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(crate::routes::ApiError::internal()),
    }
}

/// `POST /api/sessions/{session_id}/chat`.
pub async fn chat(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    let session = match live_session(&state, &session_id) {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    if session.colony_spawned {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "session_locked",
                "reason": "colony_spawned",
                "spawned_colony_id": session.spawned_colony_id,
                "message": "This session is locked because a colony has been spawned \
                            from it. Compact and start a new session with the same queen \
                            to continue.",
            })),
        )
            .into_response();
    }
    if let Some(superseded_by) = &session.superseded_by {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "session_locked",
                "reason": "superseded",
                "superseded_by": superseded_by,
                "message": "This session has been forked into a fresh one. Continue in \
                            the successor session.",
            })),
        )
            .into_response();
    }

    let object = match parse_json_object(&body) {
        Ok(object) => object,
        Err(error) => return error.into_response(),
    };
    let message = object.get("message").and_then(Value::as_str).unwrap_or("");
    let has_images = object
        .get("images")
        .and_then(Value::as_array)
        .is_some_and(|images| !images.is_empty());
    if message.is_empty() && !has_images {
        return crate::routes::ApiError::bad_request("message is required").into_response();
    }

    let images = object
        .get("images")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(runtime) = state.live.as_ref() else {
        return crate::routes::ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "No LLM configured for this session",
        )
        .into_response();
    };
    match runtime.chat(&session_id, message, &images).await {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({"status": status, "delivered": true})),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

/// `POST /api/sessions/{session_id}/queen-context`.
pub async fn queen_context(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = live_session(&state, &session_id) {
        return error.into_response();
    }
    let object = match parse_json_object(&body) {
        Ok(object) => object,
        Err(error) => return error.into_response(),
    };
    let message = object.get("message").cloned().unwrap_or(Value::Null);
    if !crate::util::truthy(&message) {
        return crate::routes::ApiError::bad_request("message is required").into_response();
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "Queen not available"})),
    )
        .into_response()
}

fn conversation_next_seq(conversations: &FsPath, cursor: &Map<String, Value>) -> i64 {
    if let Some(seq) = cursor.get("next_seq").and_then(Value::as_i64) {
        return seq;
    }
    let mut max_seq: i64 = -1;
    if let Ok(entries) = std::fs::read_dir(conversations.join("parts")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(seq) = hive_session::conversation::parse_part_seq(&name) {
                max_seq = max_seq.max(seq);
            }
        }
    }
    max_seq + 1
}

fn append_event(path: &FsPath, event: &AgentEvent) -> std::io::Result<()> {
    let value = Value::Object(event.to_dict());
    let mut data = serde_json::to_vec(&value).map_err(std::io::Error::other)?;
    data.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(&data)?;
    file.flush()
}

/// `POST /api/sessions/{session_id}/record-message`.
///
/// Disk-only: appends the user part, advances the cursor and writes the UI
/// event, without booting the queen.
pub async fn record_message(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    let object = match parse_json_object(&body) {
        Ok(object) => object,
        Err(error) => return error.into_response(),
    };
    let message = object.get("message").cloned().unwrap_or(Value::Null);
    if !crate::util::truthy(&message) {
        return crate::routes::ApiError::bad_request("message is required").into_response();
    }

    let Ok(session_dir) = paths::find_queen_session_dir(&state.home, &session_id) else {
        return crate::routes::ApiError::not_found("session not found").into_response();
    };
    if !session_dir.exists() {
        return crate::routes::ApiError::not_found("session not found").into_response();
    }
    let conversations = session_dir.join("conversations");
    if std::fs::create_dir_all(&conversations).is_err() {
        return crate::routes::ApiError::internal().into_response();
    }
    let cursor = std::fs::read(conversations.join("cursor.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let next_seq = conversation_next_seq(&conversations, &cursor);

    let part = json!({
        "seq": next_seq,
        "role": "user",
        "content": message.clone(),
        "is_client_input": true,
    });
    let store = hive_session::ConversationStore::new(&conversations);
    if store.add_part(next_seq, &part).is_err() {
        return crate::routes::ApiError::internal().into_response();
    }

    let mut cursor = cursor;
    cursor.insert("next_seq".to_string(), Value::from(next_seq + 1));
    cursor.insert("pending_input".to_string(), Value::Null);
    let cursor_bytes = match serde_json::to_vec(&Value::Object(cursor)) {
        Ok(bytes) => bytes,
        Err(_) => return crate::routes::ApiError::internal().into_response(),
    };
    if hive_foundation::atomicfs::write_file(
        &conversations.join("cursor.json"),
        &cursor_bytes,
        Some(0o600),
    )
    .is_err()
    {
        return crate::routes::ApiError::internal().into_response();
    }

    let events_path = session_dir.join("events.jsonl");
    let max_seq = std::fs::read_to_string(&events_path)
        .map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter_map(|value| value.get("seq").and_then(Value::as_i64))
                .max()
                .unwrap_or(-1)
        })
        .unwrap_or(-1);
    let mut event = AgentEvent::new(EventType::ClientInputReceived, "queen");
    event.node_id = Some("queen".to_string());
    event.execution_id = Some(session_id.clone());
    event.data.insert("content".to_string(), message);
    event.data.insert("image_count".to_string(), Value::from(0));
    event.seq = max_seq + 1;
    if append_event(&events_path, &event).is_err() {
        return crate::routes::ApiError::internal().into_response();
    }

    Json(json!({"status": "recorded", "seq": next_seq})).into_response()
}

/// `POST /api/sessions/{session_id}/cancel-queen`.
pub async fn cancel_queen(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(error) = live_session(&state, &session_id) {
        return error.into_response();
    }
    not_implemented("queen cancellation is not available").into_response()
}

/// `POST /api/sessions/{session_id}/presence`.
pub async fn presence(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    live_session(&state, &session_id)?;
    Ok(Json(json!({"ok": true, "resumed": false})))
}

/// `POST /api/sessions/{session_id}/mark-colony-spawned`.
pub async fn mark_colony_spawned(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    let session = match live_session(&state, &session_id) {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    let object = match parse_json_object(&body) {
        Ok(object) => object,
        Err(error) => return error.into_response(),
    };
    let colony_id = object
        .get("colony_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let Some(colony_id) = colony_id else {
        return crate::routes::ApiError::bad_request("colony_id is required").into_response();
    };

    if let Some(queen_dir) = &session.queen_dir {
        let meta_path = queen_dir.join("meta.json");
        let mut meta: Map<String, Value> = std::fs::read(&meta_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        meta.insert("colony_spawned".to_string(), Value::Bool(true));
        meta.insert(
            "spawned_colony_id".to_string(),
            Value::String(colony_id.clone()),
        );
        meta.insert(
            "spawned_colony_at".to_string(),
            Value::String(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false)),
        );
        let bytes = match serde_json::to_vec(&Value::Object(meta)) {
            Ok(bytes) => bytes,
            Err(_) => return crate::routes::ApiError::internal().into_response(),
        };
        if let Err(err) = hive_foundation::atomicfs::write_file(&meta_path, &bytes, Some(0o644)) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("failed to persist: {err}")})),
            )
                .into_response();
        }
    }

    Json(json!({
        "session_id": session_id,
        "colony_spawned": true,
        "spawned_colony_id": colony_id,
    }))
    .into_response()
}

/// `POST /api/sessions/{session_id}/compact-and-fork`.
pub async fn compact_and_fork() -> crate::routes::ApiError {
    not_implemented("compact-and-fork is not available")
}

/// `POST /api/sessions/{session_id}/colony`.
pub async fn load_colony() -> crate::routes::ApiError {
    not_implemented("colony load is not available")
}

/// `DELETE /api/sessions/{session_id}/colony`.
pub async fn unload_colony(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Response {
    let session = match live_session(&state, &session_id) {
        Ok(session) => session,
        Err(error) => return error.into_response(),
    };
    if session.colony_id.is_none() {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "No colony loaded in this session"})),
        )
            .into_response();
    }
    not_implemented("colony unload is not available").into_response()
}

/// `POST /api/sessions/{session_id}/dismiss-colony-pivot`.
pub async fn dismiss_colony_pivot() -> crate::routes::ApiError {
    not_implemented("dismiss-colony-pivot is not available")
}

/// `POST /api/sessions/{session_id}/colony/resolve_missed`.
pub async fn resolve_missed() -> crate::routes::ApiError {
    not_implemented("resolve_missed is not available")
}

/// `GET /api/sessions/{session_id}/triggers`.
pub async fn list_triggers(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    live_session(&state, &session_id)?;
    Ok(Json(json!({"triggers": []})))
}

/// `POST /api/sessions/{session_id}/triggers`.
pub async fn create_trigger() -> crate::routes::ApiError {
    not_implemented("trigger creation is not available")
}

/// `PATCH /api/sessions/{session_id}/triggers/{trigger_id}`.
pub async fn update_trigger(
    Path((_session_id, _trigger_id)): Path<(String, String)>,
) -> crate::routes::ApiError {
    not_implemented("trigger update is not available")
}

/// `POST /api/sessions/{session_id}/triggers/{trigger_id}/run`.
pub async fn run_trigger(
    Path((_session_id, _trigger_id)): Path<(String, String)>,
) -> crate::routes::ApiError {
    not_implemented("trigger run is not available")
}

/// `POST /api/sessions/{session_id}/triggers/{trigger_id}/activate`.
pub async fn activate_trigger(
    Path((_session_id, _trigger_id)): Path<(String, String)>,
) -> crate::routes::ApiError {
    not_implemented("trigger activation is not available")
}

/// `POST /api/sessions/{session_id}/triggers/{trigger_id}/deactivate`.
pub async fn deactivate_trigger(
    Path((_session_id, _trigger_id)): Path<(String, String)>,
) -> crate::routes::ApiError {
    not_implemented("trigger deactivation is not available")
}

/// `GET /api/sessions/{session_id}/live_tools`.
pub async fn live_tools(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Response {
    match live_session(&state, &session_id) {
        Ok(_) => not_implemented("live tool listing is not available").into_response(),
        Err(error) => error.into_response(),
    }
}
