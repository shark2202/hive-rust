//! Session listing, detail, create, delete, snapshot, stats and reveal.
//!
//! Trace: SRV-03. Parity: `framework/server/routes_sessions.py` —
//! `handle_list_live_sessions`, `handle_session_history`,
//! `handle_get_live_session`, `handle_stop_session`,
//! `handle_get_session_snapshot`, `handle_session_stats`,
//! `handle_create_session`, `handle_reveal_session_folder`;
//! `session_manager.py` cold helpers; reference
//! `go_hive/go-hive/internal/server/routes_sessions.go`,
//! `routes_session_history.go`, `routes_session_detail.go`,
//! `routes_session_live.go`.

use std::collections::BTreeMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::paths;
use crate::state::{CreateSessionRequest, GroupState, LiveSession, SessionRuntime};
use crate::util;
use crate::util::{now_secs, round1, truthy};

const QUEEN_PHASES: [&str; 2] = ["colony", "independent"];

fn session_not_found(session_id: &str) -> crate::routes::ApiError {
    crate::routes::ApiError::not_found(format!("Session '{session_id}' not found"))
}

/// `routes_sessions.py::_session_to_live_dict` (`round1` uptime).
pub fn live_dict(session: &LiveSession) -> Value {
    let has_worker = session.colony_id.is_some();
    let queen_phase = match &session.queen_phase {
        Some(phase) => phase.clone(),
        None if has_worker => "staging".to_string(),
        None => "planning".to_string(),
    };
    let queen_supports_images = session.queen_supports_images.unwrap_or(true);
    let uptime = round1(now_secs() - session.loaded_at);
    json!({
        "session_id": session.id,
        "colony_id": session.colony_id,
        "has_worker": has_worker,
        "agent_path": session.worker_path.clone().unwrap_or_default(),
        "description": "",
        "goal": "",
        "node_count": 0,
        "loaded_at": session.loaded_at,
        "uptime_seconds": uptime,
        "queen_phase": queen_phase,
        "queen_supports_images": queen_supports_images,
        "queen_id": session.queen_id,
        "queen_name": session.queen_name,
        "colony_spawned": session.colony_spawned,
        "spawned_colony_id": session.spawned_colony_id,
    })
}

/// `GET /api/sessions`.
///
/// With no live runtime wired there are no live sessions, so the truthful
/// answer is an empty list (not an error).
pub async fn list(State(state): State<GroupState>) -> Json<Value> {
    let sessions: Vec<Value> = state
        .live
        .as_ref()
        .map(|runtime| runtime.list().iter().map(live_dict).collect())
        .unwrap_or_default();
    Json(json!({ "sessions": sessions }))
}

#[derive(Serialize)]
pub struct SessionsBody {
    sessions: Vec<hive_session::ColdSession>,
}

/// `GET /api/sessions/history` — every queen DM session on disk, newest
/// first, with live sessions overlaid.
pub async fn history(
    State(state): State<GroupState>,
) -> Result<Json<SessionsBody>, crate::routes::ApiError> {
    let mut sessions = hive_session::list_cold_sessions(&state.home.queens_dir());
    if let Some(runtime) = &state.live {
        let live = runtime.list();
        let index: BTreeMap<&str, &LiveSession> = live
            .iter()
            .map(|session| (session.id.as_str(), session))
            .collect();
        for entry in &mut sessions {
            let Some(session) = index.get(entry.session_id.as_str()) else {
                continue;
            };
            entry.cold = false;
            entry.live = true;
            if !truthy(&entry.agent_name)
                && let Some(colony_id) = &session.colony_id
            {
                entry.agent_name = Value::String(colony_id.clone());
            }
            if !truthy(&entry.agent_path)
                && let Some(worker_path) = &session.worker_path
            {
                entry.agent_path = Value::String(worker_path.clone());
            }
        }
    }
    Ok(Json(SessionsBody { sessions }))
}

/// `GET /api/sessions/{session_id}` — live detail, 202 while loading, or the
/// cold disk projection after a restart.
pub async fn detail(
    State(state): State<GroupState>,
    axum::extract::Path(session_id): axum::extract::Path<String>,
) -> Result<Response, crate::routes::ApiError> {
    if let Some(runtime) = &state.live {
        if let Some(session) = runtime.get(&session_id) {
            let mut body = live_dict(&session);
            // Triggers are part of the runtime seam; without one the session
            // exposes no entry points (upstream's empty case).
            body["entry_points"] = json!([]);
            return Ok(Json(body).into_response());
        }
        if runtime.is_loading(&session_id) {
            return Ok((
                StatusCode::ACCEPTED,
                Json(json!({"session_id": session_id, "loading": true})),
            )
                .into_response());
        }
    }
    if let Some(cold) = paths::cold_session_info(&state.home, &session_id) {
        return Ok(Json(cold).into_response());
    }
    Err(session_not_found(&session_id))
}

/// `DELETE /api/sessions/{session_id}` — stop a live session.
pub async fn stop(
    State(state): State<GroupState>,
    axum::extract::Path(session_id): axum::extract::Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    let stopped = state
        .live
        .as_ref()
        .is_some_and(|runtime| runtime.stop(&session_id));
    if !stopped {
        return Err(session_not_found(&session_id));
    }
    Ok(Json(json!({"session_id": session_id, "stopped": true})))
}

/// `GET /api/sessions/{session_id}/snapshot`.
pub async fn snapshot(
    State(state): State<GroupState>,
    axum::extract::Path(session_id): axum::extract::Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    let snapshot = state
        .live
        .as_ref()
        .and_then(|runtime| runtime.snapshot(&session_id));
    let Some(snapshot) = snapshot else {
        return Err(crate::routes::ApiError::not_found("session not found"));
    };
    let body = serde_json::to_value(&snapshot).map_err(|_| crate::routes::ApiError::internal())?;
    Ok(Json(body))
}

/// `GET /api/sessions/{session_id}/stats`.
pub async fn stats(
    State(state): State<GroupState>,
    axum::extract::Path(session_id): axum::extract::Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    let Some(session) = state
        .live
        .as_ref()
        .and_then(|runtime| runtime.get(&session_id))
    else {
        return Err(session_not_found(&session_id));
    };
    Ok(Json(session.colony_stats.unwrap_or_else(|| json!({}))))
}

fn string_field(body: &Map<String, Value>, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

fn phase_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        other => other.to_string(),
    }
}

/// `POST /api/sessions` — validate the body, then hand off to the runtime.
///
/// Without a [`SessionRuntime`] the route answers `501` rather than
/// fabricating a session that no queen backs (R-021).
pub async fn create(
    State(state): State<GroupState>,
    body: Bytes,
) -> Result<Response, crate::routes::ApiError> {
    let value = if body.is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_slice::<Value>(&body)
            .map_err(|_| crate::routes::ApiError::bad_request("Invalid JSON body"))?
    };
    let Value::Object(body) = value else {
        return Err(crate::routes::ApiError::bad_request(
            "Request body must be a JSON object",
        ));
    };

    let phase = match body.get("initial_phase") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => CreateSessionRequest::normalize_phase(Some(raw)),
        Some(other) => {
            let raw = phase_text(other);
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("Invalid initial_phase '{raw}'"),
                    "valid": QUEEN_PHASES,
                })),
            )
                .into_response());
        }
    };
    if let Some(phase) = &phase
        && !QUEEN_PHASES.contains(&phase.as_str())
    {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("Invalid initial_phase '{phase}'"),
                "valid": QUEEN_PHASES,
            })),
        )
            .into_response());
    }

    let request = CreateSessionRequest {
        colony_id: string_field(&body, "colony_id"),
        session_id: string_field(&body, "session_id"),
        model: string_field(&body, "model"),
        initial_prompt: string_field(&body, "initial_prompt"),
        queen_resume_from: string_field(&body, "queen_resume_from"),
        queen_name: string_field(&body, "queen_name"),
        initial_phase: phase,
        source_session_id: string_field(&body, "source_session_id"),
    };
    let Some(runtime) = &state.live else {
        return Err(crate::routes::ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "session creation is not available",
        ));
    };
    let session = runtime.create(request).await?;
    Ok((StatusCode::CREATED, Json(live_dict(&session))).into_response())
}

fn live_row(runtime: &dyn SessionRuntime, session: &LiveSession) -> Value {
    let snapshot = runtime
        .snapshot(&session.id)
        .and_then(|snapshot| serde_json::to_value(&snapshot).ok())
        .unwrap_or(Value::Null);
    let tools = snapshot
        .get("current_tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let primary_tool = tools
        .first()
        .and_then(|tool| tool.get("name"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "session_id": session.id,
        "colony_id": session.colony_id,
        "queen_id": session.queen_id,
        "queen_name": session.queen_name,
        "phase": session.queen_phase,
        "is_executing": snapshot.get("is_executing").and_then(Value::as_bool).unwrap_or(false),
        "awaiting_input": snapshot.get("awaiting_input").and_then(Value::as_bool).unwrap_or(false),
        "interrupted": snapshot.get("interrupted").and_then(Value::as_bool).unwrap_or(false),
        "interrupt_cause": snapshot.get("interrupt_cause").cloned().unwrap_or(Value::Null),
        "queen_busy_reason": snapshot.get("queen_busy_reason").cloned().unwrap_or(Value::Null),
        "park_reason": snapshot.get("park_reason").cloned().unwrap_or(Value::Null),
        "current_tool_name": primary_tool,
        "current_tool_count": tools.len(),
        // The runtime seam does not expose colony worker state yet.
        "active_worker_count": 0,
        "last_event_at": snapshot.get("last_event_at").cloned().unwrap_or(Value::Null),
        "snapshot_seq": snapshot.get("snapshot_seq").cloned().unwrap_or_else(|| Value::from(0)),
    })
}

/// `GET /api/sessions/live` — coalesced per-session snapshot SSE feed.
pub async fn live_stream(State(state): State<GroupState>) -> Response {
    let Some(runtime) = state.live.clone() else {
        return crate::routes::ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "live session stream is not available",
        )
        .into_response();
    };
    let rows = move || {
        let mut rows: Vec<Value> = runtime
            .list()
            .iter()
            .map(|session| live_row(runtime.as_ref(), session))
            .collect();
        rows.sort_by(|left, right| {
            left.get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(
                    right
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
        });
        (rows, runtime.network_state())
    };
    hive_server::sse::sse_response(crate::sse::live_session_stream(
        rows,
        state.poll_interval,
        state.heartbeat,
    ))
}

/// `POST /api/sessions/{session_id}/reveal`.
pub async fn reveal(
    State(state): State<GroupState>,
    axum::extract::Path(session_id): axum::extract::Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    if !paths::valid_session_segment(&session_id) {
        return Err(crate::routes::ApiError::bad_request("Invalid session id"));
    }
    let live = state
        .live
        .as_ref()
        .and_then(|runtime| runtime.get(&session_id));
    let folder = if let Some(session) = live {
        let storage_id = session
            .queen_resume_from
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| session.id.clone());
        if !paths::valid_session_segment(&storage_id) {
            return Err(crate::routes::ApiError::bad_request("Invalid session id"));
        }
        let queen_name = session
            .queen_name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "default".to_string());
        state.home.queen_session_dir(&queen_name, &storage_id)
    } else {
        paths::find_queen_session_dir(&state.home, &session_id)
            .map_err(|_| crate::routes::ApiError::bad_request("Invalid session id"))?
    };
    std::fs::create_dir_all(&folder).map_err(|_| crate::routes::ApiError::internal())?;
    state.reveal.reveal(&folder).map_err(|err| {
        crate::routes::ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
    })?;
    Ok(Json(json!({"path": folder})))
}

/// `DELETE /api/sessions/history/{session_id}` — stop and remove a session.
pub async fn delete_history(
    State(state): State<GroupState>,
    axum::extract::Path(session_id): axum::extract::Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    if !paths::valid_session_segment(&session_id) {
        return Err(crate::routes::ApiError::bad_request("Invalid session id"));
    }
    if let Some(runtime) = &state.live
        && runtime.get(&session_id).is_some()
    {
        let _ = runtime.stop(&session_id);
    }
    let queen_dir = paths::find_queen_session_dir(&state.home, &session_id)
        .map_err(|_| crate::routes::ApiError::bad_request("Invalid session id"))?;
    match std::fs::symlink_metadata(&queen_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(crate::routes::ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete session: Cannot call rmtree on a symbolic link",
            ));
        }
        Ok(metadata) if metadata.is_dir() => {
            std::fs::remove_dir_all(&queen_dir).map_err(|err| {
                crate::routes::ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to delete session: {err}"),
                )
            })?;
        }
        _ => {}
    }
    Ok(Json(json!({"deleted": session_id})))
}

/// Read and trim a query parameter for the events history route.
pub fn uri_query_int(uri: &Uri, name: &str, default: Option<i64>) -> Option<i64> {
    util::query_int(uri.query(), name, default)
}

/// `DELETE /api/sessions/{first}/{second}` compatibility alias.
///
/// Parity: Go `routes_sessions.go` folds `DELETE /api/sessions/history/{id}`
/// into this generic pattern because `http.ServeMux` cannot register both it
/// and `/session/{id}/colony`. Axum can express both, so the static routes
/// take precedence; this alias still dispatches the two legacy shapes (and
/// answers 404 for every other pair, as the Go alias does for non-history).
pub async fn delete_alias(
    State(state): State<GroupState>,
    axum::extract::Path((first, second)): axum::extract::Path<(String, String)>,
) -> Response {
    if first == "history" {
        return delete_history(State(state), axum::extract::Path(second))
            .await
            .into_response();
    }
    if second == "colony" {
        return crate::routes::stubs::unload_colony(State(state), axum::extract::Path(first)).await;
    }
    crate::routes::ApiError::not_found("Not Found").into_response()
}
