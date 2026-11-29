//! MCP server registration routes (`/api/mcp*`).
//!
//! Trace: SRV-06. Upstream: `framework/server/routes_mcp.py`;
//! reference `go_hive/go-hive/internal/server/routes_mcp.go`.
//! Contract: `contracts/openapi.json` `/api/mcp/servers`,
//! `/api/mcp/servers/{name}`, `.../enable`, `.../disable`, `.../mode`,
//! `.../health`, `/api/mcp/reload`.
//!
//! The registry is a thin wrapper over
//! `HIVE_HOME/mcp_registry/installed.json`, so list/add/remove/enable/disable/
//! mode are deterministic. Health checks connect to (or spawn) the server and
//! are served by the same registry call; a missing server answers with the
//! structured MCP error before any connection is attempted.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::{Map, Value, json};

use hive_mcp::{AddLocalOptions, HARNESS_GROUPS, McpError, McpErrorCode, McpRegistry};

use crate::GroupState;
use crate::util::{
    bad_request, created, invalid_json, json, not_found, ok, parse_json, str_field,
    validate_mcp_name,
};

const VALID_TRANSPORTS: [&str; 4] = ["stdio", "http", "sse", "unix"];
const VALID_MODES: [&str; 2] = ["tools", "cli"];

/// Register the MCP group.
pub fn routes() -> Router<GroupState> {
    Router::new()
        .route("/api/mcp/servers", get(list_servers))
        .merge(Router::new().route("/api/mcp/servers", post(add_server)))
        .route(
            "/api/mcp/servers/{name}",
            axum::routing::delete(remove_server),
        )
        .route("/api/mcp/servers/{name}/enable", post(enable_server))
        .route("/api/mcp/servers/{name}/disable", post(disable_server))
        .route("/api/mcp/servers/{name}/mode", post(set_mode))
        .route("/api/mcp/servers/{name}/health", post(health))
        .route("/api/mcp/reload", post(reload))
}

fn registry(state: &GroupState) -> Result<McpRegistry, Response> {
    let registry = McpRegistry::at_home(state.home());
    registry
        .initialize()
        .map_err(|_| crate::util::internal_with("Internal server error"))?;
    Ok(registry)
}

/// `_package_builtin_servers`: in-process harness groups, non-removable rows.
fn builtin_servers() -> Vec<Value> {
    HARNESS_GROUPS
        .iter()
        .map(|(name, description)| {
            json!({
                "name": name,
                "source": "built-in",
                "transport": "harness",
                "description": description,
                "enabled": true,
                "last_health_status": null,
                "last_error": null,
                "last_health_check_at": null,
                "tool_count": null,
                "removable": false,
            })
        })
        .collect()
}

/// `_server_to_summary`.
fn server_summary(entry: &Value) -> Value {
    let manifest = entry.get("manifest").filter(|value| value.is_object());
    let tools = manifest
        .and_then(|manifest| manifest.get("tools"))
        .filter(|value| value.is_array());
    let description = manifest
        .and_then(|manifest| manifest.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_count = match tools {
        Some(Value::Array(items)) => Value::from(items.len() as u64),
        _ => entry.get("last_tool_count").cloned().unwrap_or(Value::Null),
    };
    json!({
        "name": entry.get("name").cloned().unwrap_or(Value::Null),
        "source": entry.get("source").cloned().unwrap_or(Value::Null),
        "transport": entry.get("transport").cloned().unwrap_or(Value::Null),
        "mode": entry.get("mode").cloned().unwrap_or_else(|| Value::String("tools".into())),
        "description": description,
        "enabled": entry.get("enabled").cloned().unwrap_or(Value::Bool(true)),
        "last_health_status": entry.get("last_health_status").cloned().unwrap_or(Value::Null),
        "last_error": entry.get("last_error").cloned().unwrap_or(Value::Null),
        "last_health_check_at": entry.get("last_health_check_at").cloned().unwrap_or(Value::Null),
        "tool_count": tool_count,
    })
}

fn mcp_error_status(err: &McpError, default_status: StatusCode) -> StatusCode {
    match err {
        McpError::Structured { .. } if default_status == StatusCode::BAD_REQUEST => {
            StatusCode::BAD_REQUEST
        }
        McpError::Structured { .. } => default_status,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// `_mcp_error_response`: `{error, code, what, why, fix}` for structured
/// errors; `{error}` with 500 for plain failures.
fn mcp_error_response(err: &McpError, default_status: StatusCode) -> Response {
    let status = mcp_error_status(err, default_status);
    match err {
        McpError::Structured {
            code,
            what,
            why,
            fix,
        } => json(
            status,
            json!({
                "error": what,
                "code": code.as_str(),
                "what": what,
                "why": why,
                "fix": fix,
            }),
        ),
        _ => json(status, json!({ "error": err.to_string() })),
    }
}

async fn list_servers(State(state): State<GroupState>) -> Response {
    let Ok(registry) = registry(&state) else {
        return crate::util::internal_with("Internal server error");
    };
    let Ok(installed) = registry.list_installed() else {
        return crate::util::internal_with("Internal server error");
    };
    let registry_entries: Vec<Value> = installed.iter().map(server_summary).collect();
    let seen: std::collections::BTreeSet<String> = registry_entries
        .iter()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let mut servers: Vec<Value> = builtin_servers()
        .into_iter()
        .filter(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| !seen.contains(name))
        })
        .collect();
    servers.extend(registry_entries);
    ok(json!({ "servers": servers }))
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    let Value::Array(items) = value? else {
        return None;
    };
    Some(
        items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
    )
}

fn string_map(value: Option<&Value>) -> Option<std::collections::BTreeMap<String, String>> {
    let Value::Object(map) = value? else {
        return None;
    };
    Some(
        map.iter()
            .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_string())))
            .collect(),
    )
}

async fn add_server(State(state): State<GroupState>, body: Bytes) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let Value::Object(body) = value else {
        return invalid_json();
    };

    let Some(name) = str_field(&body, "name")
        .map(str::trim)
        .filter(|name| !name.is_empty())
    else {
        return bad_request("'name' is required");
    };
    let Some(transport) = str_field(&body, "transport").filter(|t| VALID_TRANSPORTS.contains(t))
    else {
        return bad_request("'transport' must be one of ['http', 'sse', 'stdio', 'unix']");
    };
    let mode = str_field(&body, "mode").unwrap_or("tools");
    if !VALID_MODES.contains(&mode) {
        return bad_request("'mode' must be one of ['cli', 'tools']");
    }

    let Ok(registry) = registry(&state) else {
        return crate::util::internal_with("Internal server error");
    };
    let options = AddLocalOptions {
        transport: Some(transport.to_string()),
        url: str_field(&body, "url").map(str::to_string),
        command: str_field(&body, "command").map(str::to_string),
        args: string_list(body.get("args")),
        env: string_map(body.get("env")),
        headers: string_map(body.get("headers")),
        cwd: str_field(&body, "cwd").map(str::to_string),
        socket_path: str_field(&body, "socket_path").map(str::to_string),
        description: str_field(&body, "description").unwrap_or("").to_string(),
        mode: Some(mode.to_string()),
        ..AddLocalOptions::default()
    };

    match registry.add_local(name, options) {
        Ok(entry) => {
            // Python merges `{"name": name, **entry}`: the entry wins.
            let mut combined = Map::new();
            combined.insert("name".into(), Value::String(name.to_string()));
            if let Value::Object(entry) = entry {
                for (key, value) in entry {
                    combined.insert(key, value);
                }
            }
            created(json!({
                "server": server_summary(&Value::Object(combined)),
                "hint": "Start a new queen session to use this server's tools.",
            }))
        }
        Err(error) => {
            let status = if error.to_string().contains("already exists") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            mcp_error_response(&error, status)
        }
    }
}

async fn remove_server(State(state): State<GroupState>, Path(name): Path<String>) -> Response {
    if !validate_mcp_name(&name) {
        return not_found(format!("Server '{name}' not installed"));
    }
    let Ok(registry) = registry(&state) else {
        return crate::util::internal_with("Internal server error");
    };
    let existing = match registry.get_server(&name) {
        Ok(Some(entry)) => entry,
        Ok(None) | Err(_) => return not_found(format!("Server '{name}' not installed")),
    };
    if existing.get("source").and_then(Value::as_str) != Some("local") {
        return bad_request(format!(
            "Server '{name}' is a built-in; it cannot be removed from the UI."
        ));
    }
    match registry.remove(&name) {
        Ok(()) => ok(json!({ "removed": name })),
        Err(error) => mcp_error_response(&error, StatusCode::NOT_FOUND),
    }
}

async fn set_enabled(state: &GroupState, name: &str, enabled: bool) -> Response {
    if !validate_mcp_name(name) {
        return mcp_error_response(
            &McpError::structured(
                McpErrorCode::InstallFailed,
                format!(
                    "Cannot {} server '{name}'",
                    if enabled { "enable" } else { "disable" }
                ),
                "Server is not installed.",
                "Run: hive mcp list  — to see installed servers.",
            ),
            StatusCode::NOT_FOUND,
        );
    }
    let Ok(registry) = registry(state) else {
        return crate::util::internal_with("Internal server error");
    };
    let result = if enabled {
        registry.enable(name)
    } else {
        registry.disable(name)
    };
    match result {
        Ok(()) => ok(json!({ "name": name, "enabled": enabled })),
        Err(error) => mcp_error_response(&error, StatusCode::NOT_FOUND),
    }
}

async fn enable_server(State(state): State<GroupState>, Path(name): Path<String>) -> Response {
    set_enabled(&state, &name, true).await
}

async fn disable_server(State(state): State<GroupState>, Path(name): Path<String>) -> Response {
    set_enabled(&state, &name, false).await
}

async fn set_mode(
    State(state): State<GroupState>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(value) = parse_json(&body) else {
        return invalid_json();
    };
    let mode = value
        .as_object()
        .and_then(|body| body.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !VALID_MODES.contains(&mode) {
        return bad_request("'mode' must be one of ['cli', 'tools']");
    }
    if !validate_mcp_name(&name) {
        return not_found(format!("Server '{name}' not installed"));
    }
    let Ok(registry) = registry(&state) else {
        return crate::util::internal_with("Internal server error");
    };
    match registry.set_mode(&name, mode) {
        Ok(()) => ok(json!({
            "name": name,
            "mode": mode,
            "hint": "Start a new queen session to apply it.",
        })),
        Err(error) => mcp_error_response(&error, StatusCode::NOT_FOUND),
    }
}

async fn health(State(state): State<GroupState>, Path(name): Path<String>) -> Response {
    if !validate_mcp_name(&name) {
        return not_found(format!("Server '{name}' not installed"));
    }
    let Ok(registry) = registry(&state) else {
        return crate::util::internal_with("Internal server error");
    };
    match registry.health_check(&name).await {
        Ok(report) => json(
            StatusCode::OK,
            json!({
                "name": report.name,
                "status": report.status,
                "tools": report.tools,
                "error": report.error,
            }),
        ),
        Err(error) => mcp_error_response(&error, StatusCode::NOT_FOUND),
    }
}

async fn reload() -> Response {
    crate::util::unavailable("MCP reconnect requires the live connection manager; not available")
}
