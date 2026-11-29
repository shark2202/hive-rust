//! Agent-management routes (`/api/agents*`).
//!
//! Trace: SRV-04. Upstream: `framework/server/routes_sessions.py`
//! (`handle_delete_agent`, `handle_update_colony_metadata`) and
//! `framework/server/app.py::validate_agent_path`.
//! Contract: `contracts/openapi.json` `/api/agents`, `/api/agents/metadata`.
//!
//! Allowed roots are `$HIVE_HOME/colonies`, `$HIVE_HOME/agents` and the
//! working directory's `exports/` and `examples/` (upstream anchors the last
//! two to the repository root; without that anchor this port uses the process
//! cwd). A path outside every root, or the root itself, is refused before any
//! filesystem operation (R-016). Framework agents under `$HIVE_HOME/agents`
//! are loadable but cannot be deleted (upstream 403).

use std::fs;
use std::path::{Component, Path, PathBuf};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::delete;
use serde_json::{Map, Value, json};

use crate::GroupState;
use crate::util::{bad_request, forbidden, internal_with, invalid_json, json, ok, parse_json};

const INVALID_AGENT_PATH: &str = "agent_path must be inside an allowed directory ($HIVE_HOME/colonies/, exports/, examples/, or $HIVE_HOME/agents/)";

/// Register the agent group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/agents", delete(delete_agent))
        .route(
            "/api/agents/metadata",
            axum::routing::patch(update_metadata),
        )
}

/// Lexically normalize `.`/`..` without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn allowed_roots(state: &GroupState) -> Vec<PathBuf> {
    let home = state.home();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut roots = vec![
        home.colonies_dir(),
        home.root.join("agents"),
        cwd.join("exports"),
        cwd.join("examples"),
    ];
    roots.iter_mut().for_each(|root| *root = normalize(root));
    roots
}

/// `validate_agent_path`: resolve and require a strict descendant of one root.
fn validate_agent_path(state: &GroupState, agent_path: &str) -> Result<PathBuf, String> {
    let raw = Path::new(agent_path);
    let absolute = if raw.is_absolute() {
        normalize(raw)
    } else {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        normalize(&cwd.join(raw))
    };
    // Resolve symlinks for an existing path so a link cannot smuggle us out.
    let resolved = absolute.canonicalize().unwrap_or_else(|_| absolute.clone());
    for root in allowed_roots(state) {
        let root = root.canonicalize().unwrap_or(root);
        if resolved.starts_with(&root) && resolved != root {
            return Ok(resolved);
        }
    }
    Err(INVALID_AGENT_PATH.to_string())
}

async fn delete_agent(State(state): State<GroupState>, body: Bytes) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Some(body) = value.as_object() else {
        return invalid_json();
    };
    let Some(agent_path) = body.get("agent_path").and_then(Value::as_str) else {
        return bad_request("agent_path is required");
    };
    if agent_path.is_empty() {
        return bad_request("agent_path is required");
    }
    let purge = body.get("purge").map(crate::util::truthy).unwrap_or(false);
    let resolved = match validate_agent_path(&state, agent_path) {
        Ok(path) => path,
        Err(message) => return bad_request(message),
    };
    let hive_agents = state
        .home()
        .root
        .join("agents")
        .canonicalize()
        .unwrap_or_else(|_| state.home().root.join("agents"));
    if resolved.starts_with(&hive_agents) {
        return forbidden("Cannot delete framework agents");
    }

    // Live sessions using this agent would be stopped here; no manager exists.
    if !resolved.exists() || !resolved.is_dir() {
        return ok(json!({ "deleted": resolved.to_string_lossy(), "purged": purge }));
    }

    if purge {
        if let Err(error) = fs::remove_dir_all(&resolved) {
            return internal_with(format!("Failed to delete agent directory: {error}"));
        }
        return ok(json!({ "deleted": resolved.to_string_lossy(), "purged": true }));
    }

    let metadata_path = resolved.join("metadata.json");
    let mut metadata: Map<String, Value> = fs::read(&metadata_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    metadata.insert("deleted".into(), Value::Bool(true));
    if hive_foundation::atomicfs::write_json(&metadata_path, &Value::Object(metadata), None)
        .is_err()
    {
        return internal_with("Failed to mark agent deleted");
    }
    ok(json!({ "deleted": resolved.to_string_lossy(), "purged": false }))
}

async fn update_metadata(State(state): State<GroupState>, body: Bytes) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Some(body) = value.as_object() else {
        return invalid_json();
    };
    let Some(agent_path) = body.get("agent_path").and_then(Value::as_str) else {
        return bad_request("agent_path is required");
    };
    if agent_path.is_empty() {
        return bad_request("agent_path is required");
    }
    let resolved = match validate_agent_path(&state, agent_path) {
        Ok(path) => path,
        Err(message) => return bad_request(message),
    };
    let metadata_path = resolved.join("metadata.json");
    let mut metadata: Map<String, Value> = fs::read(&metadata_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    if let Some(icon) = body.get("icon") {
        metadata.insert("icon".into(), icon.clone());
    }
    if hive_foundation::atomicfs::write_json(&metadata_path, &Value::Object(metadata), None)
        .is_err()
    {
        return internal_with("Internal server error");
    }
    json(StatusCode::OK, json!({ "ok": true }))
}
