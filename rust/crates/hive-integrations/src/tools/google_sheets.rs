//! Google Sheets API v4 (10 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/google_sheets_tool/google_sheets_tool.py`.
//! Credentials: `tools/src/aden_tools/credentials/email.py` (`google` ->
//! `GOOGLE_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `google_sheets_tool`. Go reference: none (`go_hive` has no Sheets
//! integration); Python is the parity source.
//!
//! Parity: `https://sheets.googleapis.com/v4/spreadsheets` with
//! `Authorization: Bearer <token>`, `Content-Type`/`Accept: application/json`,
//! a 30 s timeout, upstream query order (`includeGridData`,
//! `valueRenderOption`, `valueInputOption`), upstream bodies in insertion
//! order (`properties`, `values`, `valueInputOption`+`data`, `ranges`,
//! `addSheet`/`deleteSheet` requests) and the raw parsed API response (these
//! actions do no field projection). `values` accepts a 2-D JSON string exactly
//! like upstream (`json.loads`), and the status table matches
//! `_handle_response`: 401/403/404/429 texts and
//! `Google Sheets API error (HTTP <status>): <error.message|body>`.
//!
//! Known differences: the `workspace_id`/`account`/`agent_id`/`session_id`
//! tracking parameters are accepted and ignored (upstream ignores them too).
//! Upstream lets an invalid success body raise; this port returns
//! `{"error": "Invalid JSON response: ..."}` (R-021). Transport messages are
//! sanitised like `_sanitize_error` but carry no Python exception class name
//! (R-036); the access token is always redacted (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "google_sheets_tool";
/// Google Sheets API v4 root.
pub const API_BASE: &str = "https://sheets.googleapis.com/v4/spreadsheets";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/email.py`.
pub const CREDENTIAL_NAME: &str = "google";
/// Environment variable backing the OAuth access token.
pub const ENV_VAR: &str = "GOOGLE_ACCESS_TOKEN";

// ---------------------------------------------------------------------------
// Credentials and transport
// ---------------------------------------------------------------------------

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
        "error": "Google Sheets credentials not configured",
        "help": "Set GOOGLE_ACCESS_TOKEN environment variable or configure 'google' via credential store",
    })
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn request(
    token: &str,
    method: HttpMethod,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> HttpRequest {
    HttpRequest {
        method,
        url,
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

/// `response_data.get("error", {}).get("message", response.text)` for status
/// >= 400.
fn error_detail(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(value) => match value.get("error") {
            Some(Value::Object(_)) => {
                match value.get("error").and_then(|error| error.get("message")) {
                    Some(message) => py_str(message),
                    None => body.to_string(),
                }
            }
            _ => body.to_string(),
        },
        Err(_) => body.to_string(),
    }
}

/// Upstream `_handle_response`.
fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid or expired Google Sheets access token"),
        403 => error_object("Insufficient permissions. Check your Google API scopes."),
        404 => error_object("Spreadsheet or range not found"),
        429 => error_object("Google API rate limit exceeded. Try again later."),
        status if status >= 400 => error_object(format!(
            "Google Sheets API error (HTTP {status}): {}",
            error_detail(body)
        )),
        _ => match serde_json::from_str::<Value>(body) {
            Ok(value) => value,
            Err(_) => error_object(format!("Invalid JSON response: {body}")),
        },
    }
}

/// Python `text[:200]` by characters (R-013).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Upstream `_sanitize_error` with the access token redacted (R-018).
fn sanitize_error(message: &str, token: &str) -> String {
    let message = message.replace(token, "[REDACTED]");
    if message.contains("Bearer") || message.contains("Authorization") {
        "Request failed (details redacted for security)".to_string()
    } else if message.chars().count() > 200 {
        format!("{}...", truncate(&message, 200))
    } else {
        message
    }
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => error_object(format!(
            "Network error: {}",
            sanitize_error(&message, token)
        )),
    }
}

async fn send(ctx: &ToolContext, request: HttpRequest, token: &str) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

/// Python `type(value).__name__` for the upstream `values` message.
fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Upstream `values` handling: a list is used as-is, a string is parsed as
/// JSON, everything else reports the Python type name.
fn values_argument(args: &Map<String, Value>) -> Result<Value, Value> {
    let Some(raw) = args.get("values") else {
        return Err(error_object("Missing required argument: 'values'"));
    };
    let parsed = match raw {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) => value,
            Err(_) => return Err(error_object("values is not valid JSON")),
        },
        other => other.clone(),
    };
    if parsed.is_array() {
        Ok(parsed)
    } else {
        Err(error_object(format!(
            "values must be a 2D list or JSON string, got {}",
            python_type_name(&parsed)
        )))
    }
}

fn required_array(args: &Map<String, Value>, name: &str) -> Result<Value, Value> {
    match args.get(name) {
        Some(value @ Value::Array(_)) => Ok(value.clone()),
        _ => Err(error_object(format!("Missing required argument: '{name}'"))),
    }
}

fn required_i64(args: &Map<String, Value>, name: &str) -> Result<i64, Value> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .ok_or_else(|| error_object(format!("Missing required argument: '{name}'"))),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| error_object(format!("Missing required argument: '{name}'"))),
        _ => Err(error_object(format!("Missing required argument: '{name}'"))),
    }
}

fn optional_string_array(args: &Map<String, Value>, name: &str) -> Option<Vec<Value>> {
    match args.get(name) {
        Some(Value::Array(items)) => Some(items.iter().map(|item| json!(py_str(item))).collect()),
        _ => None,
    }
}

/// Python `str(value)` for a JSON scalar.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_get_spreadsheet(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let mut query = Vec::new();
        if optional_bool(&args, "include_grid_data", false) {
            query.push(("includeGridData".to_string(), "true".to_string()));
        }
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Get,
                format!("{API_BASE}/{spreadsheet_id}"),
                query,
                None,
            ),
            &token,
        )
        .await
    })
}

fn handler_create_spreadsheet(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("Missing required argument: 'title'");
        };
        let mut body = Map::new();
        body.insert("properties".to_string(), json!({"title": title}));
        if let Some(sheet_titles) = optional_string_array(&args, "sheet_titles")
            && !sheet_titles.is_empty()
        {
            body.insert(
                "sheets".to_string(),
                Value::Array(
                    sheet_titles
                        .iter()
                        .map(|title| json!({"properties": {"title": title}}))
                        .collect(),
                ),
            );
        }
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                API_BASE.to_string(),
                Vec::new(),
                Some(Value::Object(body)),
            ),
            &token,
        )
        .await
    })
}

fn handler_get_values(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let Ok(range_name) = required_str(&args, "range_name") else {
            return error_object("Missing required argument: 'range_name'");
        };
        let query = vec![(
            "valueRenderOption".to_string(),
            optional_str(&args, "value_render_option", "FORMATTED_VALUE"),
        )];
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Get,
                format!("{API_BASE}/{spreadsheet_id}/values/{range_name}"),
                query,
                None,
            ),
            &token,
        )
        .await
    })
}

fn handler_update_values(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        // Upstream checks credentials before parsing `values`.
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let Ok(range_name) = required_str(&args, "range_name") else {
            return error_object("Missing required argument: 'range_name'");
        };
        let values = match values_argument(&args) {
            Ok(values) => values,
            Err(error) => return error,
        };
        let query = vec![(
            "valueInputOption".to_string(),
            optional_str(&args, "value_input_option", "USER_ENTERED"),
        )];
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Put,
                format!("{API_BASE}/{spreadsheet_id}/values/{range_name}"),
                query,
                Some(json!({"values": values})),
            ),
            &token,
        )
        .await
    })
}

fn handler_append_values(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let Ok(range_name) = required_str(&args, "range_name") else {
            return error_object("Missing required argument: 'range_name'");
        };
        let values = match values_argument(&args) {
            Ok(values) => values,
            Err(error) => return error,
        };
        let query = vec![(
            "valueInputOption".to_string(),
            optional_str(&args, "value_input_option", "USER_ENTERED"),
        )];
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                format!("{API_BASE}/{spreadsheet_id}/values/{range_name}:append"),
                query,
                Some(json!({"values": values})),
            ),
            &token,
        )
        .await
    })
}

fn handler_clear_values(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let Ok(range_name) = required_str(&args, "range_name") else {
            return error_object("Missing required argument: 'range_name'");
        };
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                format!("{API_BASE}/{spreadsheet_id}/values/{range_name}:clear"),
                Vec::new(),
                None,
            ),
            &token,
        )
        .await
    })
}

fn handler_batch_update_values(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let data = match required_array(&args, "data") {
            Ok(data) => data,
            Err(error) => return error,
        };
        let body = json!({
            "valueInputOption": optional_str(&args, "value_input_option", "USER_ENTERED"),
            "data": data,
        });
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                format!("{API_BASE}/{spreadsheet_id}/values:batchUpdate"),
                Vec::new(),
                Some(body),
            ),
            &token,
        )
        .await
    })
}

fn handler_batch_clear_values(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let ranges = match required_array(&args, "ranges") {
            Ok(ranges) => ranges,
            Err(error) => return error,
        };
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                format!("{API_BASE}/{spreadsheet_id}/values:batchClear"),
                Vec::new(),
                Some(json!({"ranges": ranges})),
            ),
            &token,
        )
        .await
    })
}

fn handler_add_sheet(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("Missing required argument: 'title'");
        };
        let body = json!({
            "requests": [{
                "addSheet": {
                    "properties": {
                        "title": title,
                        "gridProperties": {
                            "rowCount": optional_i64(&args, "row_count", 1000),
                            "columnCount": optional_i64(&args, "column_count", 26),
                        },
                    }
                }
            }],
        });
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                format!("{API_BASE}/{spreadsheet_id}:batchUpdate"),
                Vec::new(),
                Some(body),
            ),
            &token,
        )
        .await
    })
}

fn handler_delete_sheet(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(spreadsheet_id) = required_str(&args, "spreadsheet_id") else {
            return error_object("Missing required argument: 'spreadsheet_id'");
        };
        let sheet_id = match required_i64(&args, "sheet_id") {
            Ok(sheet_id) => sheet_id,
            Err(error) => return error,
        };
        let body = json!({"requests": [{"deleteSheet": {"sheetId": sheet_id}}]});
        send(
            &ctx,
            request(
                &token,
                HttpMethod::Post,
                format!("{API_BASE}/{spreadsheet_id}:batchUpdate"),
                Vec::new(),
                Some(body),
            ),
            &token,
        )
        .await
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn tracking(name: &'static str) -> ParamDef {
    ParamDef::optional(name, "string", Value::Null)
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "google_sheets_get_spreadsheet",
                "Get Google Sheets spreadsheet metadata.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::optional("include_grid_data", "boolean", json!(false)),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_get_spreadsheet,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_create_spreadsheet",
                "Create a new Google Sheets spreadsheet.",
                vec![
                    ParamDef::required("title", "string"),
                    ParamDef::optional("sheet_titles", "array", Value::Null),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_create_spreadsheet,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_get_values",
                "Get values from a Google Sheets range.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("range_name", "string"),
                    ParamDef::optional("value_render_option", "string", json!("FORMATTED_VALUE")),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_get_values,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_update_values",
                "Update values in a Google Sheets range.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("range_name", "string"),
                    ParamDef::required("values", "array"),
                    ParamDef::optional("value_input_option", "string", json!("USER_ENTERED")),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_update_values,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_append_values",
                "Append values to a Google Sheets range.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("range_name", "string"),
                    ParamDef::required("values", "array"),
                    ParamDef::optional("value_input_option", "string", json!("USER_ENTERED")),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_append_values,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_clear_values",
                "Clear values in a Google Sheets range.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("range_name", "string"),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_clear_values,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_batch_update_values",
                "Batch update multiple ranges in a Google Sheets spreadsheet.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("data", "array"),
                    ParamDef::optional("value_input_option", "string", json!("USER_ENTERED")),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_batch_update_values,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_batch_clear_values",
                "Batch clear multiple ranges in a Google Sheets spreadsheet.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("ranges", "array"),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_batch_clear_values,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_add_sheet",
                "Add a new sheet/tab to a Google Sheets spreadsheet.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::optional("row_count", "integer", json!(1000)),
                    ParamDef::optional("column_count", "integer", json!(26)),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_add_sheet,
        ),
        RegisteredTool::new(
            definition(
                "google_sheets_delete_sheet",
                "Delete a sheet/tab from a Google Sheets spreadsheet.",
                vec![
                    ParamDef::required("spreadsheet_id", "string"),
                    ParamDef::required("sheet_id", "integer"),
                    tracking("workspace_id"),
                    tracking("account"),
                    tracking("agent_id"),
                    tracking("session_id"),
                ],
            ),
            handler_delete_sheet,
        ),
    ]
}
