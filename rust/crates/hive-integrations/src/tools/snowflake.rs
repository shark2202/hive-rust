//! Snowflake SQL REST API v2.
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/snowflake_tool/snowflake_tool.py` (3 actions).
//! Credentials: `tools/src/aden_tools/credentials/snowflake.py`
//! (`snowflake_account` → `SNOWFLAKE_ACCOUNT`,
//! `snowflake_token` → `SNOWFLAKE_TOKEN`). Go structural reference:
//! `go_hive/go-hive/internal/tools/integrations/data/snowflake.go`. Contract:
//! `contracts/integration-tools.json` (`snowflake_tool`).
//!
//! Parity: posts to
//! `https://{account}.snowflakecomputing.com/api/v2/statements` with the
//! upstream headers (`Authorization: Bearer <token>`, JSON content/accept,
//! `hive_tools/1.0` user agent, `X-Snowflake-Authorization-Token-Type` default
//! `OAUTH`) and the same body order (`statement`, `timeout`, then the optional
//! `database`, `schema`, `warehouse`). Synchronous `200` results are projected
//! to `statement_handle`/`status`/`num_rows`/`columns`/`rows`/`truncated`
//! (100-row cap), `202` reports a running statement, and other statuses return
//! `HTTP <status>: <body[:500]>`. Timeouts are `max(timeout + 10, 30)` seconds;
//! status/cancel requests use 30 seconds.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "snowflake_tool";
/// Upstream result row cap (`rows[:100]`).
pub const MAX_ROWS: usize = 100;
/// Timeout for status and cancel requests (`httpx... timeout=30`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
const MIN_QUERY_TIMEOUT: u64 = 30;
const TIMEOUT_GRACE: u64 = 10;
const MAX_BODY: usize = 500;

fn credential(ctx: &ToolContext, name: &str, env_name: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env_name)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn env_trimmed(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

/// Request headers for the Snowflake REST API.
type Headers = Vec<(&'static str, String)>;

/// Resolve `(base_url, headers)`, or the upstream configuration error.
fn config(ctx: &ToolContext) -> Result<(String, Headers), Value> {
    let account = credential(ctx, "snowflake_account", "SNOWFLAKE_ACCOUNT")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let token = credential(ctx, "snowflake_token", "SNOWFLAKE_TOKEN")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let (Some(account), Some(token)) = (account, token) else {
        return Err(json!({
            "error": "SNOWFLAKE_ACCOUNT and SNOWFLAKE_TOKEN are required",
            "help": "Set SNOWFLAKE_ACCOUNT and SNOWFLAKE_TOKEN environment variables",
        }));
    };
    let mut token_type = env_trimmed("SNOWFLAKE_TOKEN_TYPE");
    if token_type.is_empty() {
        token_type = "OAUTH".to_string();
    }
    let base_url = format!("https://{account}.snowflakecomputing.com/api/v2/statements");
    let headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
        ("User-Agent", "hive_tools/1.0".to_string()),
        ("X-Snowflake-Authorization-Token-Type", token_type),
    ];
    Ok((base_url, headers))
}

/// Upstream `_format_results`.
fn format_results(data: &Value) -> Value {
    let object = data.as_object();
    let meta = object
        .and_then(|object| object.get("resultSetMetaData"))
        .and_then(Value::as_object);
    let columns: Vec<Value> = meta
        .and_then(|meta| meta.get("rowType"))
        .and_then(Value::as_array)
        .map(|row_type| {
            row_type
                .iter()
                .map(|column| column.get("name").cloned().unwrap_or(Value::Null))
                .collect()
        })
        .unwrap_or_default();
    let empty = Vec::new();
    let rows = object
        .and_then(|object| object.get("data"))
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let num_rows = meta
        .and_then(|meta| meta.get("numRows"))
        .cloned()
        .unwrap_or_else(|| json!(rows.len()));
    json!({
        "statement_handle": object
            .and_then(|object| object.get("statementHandle"))
            .cloned()
            .unwrap_or(Value::Null),
        "status": "complete",
        "num_rows": num_rows,
        "columns": columns,
        "rows": rows.iter().take(MAX_ROWS).cloned().collect::<Vec<_>>(),
        "truncated": rows.len() > MAX_ROWS,
    })
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn http_error(status: u16, body: &str) -> Value {
    error_object(format!("HTTP {status}: {}", truncate(body, MAX_BODY)))
}

fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Snowflake timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Snowflake request failed: {message}"))
        }
    }
}

fn parse_object(body: &str) -> Result<Value, Value> {
    match serde_json::from_str::<Value>(body) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err(error_object("Snowflake API error: invalid JSON response")),
    }
}

fn object_value<'a>(payload: &'a Value, name: &str) -> Option<&'a Value> {
    payload.as_object().and_then(|object| object.get(name))
}

async fn execute_sql(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (base_url, headers) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(statement) = required_str(args, "statement") else {
        return error_object("statement is required");
    };
    if statement.trim().is_empty() {
        return error_object("statement is required");
    }
    let timeout = optional_i64(args, "timeout", 60);

    let mut body = Map::new();
    body.insert("statement".to_string(), json!(statement));
    body.insert("timeout".to_string(), json!(timeout));
    let database = optional_str(args, "database", "");
    let database = if database.is_empty() {
        env_trimmed("SNOWFLAKE_DATABASE")
    } else {
        database
    };
    if !database.is_empty() {
        body.insert("database".to_string(), json!(database));
    }
    let schema = optional_str(args, "schema", "");
    let schema = if schema.is_empty() {
        env_trimmed("SNOWFLAKE_SCHEMA")
    } else {
        schema
    };
    if !schema.is_empty() {
        body.insert("schema".to_string(), json!(schema));
    }
    let warehouse = optional_str(args, "warehouse", "");
    let warehouse = if warehouse.is_empty() {
        env_trimmed("SNOWFLAKE_WAREHOUSE")
    } else {
        warehouse
    };
    if !warehouse.is_empty() {
        body.insert("warehouse".to_string(), json!(warehouse));
    }

    let request_timeout =
        Duration::from_secs((timeout.max(0) as u64 + TIMEOUT_GRACE).max(MIN_QUERY_TIMEOUT));
    let response = match ctx
        .http
        .send(HttpRequest::post(
            base_url,
            &headers,
            Value::Object(body).to_string(),
            request_timeout,
        ))
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };

    match response.status {
        200 => match parse_object(&response.body) {
            Ok(data) => format_results(&data),
            Err(error) => error,
        },
        202 => match parse_object(&response.body) {
            Ok(data) => json!({
                "statement_handle": object_value(&data, "statementHandle").cloned().unwrap_or(Value::Null),
                "status": "running",
                "message": object_value(&data, "message")
                    .and_then(Value::as_str)
                    .unwrap_or("Asynchronous execution in progress"),
            }),
            Err(error) => error,
        },
        status => http_error(status, &response.body),
    }
}

async fn get_statement_status(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (base_url, headers) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(handle) = required_str(args, "statement_handle") else {
        return error_object("statement_handle is required");
    };
    if handle.is_empty() {
        return error_object("statement_handle is required");
    }
    let url = format!("{base_url}/{handle}");
    let response = match ctx.http.get(&url, &[], &headers, TIMEOUT).await {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };

    match response.status {
        200 => match parse_object(&response.body) {
            Ok(data) => format_results(&data),
            Err(error) => error,
        },
        202 => match parse_object(&response.body) {
            Ok(data) => json!({
                "statement_handle": object_value(&data, "statementHandle").cloned().unwrap_or(Value::Null),
                "status": "running",
                "message": object_value(&data, "message")
                    .and_then(Value::as_str)
                    .unwrap_or("Still executing"),
            }),
            Err(error) => error,
        },
        422 => match parse_object(&response.body) {
            Ok(data) => json!({
                "statement_handle": object_value(&data, "statementHandle").cloned().unwrap_or(Value::Null),
                "status": "error",
                "message": object_value(&data, "message")
                    .and_then(Value::as_str)
                    .unwrap_or("Query failed"),
            }),
            Err(error) => error,
        },
        status => http_error(status, &response.body),
    }
}

async fn cancel_statement(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (base_url, headers) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(handle) = required_str(args, "statement_handle") else {
        return error_object("statement_handle is required");
    };
    if handle.is_empty() {
        return error_object("statement_handle is required");
    }
    let url = format!("{base_url}/{handle}/cancel");
    let response = match ctx
        .http
        .send(HttpRequest::post(url, &headers, "", TIMEOUT))
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status == 200 {
        json!({"result": "cancelled", "statement_handle": handle})
    } else {
        http_error(response.status, &response.body)
    }
}

fn handler_execute_sql(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { execute_sql(&ctx, &args).await })
}

fn handler_get_statement_status(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_statement_status(&ctx, &args).await })
}

fn handler_cancel_statement(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { cancel_statement(&ctx, &args).await })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "snowflake_execute_sql",
                "Execute a SQL statement on Snowflake and return results.",
                vec![
                    ParamDef::required("statement", "string"),
                    ParamDef::optional("database", "string", json!("")),
                    ParamDef::optional("schema", "string", json!("")),
                    ParamDef::optional("warehouse", "string", json!("")),
                    ParamDef::optional("timeout", "integer", json!(60)),
                ],
            ),
            handler_execute_sql,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "snowflake_get_statement_status",
                "Check the status of a Snowflake SQL statement and fetch results.",
                vec![ParamDef::required("statement_handle", "string")],
            ),
            handler_get_statement_status,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "snowflake_cancel_statement",
                "Cancel a running Snowflake SQL statement.",
                vec![ParamDef::required("statement_handle", "string")],
            ),
            handler_cancel_statement,
        ),
    ]
}
