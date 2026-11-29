//! Colony routes: tools index, worker profiles, rename/delete/scaffold,
//! overseer sessions and explicit runtime stubs.
//!
//! Trace: SRV-04. Upstream: `framework/server/routes_colonies.py`,
//! `routes_colony_tools.py`, `routes_sessions.py` (colony session + agents
//! sections); reference `go_hive/go-hive/internal/server/routes_colonies.go`,
//! `routes_colony_tools.go`. Contract: `contracts/openapi.json`
//! `/api/colonies/*`, `/api/colony/*`.

use std::fs;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use hive_colony::{
    WorkerProfile, colony_metadata_path, delete_worker_profile, list_colony_ids,
    list_worker_profiles, load_colony_metadata, update_colony_metadata, upsert_worker_profile,
    vacate_soft_deleted_colony, validate_profile_name,
};
use hive_session::{colony_active_session, list_colony_sessions};
use serde_json::{Map, Value, json};

use crate::GroupState;
use crate::util::{
    QueryMap, bad_request, conflict, internal_with, json, not_found, ok, parse_json, py_str,
    unavailable, validate_colony_id,
};

/// Register the colony group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/colonies/tools-index", get(tools_index))
        .route(
            "/api/colonies/{colony_id}/worker_profiles",
            get(list_profiles),
        )
        .merge(Router::new().route(
            "/api/colonies/{colony_id}/worker_profiles",
            post(upsert_profile),
        ))
        .route(
            "/api/colonies/{colony_id}/worker_profiles/{profile_name}",
            delete(delete_profile),
        )
        .route("/api/colonies/{colony_id}/rename", post(rename_colony))
        .route("/api/colonies/{colony_id}/scaffold", post(scaffold_colony))
        .route("/api/colonies/{colony_id}", delete(delete_colony))
        .route("/api/colonies/{colony_id}/reveal", post(runtime_stub))
        .route(
            "/api/colonies/{colony_id}/active-session",
            get(active_session),
        )
        .route("/api/colonies/{colony_id}/sessions", get(colony_sessions))
        .route("/api/colonies/{colony_id}/data/tables", get(runtime_stub))
        .route("/api/colonies/{colony_id}/data/changes", get(runtime_stub))
        .route(
            "/api/colonies/{colony_id}/data/tables/{table}/rows",
            get(runtime_stub),
        )
        .merge(Router::new().route(
            "/api/colonies/{colony_id}/data/tables/{table}/rows",
            patch(runtime_stub),
        ))
        .route("/api/colonies/import", post(runtime_stub))
        .route("/api/colonies/import/init", post(runtime_stub))
        .route("/api/colonies/import/chunk/{upload_id}", put(runtime_stub))
        .route("/api/colonies/import/status/{upload_id}", get(runtime_stub))
        .route(
            "/api/colonies/import/finalize/{upload_id}",
            post(runtime_stub),
        )
        .route("/api/colonies/import/{upload_id}", delete(runtime_stub))
        .route("/api/colony/{colony_id}/tools", get(runtime_stub))
        .merge(Router::new().route("/api/colony/{colony_id}/tools", patch(runtime_stub)))
        .route("/api/colony/{colony_id}/notifications", get(runtime_stub))
        .merge(Router::new().route("/api/colony/{colony_id}/notifications", put(runtime_stub)))
        .route(
            "/api/colony/{colony_id}/notifications/test",
            post(runtime_stub),
        )
}

async fn runtime_stub() -> Response {
    unavailable("the operation needs the live runtime; not available in this build")
}

fn colony_not_found(colony_id: &str) -> Response {
    not_found(format!("colony '{colony_id}' not found"))
}

/// `_validate_colony_id_segment`: a safe single path segment.
fn colony_segment(raw: &str) -> Option<&str> {
    if raw.is_empty() || raw == "." || raw == ".." {
        return None;
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains('\0') {
        return None;
    }
    Some(raw)
}

fn agents_root(state: &GroupState) -> PathBuf {
    state
        .home()
        .colonies_dir()
        .parent()
        .map(|parent| parent.join("agents"))
        .unwrap_or_else(|| state.home().root.join("agents"))
}

/// Validated colony id for the colony-specific endpoints.
fn checked_colony_id(raw: &str) -> Result<&str, Response> {
    validate_colony_id(raw).map_err(bad_request)?;
    Ok(raw)
}

fn colony_paths(state: &GroupState, colony_id: &str) -> (PathBuf, PathBuf) {
    (
        state.home().colony_dir(colony_id),
        agents_root(state).join(colony_id),
    )
}

/// `load_colony_tools_config`, including the legacy metadata migration.
fn load_tools_allowlist(state: &GroupState, colony_id: &str) -> Option<Vec<String>> {
    let path = state.home().colony_dir(colony_id).join("tools.json");
    if path.exists() {
        let bytes = fs::read(&path).ok()?;
        let value = serde_json::from_slice::<Value>(&bytes).ok()?;
        let map = value.as_object()?;
        return match map.get("enabled_mcp_tools") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => items
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
                .map(|items| items.into_iter().map(str::to_string).collect()),
            _ => None,
        };
    }

    // Legacy: hoist `enabled_mcp_tools` out of metadata.json (upstream
    // migrates on first read and rewrites both files atomically).
    let meta_path = colony_metadata_path(state.home(), colony_id);
    let Ok(bytes) = fs::read(&meta_path) else {
        return None;
    };
    let Ok(Value::Object(mut metadata)) = serde_json::from_slice::<Value>(&bytes) else {
        return None;
    };
    let raw = metadata.remove("enabled_mcp_tools")?;
    let enabled: Option<Vec<String>> = match raw {
        Value::Null => None,
        Value::Array(items) => items
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .map(|items| items.into_iter().map(str::to_string).collect()),
        _ => None,
    };
    let enabled_value = match &enabled {
        Some(items) => Value::Array(items.iter().cloned().map(Value::String).collect()),
        None => Value::Null,
    };
    let payload = json!({
        "enabled_mcp_tools": enabled_value,
        "updated_at": now_iso(),
        "saved_on_version": std::env::var("HIVE_APP_VERSION").unwrap_or_else(|_| "0.0.0".to_string()),
    });
    if hive_foundation::atomicfs::write_json(&path, &payload, None).is_ok() {
        let _ = hive_foundation::atomicfs::write_json(&meta_path, &Value::Object(metadata), None);
    }
    enabled
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

async fn tools_index(State(state): State<GroupState>) -> Response {
    let mut colonies: Vec<Value> = Vec::new();
    for name in list_colony_ids(state.home()) {
        let metadata = load_colony_metadata(state.home(), &name);
        let allowlist = load_tools_allowlist(&state, &name);
        let (has_allowlist, enabled_count) = match &allowlist {
            Some(items) => (true, Value::from(items.len() as u64)),
            None => (false, Value::Null),
        };
        colonies.push(json!({
            "name": name,
            "queen_name": metadata.get("queen_name").cloned().unwrap_or(Value::Null),
            "created_at": metadata.get("created_at").cloned().unwrap_or(Value::Null),
            "has_allowlist": has_allowlist,
            "enabled_count": enabled_count,
        }));
    }
    ok(json!({ "colonies": colonies }))
}

fn colony_exists(state: &GroupState, colony_id: &str) -> bool {
    state.home().colony_dir(colony_id).exists()
}

async fn list_profiles(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
) -> Response {
    let colony_id = match checked_colony_id(&colony_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    if !colony_exists(&state, colony_id) {
        return colony_not_found(colony_id);
    }
    let profiles: Vec<Value> = list_worker_profiles(state.home(), colony_id)
        .iter()
        .map(|profile| Value::Object(profile.to_dict()))
        .collect();
    ok(json!({ "worker_profiles": profiles }))
}

async fn upsert_profile(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let colony_id = match checked_colony_id(&colony_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    if !colony_exists(&state, colony_id) {
        return colony_not_found(colony_id);
    }
    let Ok(value) = parse_json(&body) else {
        return bad_request("invalid JSON body");
    };
    let Some(map) = value.as_object() else {
        return bad_request("body must be a JSON object");
    };
    let profile = WorkerProfile::from_dict(map);
    if let Some(message) = validate_profile_name(&profile.name) {
        return bad_request(message);
    }
    match upsert_worker_profile(state.home(), colony_id, profile) {
        Ok(saved) => {
            let profiles: Vec<Value> = saved
                .iter()
                .map(|profile| Value::Object(profile.to_dict()))
                .collect();
            json(StatusCode::CREATED, json!({ "worker_profiles": profiles }))
        }
        Err(hive_colony::MetadataError::ColonyNotFound(message)) => bad_request(message),
        Err(hive_colony::MetadataError::ValueError(message)) => bad_request(message),
        Err(_) => internal_with("Internal server error"),
    }
}

async fn delete_profile(
    State(state): State<GroupState>,
    AxumPath((colony_id, profile_name)): AxumPath<(String, String)>,
) -> Response {
    let colony_id = match checked_colony_id(&colony_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    if !colony_exists(&state, colony_id) {
        return colony_not_found(colony_id);
    }
    // Bound-worker refusal (409) needs the live colony runtime; no live
    // worker can be bound in a process without one.
    match delete_worker_profile(state.home(), colony_id, &profile_name) {
        Ok(true) => ok(json!({ "deleted": true, "profile_name": profile_name })),
        Ok(false) => not_found(format!("profile '{profile_name}' not found")),
        Err(hive_colony::MetadataError::ValueError(message)) => bad_request(message),
        Err(_) => internal_with("Internal server error"),
    }
}

async fn rename_colony(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let old_name = match checked_colony_id(&colony_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Ok(value) = parse_json(&body) else {
        return bad_request("invalid JSON body");
    };
    let Some(map) = value.as_object() else {
        return bad_request("body must be a JSON object");
    };
    let new_name = map.get("new_name").map(py_str).unwrap_or_default();
    let new_name = new_name.trim();
    if let Err(message) = validate_colony_id(new_name) {
        return bad_request(message);
    }
    if new_name == old_name {
        return ok(json!({
            "renamed": false,
            "old_name": old_name,
            "new_name": new_name,
        }));
    }

    let old_colony_dir = state.home().colony_dir(old_name);
    let new_colony_dir = state.home().colony_dir(new_name);
    let agents = agents_root(&state);
    let old_agent_dir = agents.join(old_name);
    let new_agent_dir = agents.join(new_name);

    if !old_colony_dir.is_dir() {
        return colony_not_found(old_name);
    }
    // A soft-deleted colony squatting on the target name is parked aside.
    if let Err(error) = vacate_soft_deleted_colony(state.home(), new_name) {
        return internal_with(format!(
            "failed to clear soft-deleted colony '{new_name}': {error}"
        ));
    }
    if new_colony_dir.exists() || new_agent_dir.exists() {
        return conflict(format!("colony '{new_name}' already exists"));
    }

    // Live sessions holding the old dirs are stopped by the runtime; none
    // exist without a session manager.
    if let Err(error) = fs::rename(&old_colony_dir, &new_colony_dir) {
        return internal_with(format!("failed to rename colony directory: {error}"));
    }
    if old_agent_dir.is_dir()
        && let Err(error) = fs::rename(&old_agent_dir, &new_agent_dir)
    {
        let _ = fs::rename(&new_colony_dir, &old_colony_dir);
        return internal_with(format!("failed to rename agent directory: {error}"));
    }
    ok(json!({
        "renamed": true,
        "old_name": old_name,
        "new_name": new_name,
    }))
}

async fn delete_colony(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
    Query(query): Query<QueryMap>,
) -> Response {
    let colony_id = match checked_colony_id(&colony_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let purge = query
        .get("purge")
        .map(|value| matches!(value.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    let (colony_dir, agent_dir) = colony_paths(&state, colony_id);
    if !colony_dir.is_dir() && !agent_dir.is_dir() {
        // Idempotent: the desktop fires the same delete at both copies.
        return ok(json!({ "deleted": colony_id, "purged": purge }));
    }
    if purge {
        for directory in [&colony_dir, &agent_dir] {
            if directory.is_dir()
                && let Err(error) = fs::remove_dir_all(directory)
            {
                return internal_with(format!("failed to delete colony directory: {error}"));
            }
        }
        return ok(json!({ "deleted": colony_id, "purged": true }));
    }
    if colony_dir.is_dir() {
        let mut updates = Map::new();
        updates.insert("deleted".into(), Value::Bool(true));
        if let Err(error) = update_colony_metadata(state.home(), colony_id, &updates) {
            return internal_with(format!("failed to mark colony deleted: {error}"));
        }
    }
    ok(json!({ "deleted": colony_id, "purged": false }))
}

fn write_minimal_colony(
    colony_id: &str,
    queen_name: Option<&str>,
    colony_dir: &Path,
) -> std::io::Result<()> {
    fs::create_dir_all(colony_dir)?;
    let meta_path = colony_dir.join("metadata.json");
    if !meta_path.exists() {
        let mut meta = Map::new();
        meta.insert("name".into(), Value::String(colony_id.to_string()));
        meta.insert("created_at".into(), Value::from(crate::util::now_seconds()));
        if let Some(queen_name) = queen_name {
            meta.insert("queen_name".into(), Value::String(queen_name.to_string()));
        }
        hive_foundation::atomicfs::write_json(&meta_path, &Value::Object(meta), None)?;
    }
    let worker_path = colony_dir.join("worker.json");
    if !worker_path.exists() {
        let mut worker = Map::new();
        worker.insert(
            "name".into(),
            Value::String(hive_foundation::text::humanize_slug(colony_id)),
        );
        worker.insert(
            "description".into(),
            Value::String(format!("Colony {colony_id}")),
        );
        worker.insert("tools".into(), Value::Array(Vec::new()));
        worker.insert(
            "goal".into(),
            json!({ "description": format!("Work on tasks for colony {colony_id}") }),
        );
        if let Some(queen_name) = queen_name {
            worker.insert("queen_name".into(), Value::String(queen_name.to_string()));
        }
        hive_foundation::atomicfs::write_json(&worker_path, &Value::Object(worker), None)?;
    }
    Ok(())
}

async fn scaffold_colony(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
    body: Bytes,
) -> Response {
    let colony_id = match checked_colony_id(&colony_id) {
        Ok(id) => id,
        Err(response) => return response,
    };
    // Malformed/empty body is `{}` upstream.
    let queen_name = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .get("queen_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            })
    };
    let colony_dir = state.home().colony_dir(colony_id);
    if let Err(error) = write_minimal_colony(colony_id, queen_name.as_deref(), &colony_dir) {
        return internal_with(error.to_string());
    }
    let mut updates = Map::new();
    updates.insert("scaffolded".into(), Value::Bool(true));
    if let Err(error) = update_colony_metadata(state.home(), colony_id, &updates) {
        return internal_with(format!("failed to mark colony scaffolded: {error}"));
    }
    ok(json!({ "colony_id": colony_id, "scaffolded": true }))
}

async fn active_session(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
) -> Response {
    let Some(colony_id) = colony_segment(&colony_id) else {
        return bad_request("Invalid colony_id");
    };
    let roots = state.home().colony_queens_dir(colony_id);
    match colony_active_session(&roots) {
        Some(session) => ok(json!({ "session": session })),
        None => ok(json!({ "session": Value::Null })),
    }
}

async fn colony_sessions(
    State(state): State<GroupState>,
    AxumPath(colony_id): AxumPath<String>,
) -> Response {
    let Some(colony_id) = colony_segment(&colony_id) else {
        return bad_request("Invalid colony_id");
    };
    let roots = state.home().colony_queens_dir(colony_id);
    // No session manager: rows stay cold (live/cold flags are real, not
    // guessed; upstream marks live sessions after this list is built).
    let sessions = list_colony_sessions(&roots);
    ok(json!({ "sessions": sessions }))
}
