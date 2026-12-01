//! Asana tasks, projects, workspaces and stories (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/asana_tool/asana_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/asana.py` (`asana` ->
//! `ASANA_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `asana_tool`. Python is the parity source.
//!
//! Parity: base `https://app.asana.com/api/1.0`, every request carries the
//! upstream headers (`Authorization: Bearer`, `Content-Type: application/json`),
//! GET accepts 200 and maps 401/403/404/other exactly, POST/PUT wrap the body in
//! `{"data": ...}`, accept 200/201 and only special-case 401. List actions
//! clamp `limit` to 1..=100 and preserve upstream query insertion order.
//!
//! Known differences: invalid JSON bodies return
//! `Asana request failed: invalid JSON response` instead of raising
//! `JSONDecodeError` (R-036). The access token is redacted from surfaced
//! transport messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "asana_tool";
/// Upstream API root.
pub const API_BASE: &str = "https://app.asana.com/api/1.0";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/asana.py`.
pub const CREDENTIAL_NAME: &str = "asana";
/// Environment variable backing the personal access token.
pub const ENV_VAR: &str = "ASANA_ACCESS_TOKEN";

fn token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "ASANA_ACCESS_TOKEN not set",
        "help": "Create a PAT at https://app.asana.com/0/my-apps",
    })
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Python `text[:limit]` by characters (R-013).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn clamp(value: i64, low: i64, high: i64) -> i64 {
    value.max(low).min(high)
}

/// Python truthiness for JSON values (`if value:`).
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// `(value or "")[:limit]`, treating absent/null as empty.
fn text_prefix(value: Option<&Value>, limit: usize) -> Value {
    let text = match value {
        Some(Value::String(text)) => text.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => String::new(),
    };
    json!(truncate(&text, limit))
}

/// `(value or {}).get("name", "")` for nested assignee objects.
fn nested_name(value: Option<&Value>) -> Value {
    match value {
        Some(value) if is_truthy(value) => get_or(value, "name", json!("")),
        _ => json!(""),
    }
}

/// `[item.get("name", "") for item in value]`.
fn name_list(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| get_or(item, "name", json!("")))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Asana request failed: invalid JSON response"),
    }
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Asana timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Asana request failed: {message}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn get_status(status: u16, body: &str) -> Value {
    if status == 401 {
        error_object("Unauthorized. Check your ASANA_ACCESS_TOKEN.")
    } else if status == 403 {
        error_object(format!("Forbidden: {}", truncate(body, 300)))
    } else if status == 404 {
        error_object("Not found")
    } else if status != 200 {
        error_object(format!("Asana API error {status}: {}", truncate(body, 500)))
    } else {
        parse_json(body)
    }
}

fn write_status(status: u16, body: &str) -> Value {
    if status == 401 {
        error_object("Unauthorized. Check your ASANA_ACCESS_TOKEN.")
    } else if status != 200 && status != 201 {
        error_object(format!("Asana API error {status}: {}", truncate(body, 500)))
    } else {
        parse_json(body)
    }
}

async fn get(
    ctx: &ToolContext,
    token: &str,
    endpoint: &str,
    query: Vec<(String, String)>,
) -> Value {
    let request = HttpRequest {
        method: HttpMethod::Get,
        url: format!("{API_BASE}/{endpoint}"),
        query,
        headers: headers(token),
        body: None,
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => get_status(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

async fn write(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    endpoint: &str,
    body: Value,
) -> Value {
    let request = HttpRequest {
        method,
        url: format!("{API_BASE}/{endpoint}"),
        query: Vec::new(),
        headers: headers(token),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => write_status(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

/// Upstream `_post` body: `{"data": body or {}}`.
fn data_body(body: Map<String, Value>) -> Value {
    json!({"data": Value::Object(body)})
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_workspaces(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let data = get(&ctx, &token, "workspaces", Vec::new()).await;
        if data.get("error").is_some() {
            return data;
        }
        let workspaces: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|workspace| {
                        json!({
                            "gid": get_or(workspace, "gid", json!("")),
                            "name": get_or(workspace, "name", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"workspaces": workspaces})
    })
}

fn handler_list_projects(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let workspace_gid = optional_str(&args, "workspace_gid", "");
        if workspace_gid.is_empty() {
            return error_object("workspace_gid is required");
        }
        let limit = clamp(optional_i64(&args, "limit", 50), 1, 100);
        let query = vec![
            ("workspace".to_string(), workspace_gid),
            ("limit".to_string(), limit.to_string()),
            (
                "opt_fields".to_string(),
                "name,color,archived,created_at".to_string(),
            ),
        ];
        let data = get(&ctx, &token, "projects", query).await;
        if data.get("error").is_some() {
            return data;
        }
        let projects: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|project| {
                        json!({
                            "gid": get_or(project, "gid", json!("")),
                            "name": get_or(project, "name", json!("")),
                            "color": get_or(project, "color", json!("")),
                            "archived": get_or(project, "archived", json!(false)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"projects": projects})
    })
}

fn handler_list_tasks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let project_gid = optional_str(&args, "project_gid", "");
        let assignee = optional_str(&args, "assignee", "me");
        let workspace_gid = optional_str(&args, "workspace_gid", "");
        if project_gid.is_empty() && workspace_gid.is_empty() {
            return error_object("Either project_gid or workspace_gid is required");
        }
        let limit = clamp(optional_i64(&args, "limit", 50), 1, 100);
        let mut query = vec![
            ("limit".to_string(), limit.to_string()),
            (
                "opt_fields".to_string(),
                "name,completed,due_on,assignee.name".to_string(),
            ),
        ];
        if project_gid.is_empty() {
            query.push(("workspace".to_string(), workspace_gid));
            query.push(("assignee".to_string(), assignee));
        } else {
            query.push(("project".to_string(), project_gid));
        }
        let data = get(&ctx, &token, "tasks", query).await;
        if data.get("error").is_some() {
            return data;
        }
        let tasks: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|task| {
                        json!({
                            "gid": get_or(task, "gid", json!("")),
                            "name": get_or(task, "name", json!("")),
                            "completed": get_or(task, "completed", json!(false)),
                            "due_on": get_or(task, "due_on", json!("")),
                            "assignee_name": nested_name(task.get("assignee")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"tasks": tasks, "count": tasks.len()})
    })
}

fn handler_get_task(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let task_gid = optional_str(&args, "task_gid", "");
        if task_gid.is_empty() {
            return error_object("task_gid is required");
        }
        let query = vec![(
            "opt_fields".to_string(),
            "name,notes,completed,due_on,assignee.name,projects.name,tags.name,created_at,modified_at"
                .to_string(),
        )];
        let data = get(&ctx, &token, &format!("tasks/{task_gid}"), query).await;
        if data.get("error").is_some() {
            return data;
        }
        let task = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "gid": get_or(&task, "gid", json!("")),
            "name": get_or(&task, "name", json!("")),
            "notes": text_prefix(task.get("notes"), 500),
            "completed": get_or(&task, "completed", json!(false)),
            "due_on": get_or(&task, "due_on", json!("")),
            "assignee_name": nested_name(task.get("assignee")),
            "projects": name_list(task.get("projects")),
            "tags": name_list(task.get("tags")),
            "created_at": get_or(&task, "created_at", json!("")),
            "modified_at": get_or(&task, "modified_at", json!("")),
        })
    })
}

fn handler_create_task(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let workspace_gid = optional_str(&args, "workspace_gid", "");
        let name = optional_str(&args, "name", "");
        if workspace_gid.is_empty() || name.is_empty() {
            return error_object("workspace_gid and name are required");
        }
        let notes = optional_str(&args, "notes", "");
        let project_gid = optional_str(&args, "project_gid", "");
        let assignee = optional_str(&args, "assignee", "");
        let due_on = optional_str(&args, "due_on", "");

        let mut body = Map::new();
        body.insert("workspace".to_string(), json!(workspace_gid));
        body.insert("name".to_string(), json!(name));
        if !notes.is_empty() {
            body.insert("notes".to_string(), json!(notes));
        }
        if !project_gid.is_empty() {
            body.insert("projects".to_string(), json!([project_gid]));
        }
        if !assignee.is_empty() {
            body.insert("assignee".to_string(), json!(assignee));
        }
        if !due_on.is_empty() {
            body.insert("due_on".to_string(), json!(due_on));
        }

        let data = write(&ctx, &token, HttpMethod::Post, "tasks", data_body(body)).await;
        if data.get("error").is_some() {
            return data;
        }
        let task = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "gid": get_or(&task, "gid", json!("")),
            "name": get_or(&task, "name", json!("")),
            "status": "created",
        })
    })
}

fn handler_search_tasks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let workspace_gid = optional_str(&args, "workspace_gid", "");
        let query_text = optional_str(&args, "query", "");
        if workspace_gid.is_empty() || query_text.is_empty() {
            return error_object("workspace_gid and query are required");
        }
        let limit = clamp(optional_i64(&args, "limit", 20), 1, 100);
        let query = vec![
            ("text".to_string(), query_text.clone()),
            ("limit".to_string(), limit.to_string()),
            (
                "opt_fields".to_string(),
                "name,completed,due_on".to_string(),
            ),
        ];
        let data = get(
            &ctx,
            &token,
            &format!("workspaces/{workspace_gid}/tasks/search"),
            query,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let tasks: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|task| {
                        json!({
                            "gid": get_or(task, "gid", json!("")),
                            "name": get_or(task, "name", json!("")),
                            "completed": get_or(task, "completed", json!(false)),
                            "due_on": get_or(task, "due_on", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"query": query_text, "tasks": tasks})
    })
}

fn handler_update_task(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let task_gid = optional_str(&args, "task_gid", "");
        if task_gid.is_empty() {
            return error_object("task_gid is required");
        }
        let name = optional_str(&args, "name", "");
        let notes = optional_str(&args, "notes", "");
        let due_on = optional_str(&args, "due_on", "");
        let assignee = optional_str(&args, "assignee", "");
        let completed = match args.get("completed") {
            Some(Value::Bool(flag)) => Some(*flag),
            Some(other) if !other.is_null() => Some(other.as_bool().unwrap_or(false)),
            _ => None,
        };

        let mut body = Map::new();
        if !name.is_empty() {
            body.insert("name".to_string(), json!(name));
        }
        if !notes.is_empty() {
            body.insert("notes".to_string(), json!(notes));
        }
        if let Some(completed) = completed {
            body.insert("completed".to_string(), json!(completed));
        }
        if !due_on.is_empty() {
            body.insert("due_on".to_string(), json!(due_on));
        }
        if !assignee.is_empty() {
            body.insert("assignee".to_string(), json!(assignee));
        }
        if body.is_empty() {
            return error_object("At least one field to update is required");
        }

        let data = write(
            &ctx,
            &token,
            HttpMethod::Put,
            &format!("tasks/{task_gid}"),
            data_body(body),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let task = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "gid": get_or(&task, "gid", json!("")),
            "name": get_or(&task, "name", json!("")),
            "completed": get_or(&task, "completed", json!(false)),
            "status": "updated",
        })
    })
}

fn handler_add_comment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let task_gid = optional_str(&args, "task_gid", "");
        let text = optional_str(&args, "text", "");
        if task_gid.is_empty() || text.is_empty() {
            return error_object("task_gid and text are required");
        }
        let mut body = Map::new();
        body.insert("text".to_string(), json!(text));
        let data = write(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("tasks/{task_gid}/stories"),
            data_body(body),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let story = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "gid": get_or(&story, "gid", json!("")),
            "text": text_prefix(story.get("text"), 500),
            "created_at": get_or(&story, "created_at", json!("")),
            "status": "created",
        })
    })
}

fn handler_create_subtask(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let parent_task_gid = optional_str(&args, "parent_task_gid", "");
        let name = optional_str(&args, "name", "");
        if parent_task_gid.is_empty() || name.is_empty() {
            return error_object("parent_task_gid and name are required");
        }
        let notes = optional_str(&args, "notes", "");
        let assignee = optional_str(&args, "assignee", "");
        let due_on = optional_str(&args, "due_on", "");

        let mut body = Map::new();
        body.insert("name".to_string(), json!(name));
        if !notes.is_empty() {
            body.insert("notes".to_string(), json!(notes));
        }
        if !assignee.is_empty() {
            body.insert("assignee".to_string(), json!(assignee));
        }
        if !due_on.is_empty() {
            body.insert("due_on".to_string(), json!(due_on));
        }

        let data = write(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("tasks/{parent_task_gid}/subtasks"),
            data_body(body),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let task = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "gid": get_or(&task, "gid", json!("")),
            "name": get_or(&task, "name", json!("")),
            "status": "created",
        })
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "asana_list_workspaces",
                "List all workspaces accessible to the authenticated user.",
                vec![],
            ),
            handler_list_workspaces,
        ),
        RegisteredTool::new(
            definition(
                "asana_list_projects",
                "List projects in an Asana workspace.",
                vec![
                    ParamDef::required("workspace_gid", "string"),
                    ParamDef::optional("limit", "integer", json!(50)),
                ],
            ),
            handler_list_projects,
        ),
        RegisteredTool::new(
            definition(
                "asana_list_tasks",
                "List tasks from Asana, filtered by project or assignee.",
                vec![
                    ParamDef::optional("project_gid", "string", json!("")),
                    ParamDef::optional("assignee", "string", json!("me")),
                    ParamDef::optional("workspace_gid", "string", json!("")),
                    ParamDef::optional("limit", "integer", json!(50)),
                ],
            ),
            handler_list_tasks,
        ),
        RegisteredTool::new(
            definition(
                "asana_get_task",
                "Get details of a specific Asana task.",
                vec![ParamDef::required("task_gid", "string")],
            ),
            handler_get_task,
        ),
        RegisteredTool::new(
            definition(
                "asana_create_task",
                "Create a new task in Asana.",
                vec![
                    ParamDef::required("workspace_gid", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::optional("notes", "string", json!("")),
                    ParamDef::optional("project_gid", "string", json!("")),
                    ParamDef::optional("assignee", "string", json!("")),
                    ParamDef::optional("due_on", "string", json!("")),
                ],
            ),
            handler_create_task,
        ),
        RegisteredTool::new(
            definition(
                "asana_search_tasks",
                "Search tasks in an Asana workspace.",
                vec![
                    ParamDef::required("workspace_gid", "string"),
                    ParamDef::required("query", "string"),
                    ParamDef::optional("limit", "integer", json!(20)),
                ],
            ),
            handler_search_tasks,
        ),
        RegisteredTool::new(
            definition(
                "asana_update_task",
                "Update an existing Asana task.",
                vec![
                    ParamDef::required("task_gid", "string"),
                    ParamDef::optional("name", "string", json!("")),
                    ParamDef::optional("notes", "string", json!("")),
                    ParamDef::optional("completed", "boolean", Value::Null),
                    ParamDef::optional("due_on", "string", json!("")),
                    ParamDef::optional("assignee", "string", json!("")),
                ],
            ),
            handler_update_task,
        ),
        RegisteredTool::new(
            definition(
                "asana_add_comment",
                "Add a comment (story) to an Asana task.",
                vec![
                    ParamDef::required("task_gid", "string"),
                    ParamDef::required("text", "string"),
                ],
            ),
            handler_add_comment,
        ),
        RegisteredTool::new(
            definition(
                "asana_create_subtask",
                "Create a subtask under an existing Asana task.",
                vec![
                    ParamDef::required("parent_task_gid", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::optional("notes", "string", json!("")),
                    ParamDef::optional("assignee", "string", json!("")),
                    ParamDef::optional("due_on", "string", json!("")),
                ],
            ),
            handler_create_subtask,
        ),
    ]
}
