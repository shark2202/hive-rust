//! Airtable Web API (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/airtable_tool/airtable_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/airtable.py` (`airtable_pat` ->
//! `AIRTABLE_PAT`). Contract: `contracts/integration-tools.json` module
//! `airtable_tool`. Go reference (structure only):
//! `go_hive/go-hive/internal/tools/integrations/shapes_airtable.go`.
//!
//! Parity: `https://api.airtable.com/v0`, `Authorization: Bearer <PAT>` and
//! `Content-Type: application/json`, a 30 s timeout, upstream query order
//! (`maxRecords`, `filterByFormula`, `sort[0][field]`, `sort[0][direction]`,
//! `fields[i]`; `records[]` repeated for DELETE), upstream bodies (records +
//! optional `typecast`), `HTTP <status>: <body[:500]>` for status >= 400 and
//! the upstream projections (`count`/`records`, `has_more`/`offset`,
//! `result`/`count`, `deleted_ids`, base/schema/collaborator shapes).
//!
//! Known differences: upstream reads `AIRTABLE_PAT` directly from the process
//! environment; this port honours the credential-store key `airtable_pat`
//! first (the registered credential) and falls back to the environment.
//! Upstream lets `httpx` exceptions and invalid success JSON escape; this port
//! returns `{"error": ...}` objects (R-021), with the PAT redacted (R-018).
//! `r["id"]` lookups return `null` instead of raising `KeyError` when the API
//! omits the field.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "airtable_tool";
/// Airtable Web API root.
pub const BASE_URL: &str = "https://api.airtable.com/v0";
/// Upstream timeout (`httpx` calls with `timeout=30`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/airtable.py`.
pub const CREDENTIAL_NAME: &str = "airtable_pat";
/// Environment variable backing the personal access token.
pub const ENV_VAR: &str = "AIRTABLE_PAT";

// ---------------------------------------------------------------------------
// Credentials and transport
// ---------------------------------------------------------------------------

/// Personal access token: credential adapter first, environment fallback.
///
/// An explicit empty adapter value means "not configured" and does not fall
/// through to the environment (keeps tests hermetic).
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
        "error": "AIRTABLE_PAT is required",
        "help": "Set AIRTABLE_PAT env var with your Airtable personal access token",
    })
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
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

/// Python `text[:limit]` by characters (R-013).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Upstream `_get`/`_post`/`_patch`/`_delete` response handling.
fn handle(status: u16, body: &str) -> Result<Value, Value> {
    if status >= 400 {
        return Err(error_object(format!(
            "HTTP {status}: {}",
            truncate(body, 500)
        )));
    }
    serde_json::from_str(body).map_err(|_| error_object(format!("Invalid JSON response: {body}")))
}

/// Transport failure with the PAT redacted (R-018).
fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Request failed: {message}"))
        }
    }
}

async fn send(ctx: &ToolContext, request: HttpRequest, token: &str) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => match handle(response.status, &response.body) {
            Ok(value) => value,
            Err(error) => error,
        },
        Err(error) => transport_error(error, token),
    }
}

/// Python `data.get(key, default)` for object responses.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

fn records_list(data: &Value) -> Vec<Value> {
    data.get("records")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn record_projection(record: &Value) -> Value {
    json!({
        "id": get_or(record, "id", Value::Null),
        "fields": get_or(record, "fields", json!({})),
        "created_time": get_or(record, "createdTime", Value::Null),
    })
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_records(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        let table_name = optional_str(&args, "table_name", "");
        if base_id.is_empty() || table_name.is_empty() {
            return error_object("base_id and table_name are required");
        }

        let max_records = optional_i64(&args, "max_records", 100);
        let mut params: Vec<(String, String)> =
            vec![("maxRecords".to_string(), max_records.to_string())];
        let filter_formula = optional_str(&args, "filter_formula", "");
        if !filter_formula.is_empty() {
            params.push(("filterByFormula".to_string(), filter_formula));
        }
        let sort_field = optional_str(&args, "sort_field", "");
        if !sort_field.is_empty() {
            params.push(("sort[0][field]".to_string(), sort_field));
            params.push((
                "sort[0][direction]".to_string(),
                optional_str(&args, "sort_direction", "asc"),
            ));
        }
        let fields = optional_str(&args, "fields", "");
        if !fields.is_empty() {
            for (index, field) in fields.split(',').enumerate() {
                params.push((format!("fields[{index}]"), field.trim().to_string()));
            }
        }

        let url = format!("{BASE_URL}/{base_id}/{table_name}");
        let data = send(
            &ctx,
            request(&token, HttpMethod::Get, url, params, None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let records = records_list(&data);
        let mut result = Map::new();
        result.insert("count".to_string(), json!(records.len()));
        result.insert(
            "records".to_string(),
            Value::Array(records.iter().map(record_projection).collect()),
        );
        if let Some(offset) = data.get("offset") {
            result.insert("has_more".to_string(), json!(true));
            result.insert("offset".to_string(), offset.clone());
        }
        Value::Object(result)
    })
}

fn handler_get_record(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        let table_name = optional_str(&args, "table_name", "");
        let record_id = optional_str(&args, "record_id", "");
        if base_id.is_empty() || table_name.is_empty() || record_id.is_empty() {
            return error_object("base_id, table_name, and record_id are required");
        }

        let url = format!("{BASE_URL}/{base_id}/{table_name}/{record_id}");
        let data = send(
            &ctx,
            request(&token, HttpMethod::Get, url, Vec::new(), None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({
            "id": get_or(&data, "id", Value::Null),
            "fields": get_or(&data, "fields", json!({})),
            "created_time": get_or(&data, "createdTime", Value::Null),
        })
    })
}

/// Shared `records` parsing for create/update.
fn parse_records(records: &str) -> Result<Value, Value> {
    let parsed = serde_json::from_str::<Value>(records)
        .map_err(|_| error_object("records must be valid JSON"))?;
    match parsed {
        Value::Array(items) if !items.is_empty() => {
            if items.len() > 10 {
                Err(error_object("maximum 10 records per request"))
            } else {
                Ok(Value::Array(items))
            }
        }
        _ => Err(error_object("records must be a non-empty JSON array")),
    }
}

fn write_records(
    args: Map<String, Value>,
    ctx: &ToolContext,
    method: HttpMethod,
    result_label: &'static str,
) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        let table_name = optional_str(&args, "table_name", "");
        let raw_records = optional_str(&args, "records", "");
        if base_id.is_empty() || table_name.is_empty() || raw_records.is_empty() {
            return error_object("base_id, table_name, and records are required");
        }
        let records = match parse_records(&raw_records) {
            Ok(records) => records,
            Err(error) => return error,
        };
        let typecast = optional_bool(&args, "typecast", false);
        let mut body = Map::new();
        body.insert("records".to_string(), records);
        if typecast {
            body.insert("typecast".to_string(), json!(true));
        }

        let url = format!("{BASE_URL}/{base_id}/{table_name}");
        let data = send(
            &ctx,
            request(&token, method, url, Vec::new(), Some(Value::Object(body))),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let created = records_list(&data);
        json!({
            "result": result_label,
            "count": created.len(),
            "records": created
                .iter()
                .map(|record| json!({
                    "id": get_or(record, "id", Value::Null),
                    "fields": get_or(record, "fields", json!({})),
                }))
                .collect::<Vec<_>>(),
        })
    })
}

fn handler_create_records(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    write_records(args, ctx, HttpMethod::Post, "created")
}

fn handler_update_records(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    write_records(args, ctx, HttpMethod::Patch, "updated")
}

fn handler_list_bases(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let _ = &args;
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let url = format!("{BASE_URL}/meta/bases");
        let data = send(
            &ctx,
            request(&token, HttpMethod::Get, url, Vec::new(), None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let bases = data
            .get("bases")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({
            "count": bases.len(),
            "bases": bases
                .iter()
                .map(|base| json!({
                    "id": get_or(base, "id", Value::Null),
                    "name": get_or(base, "name", Value::Null),
                    "permission_level": get_or(base, "permissionLevel", Value::Null),
                }))
                .collect::<Vec<_>>(),
        })
    })
}

fn handler_get_base_schema(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        if base_id.is_empty() {
            return error_object("base_id is required");
        }
        let url = format!("{BASE_URL}/meta/bases/{base_id}/tables");
        let data = send(
            &ctx,
            request(&token, HttpMethod::Get, url, Vec::new(), None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let tables = data
            .get("tables")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({
            "count": tables.len(),
            "tables": tables
                .iter()
                .map(|table| json!({
                    "id": get_or(table, "id", Value::Null),
                    "name": get_or(table, "name", Value::Null),
                    "fields": table
                        .get("fields")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|field| json!({
                            "id": get_or(field, "id", Value::Null),
                            "name": get_or(field, "name", Value::Null),
                            "type": get_or(field, "type", Value::Null),
                        }))
                        .collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
        })
    })
}

fn handler_delete_records(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        let table_name = optional_str(&args, "table_name", "");
        let record_ids = optional_str(&args, "record_ids", "");
        if base_id.is_empty() || table_name.is_empty() || record_ids.is_empty() {
            return error_object("base_id, table_name, and record_ids are required");
        }
        let ids: Vec<String> = record_ids
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        if ids.len() > 10 {
            return error_object("maximum 10 records per request");
        }

        let url = format!("{BASE_URL}/{base_id}/{table_name}");
        let params: Vec<(String, String)> = ids
            .iter()
            .map(|id| ("records[]".to_string(), id.clone()))
            .collect();
        let data = send(
            &ctx,
            request(&token, HttpMethod::Delete, url, params, None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let deleted = records_list(&data);
        json!({
            "result": "deleted",
            "count": deleted.len(),
            "deleted_ids": deleted
                .iter()
                .filter(|record| record.get("deleted").is_some_and(is_truthy))
                .map(|record| get_or(record, "id", json!("")))
                .collect::<Vec<_>>(),
        })
    })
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

fn handler_search_records(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        let table_name = optional_str(&args, "table_name", "");
        let field_name = optional_str(&args, "field_name", "");
        let search_value = optional_str(&args, "search_value", "");
        if base_id.is_empty()
            || table_name.is_empty()
            || field_name.is_empty()
            || search_value.is_empty()
        {
            return error_object("base_id, table_name, field_name, and search_value are required");
        }

        let escaped = search_value.replace('"', "\\\"");
        let formula = format!("FIND(LOWER(\"{escaped}\"), LOWER({{{field_name}}}))");
        let params = vec![
            ("filterByFormula".to_string(), formula),
            (
                "maxRecords".to_string(),
                optional_i64(&args, "max_records", 100).to_string(),
            ),
        ];

        let url = format!("{BASE_URL}/{base_id}/{table_name}");
        let data = send(
            &ctx,
            request(&token, HttpMethod::Get, url, params, None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let records = records_list(&data);
        json!({
            "count": records.len(),
            "records": records.iter().map(record_projection).collect::<Vec<_>>(),
        })
    })
}

fn handler_list_collaborators(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let base_id = optional_str(&args, "base_id", "");
        if base_id.is_empty() {
            return error_object("base_id is required");
        }
        let url = format!("{BASE_URL}/meta/bases/{base_id}/collaborators");
        let data = send(
            &ctx,
            request(&token, HttpMethod::Get, url, Vec::new(), None),
            &token,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let collaborators = data
            .get("collaborators")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({
            "count": collaborators.len(),
            "collaborators": collaborators
                .iter()
                .map(|collaborator| json!({
                    "user_id": get_or(collaborator, "userId", json!("")),
                    "email": get_or(collaborator, "email", json!("")),
                    "permission_level": get_or(collaborator, "permissionLevel", json!("")),
                }))
                .collect::<Vec<_>>(),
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
                "airtable_list_records",
                "List records from an Airtable table.",
                vec![
                    ParamDef::required("base_id", "string"),
                    ParamDef::required("table_name", "string"),
                    ParamDef::optional("filter_formula", "string", json!("")),
                    ParamDef::optional("sort_field", "string", json!("")),
                    ParamDef::optional("sort_direction", "string", json!("asc")),
                    ParamDef::optional("max_records", "integer", json!(100)),
                    ParamDef::optional("fields", "string", json!("")),
                ],
            ),
            handler_list_records,
        ),
        RegisteredTool::new(
            definition(
                "airtable_get_record",
                "Get a single record from an Airtable table.",
                vec![
                    ParamDef::required("base_id", "string"),
                    ParamDef::required("table_name", "string"),
                    ParamDef::required("record_id", "string"),
                ],
            ),
            handler_get_record,
        ),
        RegisteredTool::new(
            definition(
                "airtable_create_records",
                "Create records in an Airtable table (up to 10 per request).",
                vec![
                    ParamDef::required("base_id", "string"),
                    ParamDef::required("table_name", "string"),
                    ParamDef::required("records", "string"),
                    ParamDef::optional("typecast", "boolean", json!(false)),
                ],
            ),
            handler_create_records,
        ),
        RegisteredTool::new(
            definition(
                "airtable_update_records",
                "Update records in an Airtable table (up to 10 per request).",
                vec![
                    ParamDef::required("base_id", "string"),
                    ParamDef::required("table_name", "string"),
                    ParamDef::required("records", "string"),
                    ParamDef::optional("typecast", "boolean", json!(false)),
                ],
            ),
            handler_update_records,
        ),
        RegisteredTool::new(
            definition(
                "airtable_list_bases",
                "List all Airtable bases accessible with the current token.",
                vec![],
            ),
            handler_list_bases,
        ),
        RegisteredTool::new(
            definition(
                "airtable_get_base_schema",
                "Get the schema (tables and fields) for an Airtable base.",
                vec![ParamDef::required("base_id", "string")],
            ),
            handler_get_base_schema,
        ),
        RegisteredTool::new(
            definition(
                "airtable_delete_records",
                "Delete records from an Airtable table (up to 10 per request).",
                vec![
                    ParamDef::required("base_id", "string"),
                    ParamDef::required("table_name", "string"),
                    ParamDef::required("record_ids", "string"),
                ],
            ),
            handler_delete_records,
        ),
        RegisteredTool::new(
            definition(
                "airtable_search_records",
                "Search records by matching a field value using an Airtable formula.",
                vec![
                    ParamDef::required("base_id", "string"),
                    ParamDef::required("table_name", "string"),
                    ParamDef::required("field_name", "string"),
                    ParamDef::required("search_value", "string"),
                    ParamDef::optional("max_records", "integer", json!(100)),
                ],
            ),
            handler_search_records,
        ),
        RegisteredTool::new(
            definition(
                "airtable_list_collaborators",
                "List collaborators who have access to an Airtable base.",
                vec![ParamDef::required("base_id", "string")],
            ),
            handler_list_collaborators,
        ),
    ]
}
