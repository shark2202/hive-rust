//! Session fork and title routes.
//!
//! Trace: SRV-03. Parity: `framework/server/routes_sessions.py` —
//! `handle_fork_session`, `handle_set_session_title`; reference
//! `go_hive/go-hive/internal/server/routes_session_fork.go`,
//! `routes_session_history.go::handleSetSessionTitle`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::fork::{ForkError, fork_session_dir};
use crate::paths;
use crate::state::GroupState;
use crate::title;

/// `POST /api/sessions/{session_id}/fork`.
pub async fn fork_session(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Result<Response, crate::routes::ApiError> {
    let Some(source) = paths::queen_dm_session_dir(&state.home, &session_id) else {
        return Err(crate::routes::ApiError::not_found(
            "No such queen conversation",
        ));
    };

    let before_input_at = if body.is_empty() {
        None
    } else {
        let value = serde_json::from_slice::<Value>(&body)
            .map_err(|_| crate::routes::ApiError::bad_request("Invalid JSON body"))?;
        let object = value.as_object().cloned().unwrap_or_default();
        match object.get("before_input_at") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => {
                return Err(crate::routes::ApiError::bad_request(
                    "before_input_at must be a timestamp string",
                ));
            }
        }
    };

    let new_session_id = state.store.generate_id(chrono::Local::now());
    let destination = fork_session_dir(&source, &new_session_id, before_input_at.as_deref())
        .map_err(|err| match err {
            ForkError::Io(_) => crate::routes::ApiError::internal(),
            other => crate::routes::ApiError::bad_request(other.to_string()),
        })?;
    let queen_id = destination
        .parent()
        .and_then(std::path::Path::parent)
        .and_then(std::path::Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "session_id": new_session_id,
            "queen_id": queen_id,
        })),
    )
        .into_response())
}

/// `PATCH /api/sessions/{session_id}/title`.
pub async fn set_title(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, crate::routes::ApiError> {
    let Some(session_dir) = paths::queen_dm_session_dir(&state.home, &session_id) else {
        return Err(crate::routes::ApiError::not_found(
            "No such queen conversation",
        ));
    };
    let value = serde_json::from_slice::<Value>(&body)
        .map_err(|_| crate::routes::ApiError::bad_request("Invalid JSON body"))?;
    let Value::Object(object) = value else {
        return Err(crate::routes::ApiError::bad_request(
            "title must be a string",
        ));
    };
    let Some(Value::String(title)) = object.get("title") else {
        return Err(crate::routes::ApiError::bad_request(
            "title must be a string",
        ));
    };
    let stored = title::write_title(&session_dir, title, "user")
        .map_err(|_| crate::routes::ApiError::internal())?;
    Ok(Json(json!({
        "session_id": session_id,
        "title": stored,
    })))
}

/// Parse a JSON object body, treating malformed input as `{}`.
///
/// Parity: the report route's `try: body = await request.json() except: {}`.
pub fn lenient_object(body: &Bytes) -> Map<String, Value> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}
