//! Skill-install request review for a session (running or cold).
//!
//! Trace: SRV-03. Parity: `framework/server/routes_skills.py` —
//! `handle_list_skill_installs`, `handle_decide_skill_install`;
//! `framework/skills/install_requests.py` (storage);
//! reference `go_hive/go-hive/internal/server/routes_skills.go`.
//!
//! Listing and *denying* are disk-only. *Approving* needs the skill writer and
//! live-catalog reload, which this crate does not depend on yet; after all
//! validation it answers `501` rather than pretending the skill was installed
//! (R-021).

use std::path::{Path as FsPath, PathBuf};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::paths;
use crate::state::GroupState;

const FILE_NAME: &str = "skill_installs.json";
const LIST_FIELDS: [&str; 6] = ["id", "name", "description", "body", "files", "requested_at"];

/// `_SESSION_ID_RE = [A-Za-z0-9_-]+` (full match).
fn valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The folder of the session, running or not.
///
/// Parity: `routes_skills.py::_install_session_dir`.
fn install_session_dir(state: &GroupState, session_id: &str) -> Option<PathBuf> {
    if !valid_session_id(session_id) {
        return None;
    }
    if let Some(live) = state
        .live
        .as_ref()
        .and_then(|runtime| runtime.get(session_id))
        && let Some(dir) = live.queen_dir
    {
        return Some(dir);
    }
    let dir = paths::find_queen_session_dir(&state.home, session_id).ok()?;
    dir.is_dir().then_some(dir)
}

fn load_requests(session_dir: &FsPath) -> Vec<Value> {
    let Ok(bytes) = std::fs::read(session_dir.join(FILE_NAME)) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter(|item| item.get("id").and_then(Value::as_str).is_some())
        .collect()
}

fn save_requests(session_dir: &FsPath, requests: &[Value]) -> std::io::Result<()> {
    std::fs::create_dir_all(session_dir)?;
    let bytes = serde_json::to_vec_pretty(&Value::Array(requests.to_vec()))
        .map_err(std::io::Error::other)?;
    hive_foundation::atomicfs::write_file(&session_dir.join(FILE_NAME), &bytes, Some(0o644))
}

fn utc_now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

/// `GET /api/sessions/{session_id}/skill-installs`.
pub async fn list(
    State(state): State<GroupState>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, crate::routes::ApiError> {
    let Some(session_dir) = install_session_dir(&state, &session_id) else {
        return Err(crate::routes::ApiError::not_found("session not found"));
    };
    let library = state.home.root.join("skills");
    let mut requests = Vec::new();
    for request in load_requests(&session_dir) {
        if request.get("status").and_then(Value::as_str) != Some("pending") {
            continue;
        }
        let mut row = Map::new();
        for field in LIST_FIELDS {
            row.insert(
                field.to_string(),
                request.get(field).cloned().unwrap_or(Value::Null),
            );
        }
        let name = request.get("name").and_then(Value::as_str).unwrap_or("");
        row.insert(
            "replaces".to_string(),
            Value::Bool(library.join(name).exists()),
        );
        requests.push(Value::Object(row));
    }
    Ok(Json(json!({ "requests": requests })))
}

/// `POST /api/sessions/{session_id}/skill-installs/{request_id}`.
pub async fn decide(
    State(state): State<GroupState>,
    Path((session_id, request_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(session_dir) = install_session_dir(&state, &session_id) else {
        return crate::routes::ApiError::not_found("session not found").into_response();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid JSON body"})),
        )
            .into_response();
    };
    let decision = value
        .as_object()
        .and_then(|object| object.get("decision"))
        .and_then(Value::as_str);
    let decision = match decision {
        Some("approve") => "approve",
        Some("deny") => "deny",
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "decision must be 'approve' or 'deny'"})),
            )
                .into_response();
        }
    };

    let mut requests = load_requests(&session_dir);
    let Some(position) = requests
        .iter()
        .position(|request| request.get("id").and_then(Value::as_str) == Some(request_id.as_str()))
    else {
        return crate::routes::ApiError::not_found(format!(
            "no skill install request {request_id}"
        ))
        .into_response();
    };
    let status = requests[position]
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if status != "pending" {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "skill install request {request_id} was already {status}"
                ),
            })),
        )
            .into_response();
    }
    let name = requests[position]
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if decision == "approve" {
        // The shared-library write + live catalog reload are not ported here.
        return crate::routes::ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "skill installation is not available",
        )
        .into_response();
    }

    if let Some(Value::Object(request)) = requests.get_mut(position) {
        request.insert("status".to_string(), Value::String("denied".to_string()));
        request.insert("decided_at".to_string(), Value::String(utc_now_iso()));
    }
    if save_requests(&session_dir, &requests).is_err() {
        return crate::routes::ApiError::internal().into_response();
    }
    Json(json!({
        "name": name,
        "decision": "deny",
        // The queen is told only when a live executor exists; this crate has
        // no executor seam, matching a queen that is not running.
        "queen_told": false,
    }))
    .into_response()
}
