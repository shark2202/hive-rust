//! Attio CRM records, lists, tasks and workspace members (15 actions).
//!
//! Trace: TOOL-07. Upstream:
//! `tools/src/aden_tools/tools/attio_tool/attio_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/attio.py` (`attio` → `ATTIO_API_KEY`).
//! Contract: `contracts/integration-tools.json` module `attio_tool`.
//!
//! Parity: every action calls `https://api.attio.com/v2` with
//! `Authorization: Bearer <key>`, `Content-Type`/`Accept: application/json`, a
//! 30 s timeout, the upstream nested `{"data": {"values": ...}}` /
//! `{"data": {...}}` bodies in key order, the `limit`/`offset` query order for
//! task listing, the `matching_attribute` query on the record upsert, and the
//! upstream projections (`.get("data", result)`, `total = len(data)`).
//!
//! Errors keep the upstream dictionaries: 204 → `{"success": true}`,
//! 401/403/429 texts, `Attio API error (HTTP <status>): <message|body>` for
//! other `status >= 400`, `Invalid filter_json: ...` / `Invalid sorts_json:
//! ...` for undecodable JSON strings, and `Request timed out` / `Network
//! error: <message>` for transport failures (the latter redacts the API key,
//! R-018).
//!
//! Known differences: `filter_json`/`sorts_json` parse errors carry Rust
//! `serde_json` text after the upstream prefix (ADR-003/R-036); an explicit
//! empty credential value means "not configured" with no environment
//! fallback (tests stay hermetic); missing required arguments return
//! `{"error": "<name> is required"}` rather than FastMCP's validation
//! envelope; and an undecodable success body returns
//! `{"error": "Invalid JSON response: ..."}` instead of raising.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "attio_tool";
/// Attio V2 API root.
pub const API_BASE: &str = "https://api.attio.com/v2";
/// Upstream request timeout (`httpx.request(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/attio.py`.
pub const CREDENTIAL_NAME: &str = "attio";
/// Environment variable backing the credential.
pub const ENV_VAR: &str = "ATTIO_API_KEY";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn api_key(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_VAR),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Attio credentials not configured",
        "help": "Set ATTIO_API_KEY environment variable or configure via credential store. Get an API key at https://attio.com/help/apps/other-apps/generating-an-api-key",
    })
}

fn headers(api_key: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {api_key}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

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

/// Upstream `"error" in result`.
fn is_error(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.contains_key("error"))
}

/// Python `len(value)` for the values these endpoints return.
fn python_len(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.len(),
        Value::Object(map) => map.len(),
        Value::String(text) => text.chars().count(),
        _ => 0,
    }
}

fn required_arg(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    match args.get(name) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(Value::Null) | None => Err(error_object(format!("{name} is required"))),
        Some(other) => Ok(other.to_string()),
    }
}

fn required_object(args: &Map<String, Value>, name: &str) -> Result<Value, Value> {
    match args.get(name) {
        Some(value @ Value::Object(_)) => Ok(value.clone()),
        _ => Err(error_object(format!("{name} is required"))),
    }
}

fn optional_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Parse an optional JSON-string argument (`filter_json`, `sorts_json`).
fn parse_json_arg(args: &Map<String, Value>, name: &str) -> Result<Option<Value>, Value> {
    match args.get(name) {
        Some(Value::String(text)) if !text.is_empty() => match serde_json::from_str(text) {
            Ok(value) => Ok(Some(value)),
            Err(error) => Err(error_object(format!("Invalid {name}: {error}"))),
        },
        _ => Ok(None),
    }
}

fn transport_error(error: HttpError, api_key: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let mut message = message;
            if !api_key.is_empty() {
                message = message.replace(api_key, "[REDACTED]");
            }
            error_object(format!("Network error: {message}"))
        }
    }
}

/// Upstream `_handle_response`.
fn handle_response(response: &HttpResponse) -> Value {
    match response.status {
        204 => json!({"success": true}),
        401 => error_object("Invalid or expired Attio API key"),
        403 => error_object("Insufficient permissions. Check your Attio API key scopes."),
        429 => error_object("Attio rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let detail = match serde_json::from_str::<Value>(&response.body) {
                Ok(Value::Object(map)) => map.get("message").map_or_else(
                    || response.body.clone(),
                    |message| match message {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    },
                ),
                _ => response.body.clone(),
            };
            error_object(format!("Attio API error (HTTP {status}): {detail}"))
        }
        _ => serde_json::from_str(&response.body)
            .unwrap_or_else(|error| error_object(format!("Invalid JSON response: {error}"))),
    }
}

async fn send(
    ctx: &ToolContext,
    api_key: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let request = HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers: headers(api_key),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => handle_response(&response),
        Err(error) => transport_error(error, api_key),
    }
}

/// Upstream `result.get("data", result)`.
fn project_data(result: Value) -> Value {
    if is_error(&result) {
        return result;
    }
    result.get("data").cloned().unwrap_or(result)
}

/// Upstream `{"<key>": result.get("data", []), "total": len(...)}`.
fn project_list(result: Value, key: &str) -> Value {
    if is_error(&result) {
        return result;
    }
    let data = result.get("data").cloned().unwrap_or_else(|| json!([]));
    let total = python_len(&data);
    let mut output = Map::new();
    output.insert(key.to_string(), data);
    output.insert("total".to_string(), json!(total));
    Value::Object(output)
}

/// Build the shared `{"limit", "offset"[, "filter"][, "sorts"]}` body.
fn query_body(args: &Map<String, Value>, filter: Option<Value>, sorts: Option<Value>) -> Value {
    let mut body = Map::new();
    body.insert("limit".to_string(), json!(optional_i64(args, "limit", 50)));
    body.insert("offset".to_string(), json!(optional_i64(args, "offset", 0)));
    if let Some(filter) = filter.filter(is_truthy) {
        body.insert("filter".to_string(), filter);
    }
    if let Some(sorts) = sorts.filter(is_truthy) {
        body.insert("sorts".to_string(), sorts);
    }
    Value::Object(body)
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

fn handler_record_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let object_handle = match required_arg(&args, "object_handle") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let filter = match parse_json_arg(&args, "filter_json") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let sorts = match parse_json_arg(&args, "sorts_json") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let body = query_body(&args, filter, sorts);
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/objects/{object_handle}/records/query"),
            Vec::new(),
            Some(body),
        )
        .await;
        project_list(result, "records")
    })
}

fn handler_record_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let object_handle = match required_arg(&args, "object_handle") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let record_id = match required_arg(&args, "record_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/objects/{object_handle}/records/{record_id}"),
            Vec::new(),
            None,
        )
        .await;
        project_data(result)
    })
}

fn handler_record_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let object_handle = match required_arg(&args, "object_handle") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let values = match required_object(&args, "values") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/objects/{object_handle}/records"),
            Vec::new(),
            Some(json!({"data": {"values": values}})),
        )
        .await;
        project_data(result)
    })
}

fn handler_record_update(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let object_handle = match required_arg(&args, "object_handle") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let record_id = match required_arg(&args, "record_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let values = match required_object(&args, "values") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Patch,
            &format!("/objects/{object_handle}/records/{record_id}"),
            Vec::new(),
            Some(json!({"data": {"values": values}})),
        )
        .await;
        project_data(result)
    })
}

fn handler_record_assert(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let object_handle = match required_arg(&args, "object_handle") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let matching_attribute = match required_arg(&args, "matching_attribute") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let values = match required_object(&args, "values") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Put,
            &format!("/objects/{object_handle}/records"),
            vec![("matching_attribute".to_string(), matching_attribute)],
            Some(json!({"data": {"values": values}})),
        )
        .await;
        project_data(result)
    })
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

fn handler_list_lists(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let _ = args;
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let result = send(&ctx, &api_key, HttpMethod::Get, "/lists", Vec::new(), None).await;
        project_list(result, "lists")
    })
}

fn handler_list_entries_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let list_id = match required_arg(&args, "list_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let filter = match parse_json_arg(&args, "filter_json") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let sorts = match parse_json_arg(&args, "sorts_json") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let body = query_body(&args, filter, sorts);
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/lists/{list_id}/entries/query"),
            Vec::new(),
            Some(body),
        )
        .await;
        project_list(result, "entries")
    })
}

fn handler_list_entry_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let list_id = match required_arg(&args, "list_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let parent_record_id = match required_arg(&args, "parent_record_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let parent_object =
            optional_string(&args, "parent_object").unwrap_or_else(|| "people".to_string());

        let mut data = Map::new();
        data.insert("parent_record_id".to_string(), json!(parent_record_id));
        data.insert("parent_object".to_string(), json!(parent_object));
        if let Some(entry_values) = args.get("entry_values").filter(|value| is_truthy(value)) {
            data.insert("entry_values".to_string(), entry_values.clone());
        }

        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/lists/{list_id}/entries"),
            Vec::new(),
            Some(json!({"data": Value::Object(data)})),
        )
        .await;
        project_data(result)
    })
}

fn handler_list_entry_delete(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let list_id = match required_arg(&args, "list_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let entry_id = match required_arg(&args, "entry_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        send(
            &ctx,
            &api_key,
            HttpMethod::Delete,
            &format!("/lists/{list_id}/entries/{entry_id}"),
            Vec::new(),
            None,
        )
        .await
    })
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

fn handler_task_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let content = match required_arg(&args, "content") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let mut data = Map::new();
        data.insert("content".to_string(), json!(content));
        data.insert("format".to_string(), json!("plaintext"));
        data.insert(
            "is_completed".to_string(),
            json!(optional_bool(&args, "is_completed", false)),
        );
        if let Some(linked) = args.get("linked_records").filter(|value| is_truthy(value)) {
            data.insert("linked_records".to_string(), linked.clone());
        }
        if let Some(assignees) = args.get("assignees").filter(|value| is_truthy(value)) {
            data.insert("assignees".to_string(), assignees.clone());
        }
        if let Some(deadline_at) =
            optional_string(&args, "deadline_at").filter(|value| !value.is_empty())
        {
            data.insert("deadline_at".to_string(), json!(deadline_at));
        }

        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            "/tasks",
            Vec::new(),
            Some(json!({"data": Value::Object(data)})),
        )
        .await;
        project_data(result)
    })
}

fn handler_task_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let query = vec![
            (
                "limit".to_string(),
                optional_i64(&args, "limit", 50).to_string(),
            ),
            (
                "offset".to_string(),
                optional_i64(&args, "offset", 0).to_string(),
            ),
        ];
        let result = send(&ctx, &api_key, HttpMethod::Get, "/tasks", query, None).await;
        project_list(result, "tasks")
    })
}

fn handler_task_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let task_id = match required_arg(&args, "task_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/tasks/{task_id}"),
            Vec::new(),
            None,
        )
        .await;
        project_data(result)
    })
}

fn handler_task_delete(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let task_id = match required_arg(&args, "task_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        send(
            &ctx,
            &api_key,
            HttpMethod::Delete,
            &format!("/tasks/{task_id}"),
            Vec::new(),
            None,
        )
        .await
    })
}

// ---------------------------------------------------------------------------
// Workspace members
// ---------------------------------------------------------------------------

fn handler_members_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let _ = args;
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            "/workspace_members",
            Vec::new(),
            None,
        )
        .await;
        project_list(result, "members")
    })
}

fn handler_member_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let member_id = match required_arg(&args, "member_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let result = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/workspace_members/{member_id}"),
            Vec::new(),
            None,
        )
        .await;
        project_data(result)
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "attio_record_list",
                "List and filter records within a specific Attio object.",
                vec![
                    ParamDef::required("object_handle", "string"),
                    optional("limit", "integer", json!(50)),
                    optional("offset", "integer", json!(0)),
                    optional("filter_json", "string", json!(null)),
                    optional("sorts_json", "string", json!(null)),
                ],
            ),
            handler_record_list,
        ),
        RegisteredTool::new(
            definition(
                "attio_record_get",
                "Get a specific Attio record by its ID.",
                vec![
                    ParamDef::required("object_handle", "string"),
                    ParamDef::required("record_id", "string"),
                ],
            ),
            handler_record_get,
        ),
        RegisteredTool::new(
            definition(
                "attio_record_create",
                "Create a new record in Attio.",
                vec![
                    ParamDef::required("object_handle", "string"),
                    ParamDef::required("values", "object"),
                ],
            ),
            handler_record_create,
        ),
        RegisteredTool::new(
            definition(
                "attio_record_update",
                "Update an existing Attio record. For multiselect attributes, new values are appended.",
                vec![
                    ParamDef::required("object_handle", "string"),
                    ParamDef::required("record_id", "string"),
                    ParamDef::required("values", "object"),
                ],
            ),
            handler_record_update,
        ),
        RegisteredTool::new(
            definition(
                "attio_record_assert",
                "Upsert a record. If a record matches the unique attribute, it updates; otherwise, it creates a new one.",
                vec![
                    ParamDef::required("object_handle", "string"),
                    ParamDef::required("matching_attribute", "string"),
                    ParamDef::required("values", "object"),
                ],
            ),
            handler_record_assert,
        ),
        RegisteredTool::new(
            definition(
                "attio_list_lists",
                "List all lists in the Attio workspace.",
                vec![],
            ),
            handler_list_lists,
        ),
        RegisteredTool::new(
            definition(
                "attio_list_entries_get",
                "List entries in a specific Attio list (e.g., a Sales Pipeline).",
                vec![
                    ParamDef::required("list_id", "string"),
                    optional("limit", "integer", json!(50)),
                    optional("offset", "integer", json!(0)),
                    optional("filter_json", "string", json!(null)),
                    optional("sorts_json", "string", json!(null)),
                ],
            ),
            handler_list_entries_get,
        ),
        RegisteredTool::new(
            definition(
                "attio_list_entry_create",
                "Add a record to a specific list (e.g., adding a person to a Sales Pipeline).",
                vec![
                    ParamDef::required("list_id", "string"),
                    ParamDef::required("parent_record_id", "string"),
                    optional("parent_object", "string", json!("people")),
                    optional("entry_values", "object", json!(null)),
                ],
            ),
            handler_list_entry_create,
        ),
        RegisteredTool::new(
            definition(
                "attio_list_entry_delete",
                "Remove an entry from a list.",
                vec![
                    ParamDef::required("list_id", "string"),
                    ParamDef::required("entry_id", "string"),
                ],
            ),
            handler_list_entry_delete,
        ),
        RegisteredTool::new(
            definition(
                "attio_task_create",
                "Create a task linked to specific records.",
                vec![
                    ParamDef::required("content", "string"),
                    optional("linked_records", "array", json!(null)),
                    optional("assignees", "array", json!(null)),
                    optional("deadline_at", "string", json!(null)),
                    optional("is_completed", "boolean", json!(false)),
                ],
            ),
            handler_task_create,
        ),
        RegisteredTool::new(
            definition(
                "attio_task_list",
                "List all tasks in the Attio workspace.",
                vec![
                    optional("limit", "integer", json!(50)),
                    optional("offset", "integer", json!(0)),
                ],
            ),
            handler_task_list,
        ),
        RegisteredTool::new(
            definition(
                "attio_task_get",
                "Get a task by its ID.",
                vec![ParamDef::required("task_id", "string")],
            ),
            handler_task_get,
        ),
        RegisteredTool::new(
            definition(
                "attio_task_delete",
                "Delete a task.",
                vec![ParamDef::required("task_id", "string")],
            ),
            handler_task_delete,
        ),
        RegisteredTool::new(
            definition(
                "attio_members_list",
                "List all members in the Attio workspace for assignment purposes.",
                vec![],
            ),
            handler_members_list,
        ),
        RegisteredTool::new(
            definition(
                "attio_member_get",
                "Get a workspace member by ID.",
                vec![ParamDef::required("member_id", "string")],
            ),
            handler_member_get,
        ),
    ]
}
