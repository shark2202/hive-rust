//! Notion pages, databases, blocks and search (13 actions).
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/notion_tool/notion_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/notion.py` (`notion` →
//! `NOTION_API_TOKEN`). Contract: `contracts/integration-tools.json` module
//! `notion_tool`.
//!
//! Parity: requests go to `https://api.notion.com/v1` with the upstream
//! headers (`Authorization: Bearer <token>`, `Notion-Version: 2022-06-28`,
//! `Content-Type: application/json`), a 30 s timeout and the upstream
//! `page_size` clamps (`1..=100`). Responses are projected exactly as upstream
//! (search results, simplified page properties, database schemas, block
//! children). Errors keep the upstream dictionaries: 401/403/404/429 texts,
//! `Notion API error <status>: <body[:500]>`, `Request to Notion timed out`
//! and `Notion request failed: <message>`.
//!
//! Known differences: the `account` parameter is accepted but not routed (the
//! credential adapter only exposes `get(name)`), so the `notion` credential is
//! used for every account; a success body that is not JSON reports the serde
//! parse message instead of Python's `JSONDecodeError` repr; and a valid
//! `properties_json` that is not a JSON object returns an explicit error
//! instead of raising an uncaught `TypeError` upstream (R-011).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "notion_tool";
/// Notion API root.
pub const API_BASE: &str = "https://api.notion.com/v1";
/// Pinned Notion API version header.
pub const NOTION_VERSION: &str = "2022-06-28";
/// Upstream request timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Block types accepted by `notion_update_block` / `notion_append_blocks`,
/// in the upstream enum declaration order.
pub const BLOCK_TYPES: &[&str] = &[
    "paragraph",
    "heading_1",
    "heading_2",
    "heading_3",
    "bulleted_list_item",
    "numbered_list_item",
    "to_do",
    "quote",
    "callout",
];

fn token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get("notion") {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var("NOTION_API_TOKEN")
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "NOTION_API_TOKEN not set",
        "help": "Create an integration at https://www.notion.so/my-integrations",
    })
}

fn headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {token}")),
        ("Notion-Version", NOTION_VERSION.to_string()),
        ("Content-Type", "application/json".to_string()),
    ]
}

/// Map a transport failure onto the upstream `except` dictionaries.
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Notion timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Notion request failed: {message}"))
        }
    }
}

/// Python slicing by character (R-013).
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

async fn request(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let http_request = HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers: headers(token)
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    let response = match ctx.http.send(http_request).await {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    match response.status {
        401 => error_object("Unauthorized. Check your Notion integration token."),
        403 => error_object("Forbidden. Ensure the page/database is shared with the integration."),
        404 => error_object("Not found. The page or database may not exist or not be shared."),
        429 => error_object("Rate limited. Try again shortly."),
        status if status != 200 && status != 201 => error_object(format!(
            "Notion API error {status}: {}",
            truncate(&response.body, 500)
        )),
        _ => match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(error) => error_object(format!("Notion request failed: {error}")),
        },
    }
}

fn string_field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn string_or_empty(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `"".join(p.get("text", {}).get("content", "") for p in parts)`.
fn join_text(parts: Option<&Value>) -> String {
    let Some(items) = parts.and_then(Value::as_array) else {
        return String::new();
    };
    items
        .iter()
        .map(|part| {
            part.get("text")
                .and_then(|text| text.get("content"))
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
        .collect()
}

/// Upstream `_extract_title`.
fn extract_title(properties: &Value) -> String {
    let Some(map) = properties.as_object() else {
        return String::new();
    };
    for property in map.values() {
        if property.get("type").and_then(Value::as_str) == Some("title") {
            return join_text(property.get("title"));
        }
    }
    String::new()
}

/// Python `max(1, min(value, upper))`.
fn clamp_page_size(value: i64, upper: i64) -> i64 {
    value.clamp(1, upper)
}

/// Upstream `archived` handling: `if archived is not None`.
fn optional_flag(args: &Map<String, Value>, name: &str) -> Option<bool> {
    match args.get(name) {
        Some(Value::Bool(flag)) => Some(*flag),
        Some(Value::String(text)) => Some(text.eq_ignore_ascii_case("true")),
        _ => None,
    }
}

/// Parse a JSON string argument; a decode failure keeps the upstream text.
fn parse_json_arg(text: &str, error_message: &str) -> Result<Value, Value> {
    serde_json::from_str(text).map_err(|_| error_object(error_message))
}

/// Merge `extra` into `target`, mirroring `dict.update`.
fn merge_object(target: &mut Map<String, Value>, extra: Value) -> Result<(), Value> {
    match extra {
        Value::Object(map) => {
            target.extend(map);
            Ok(())
        }
        _ => Err(error_object("properties_json must be a JSON object")),
    }
}

/// Python `repr(str)` for the invalid `block_type` message.
fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character == quote => {
                out.push('\\');
                out.push(character);
            }
            character if (character as u32) < 0x20 || character as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", character as u32));
            }
            character => out.push(character),
        }
    }
    out.push(quote);
    out
}

fn invalid_block_type(block_type: &str) -> Value {
    let mut names: Vec<&str> = BLOCK_TYPES.to_vec();
    names.sort_unstable();
    json!({
        "error": format!("Invalid block_type: {}", python_repr(block_type)),
        "help": format!("Must be one of: {}", names.join(", ")),
    })
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let query = optional_str(&args, "query", "");
        let filter_type = optional_str(&args, "filter_type", "");
        let page_size = clamp_page_size(optional_i64(&args, "page_size", 20), 100);

        let mut body = Map::new();
        body.insert("page_size".into(), json!(page_size));
        if !query.is_empty() {
            body.insert("query".into(), json!(query));
        }
        if filter_type == "page" || filter_type == "database" {
            body.insert(
                "filter".into(),
                json!({"property": "object", "value": filter_type}),
            );
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Post,
            "/search",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let results: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let object = string_field(item, "object");
                        let title = match object.as_str() {
                            "page" => extract_title(item.get("properties").unwrap_or(&json!({}))),
                            "database" => join_text(item.get("title")),
                            _ => String::new(),
                        };
                        json!({
                            "id": string_field(item, "id"),
                            "object": object,
                            "title": title,
                            "url": string_field(item, "url"),
                            "created_time": string_field(item, "created_time"),
                            "last_edited_time": string_field(item, "last_edited_time"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "results": results,
            "count": results.len(),
            "has_more": data.get("has_more").cloned().unwrap_or_else(|| json!(false)),
        })
    })
}

fn handler_get_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(page_id) = required_str(&args, "page_id") else {
            return error_object("page_id is required");
        };
        if page_id.is_empty() {
            return error_object("page_id is required");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("/pages/{page_id}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let empty = json!({});
        let properties = data.get("properties").unwrap_or(&empty);
        let title = extract_title(properties);

        let mut simple_props = Map::new();
        if let Some(map) = properties.as_object() {
            for (name, property) in map {
                let ptype = string_field(property, "type");
                let value = match ptype.as_str() {
                    "title" => json!(title),
                    "rich_text" => json!(join_text(property.get("rich_text"))),
                    "select" => {
                        let selected = property.get("select").filter(|value| !value.is_null());
                        json!(string_or_empty(
                            selected.and_then(|value| value.get("name"))
                        ))
                    }
                    "multi_select" => {
                        let names: Vec<Value> = property
                            .get("multi_select")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|item| json!(string_field(item, "name")))
                                    .collect()
                            })
                            .unwrap_or_default();
                        Value::Array(names)
                    }
                    "number" => property.get("number").cloned().unwrap_or(Value::Null),
                    "checkbox" => property
                        .get("checkbox")
                        .cloned()
                        .unwrap_or_else(|| json!(false)),
                    "date" => {
                        let date = property.get("date").filter(|value| !value.is_null());
                        json!(string_or_empty(date.and_then(|value| value.get("start"))))
                    }
                    "status" => {
                        let status = property.get("status").filter(|value| !value.is_null());
                        json!(string_or_empty(status.and_then(|value| value.get("name"))))
                    }
                    _ => continue,
                };
                simple_props.insert(name.clone(), value);
            }
        }

        json!({
            "id": string_field(&data, "id"),
            "title": title,
            "url": string_field(&data, "url"),
            "archived": data.get("archived").cloned().unwrap_or_else(|| json!(false)),
            "properties": simple_props,
            "created_time": string_field(&data, "created_time"),
            "last_edited_time": string_field(&data, "last_edited_time"),
        })
    })
}

fn handler_create_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(title) = required_str(&args, "title") else {
            return error_object("title is required");
        };
        if title.is_empty() {
            return error_object("title is required");
        }
        let parent_database_id = optional_str(&args, "parent_database_id", "");
        let parent_page_id = optional_str(&args, "parent_page_id", "");
        let title_property = optional_str(&args, "title_property", "");
        let properties_json = optional_str(&args, "properties_json", "");
        let content = optional_str(&args, "content", "");

        if parent_database_id.is_empty() && parent_page_id.is_empty() {
            return error_object("Provide parent_database_id or parent_page_id");
        }
        if !parent_database_id.is_empty() && !parent_page_id.is_empty() {
            return error_object(
                "Provide only one of parent_database_id or parent_page_id, not both",
            );
        }

        let mut body = Map::new();
        if !parent_database_id.is_empty() {
            if title_property.is_empty() {
                return error_object(
                    "title_property is required when using parent_database_id. Use notion_get_database to find the title column name.",
                );
            }
            body.insert("parent".into(), json!({"database_id": parent_database_id}));
            let mut properties = Map::new();
            properties.insert(
                title_property,
                json!({"title": [{"text": {"content": title}}]}),
            );
            if !properties_json.is_empty() {
                let extra =
                    match parse_json_arg(&properties_json, "properties_json is not valid JSON") {
                        Ok(value) => value,
                        Err(error) => return error,
                    };
                if let Err(error) = merge_object(&mut properties, extra) {
                    return error;
                }
            }
            body.insert("properties".into(), Value::Object(properties));
        } else {
            body.insert("parent".into(), json!({"page_id": parent_page_id}));
            body.insert(
                "properties".into(),
                json!({"title": {"title": [{"text": {"content": title}}]}}),
            );
        }

        if !content.is_empty() {
            body.insert(
                "children".into(),
                json!([{
                    "object": "block",
                    "type": "paragraph",
                    "paragraph": {"rich_text": [{"type": "text", "text": {"content": content}}]},
                }]),
            );
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Post,
            "/pages",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "url": string_field(&data, "url"),
            "status": "created",
        })
    })
}

fn handler_query_database(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(database_id) = required_str(&args, "database_id") else {
            return error_object("database_id is required");
        };
        if database_id.is_empty() {
            return error_object("database_id is required");
        }
        let filter_json = optional_str(&args, "filter_json", "");
        let sorts_json = optional_str(&args, "sorts_json", "");
        let start_cursor = optional_str(&args, "start_cursor", "");
        let page_size = clamp_page_size(optional_i64(&args, "page_size", 50), 100);

        let mut body = Map::new();
        body.insert("page_size".into(), json!(page_size));
        if !filter_json.is_empty() {
            let filter = match parse_json_arg(&filter_json, "filter_json is not valid JSON") {
                Ok(value) => value,
                Err(error) => return error,
            };
            body.insert("filter".into(), filter);
        }
        if !sorts_json.is_empty() {
            let sorts = match parse_json_arg(&sorts_json, "sorts_json is not valid JSON") {
                Ok(value) => value,
                Err(error) => return error,
            };
            body.insert("sorts".into(), sorts);
        }
        if !start_cursor.is_empty() {
            body.insert("start_cursor".into(), json!(start_cursor));
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/databases/{database_id}/query"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let pages: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let empty = json!({});
                        let properties = item.get("properties").unwrap_or(&empty);
                        json!({
                            "id": string_field(item, "id"),
                            "title": extract_title(properties),
                            "url": string_field(item, "url"),
                            "created_time": string_field(item, "created_time"),
                            "last_edited_time": string_field(item, "last_edited_time"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "pages": pages,
            "count": pages.len(),
            "has_more": data.get("has_more").cloned().unwrap_or_else(|| json!(false)),
            "next_cursor": data.get("next_cursor").cloned().unwrap_or(Value::Null),
        })
    })
}

fn handler_get_database(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(database_id) = required_str(&args, "database_id") else {
            return error_object("database_id is required");
        };
        if database_id.is_empty() {
            return error_object("database_id is required");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("/databases/{database_id}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let mut properties = Map::new();
        if let Some(map) = data.get("properties").and_then(Value::as_object) {
            for (name, property) in map {
                properties.insert(
                    name.clone(),
                    json!({
                        "type": string_field(property, "type"),
                        "id": string_field(property, "id"),
                    }),
                );
            }
        }

        json!({
            "id": string_field(&data, "id"),
            "title": join_text(data.get("title")),
            "url": string_field(&data, "url"),
            "properties": properties,
            "created_time": string_field(&data, "created_time"),
            "last_edited_time": string_field(&data, "last_edited_time"),
        })
    })
}

fn handler_create_database(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let parent_page_id = required_str(&args, "parent_page_id").unwrap_or_default();
        let title = required_str(&args, "title").unwrap_or_default();
        if parent_page_id.is_empty() || title.is_empty() {
            return error_object("parent_page_id and title are required");
        }
        let properties_json = optional_str(&args, "properties_json", "");

        let mut properties = Map::new();
        properties.insert("Name".into(), json!({"title": {}}));
        if !properties_json.is_empty() {
            let extra = match parse_json_arg(&properties_json, "properties_json is not valid JSON")
            {
                Ok(value) => value,
                Err(error) => return error,
            };
            if let Err(error) = merge_object(&mut properties, extra) {
                return error;
            }
        }

        let body = json!({
            "parent": {"type": "page_id", "page_id": parent_page_id},
            "title": [{"type": "text", "text": {"content": title}}],
            "properties": properties,
        });
        let data = request(
            &ctx,
            &token,
            HttpMethod::Post,
            "/databases",
            Vec::new(),
            Some(body),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "url": string_field(&data, "url"),
            "status": "created",
        })
    })
}

fn handler_update_database(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(database_id) = required_str(&args, "database_id") else {
            return error_object("database_id is required");
        };
        if database_id.is_empty() {
            return error_object("database_id is required");
        }
        let title = optional_str(&args, "title", "");
        let properties_json = optional_str(&args, "properties_json", "");
        let archived = optional_flag(&args, "archived");

        let mut body = Map::new();
        if !title.is_empty() {
            body.insert(
                "title".into(),
                json!([{"type": "text", "text": {"content": title}}]),
            );
        }
        if !properties_json.is_empty() {
            let properties =
                match parse_json_arg(&properties_json, "properties_json is not valid JSON") {
                    Ok(value) => value,
                    Err(error) => return error,
                };
            body.insert("properties".into(), properties);
        }
        if let Some(archived) = archived {
            body.insert("archived".into(), json!(archived));
        }
        if body.is_empty() {
            return error_object("No updates provided. Set title, properties_json, or archived.");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/databases/{database_id}"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "url": string_field(&data, "url"),
            "status": "updated",
        })
    })
}

fn handler_update_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(page_id) = required_str(&args, "page_id") else {
            return error_object("page_id is required");
        };
        if page_id.is_empty() {
            return error_object("page_id is required");
        }
        let properties_json = optional_str(&args, "properties_json", "");
        let archived = optional_flag(&args, "archived");

        let mut body = Map::new();
        if !properties_json.is_empty() {
            let properties =
                match parse_json_arg(&properties_json, "properties_json is not valid JSON") {
                    Ok(value) => value,
                    Err(error) => return error,
                };
            body.insert("properties".into(), properties);
        }
        if let Some(archived) = archived {
            body.insert("archived".into(), json!(archived));
        }
        if body.is_empty() {
            return error_object("No updates provided. Set properties_json or archived.");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/pages/{page_id}"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "url": string_field(&data, "url"),
            "status": "updated",
        })
    })
}

fn handler_get_block_children(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(block_id) = required_str(&args, "block_id") else {
            return error_object("block_id is required");
        };
        if block_id.is_empty() {
            return error_object("block_id is required");
        }
        let page_size = clamp_page_size(optional_i64(&args, "page_size", 50), 100);

        let data = request(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("/blocks/{block_id}/children"),
            vec![("page_size".to_string(), page_size.to_string())],
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let blocks: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let block_type = string_field(item, "type");
                        let mut block = Map::new();
                        block.insert("id".into(), json!(string_field(item, "id")));
                        block.insert("type".into(), json!(block_type));
                        block.insert(
                            "has_children".into(),
                            item.get("has_children")
                                .cloned()
                                .unwrap_or_else(|| json!(false)),
                        );
                        let empty = json!({});
                        let type_data = item.get(&block_type).unwrap_or(&empty);
                        let rich_text = type_data.get("rich_text");
                        if rich_text
                            .and_then(Value::as_array)
                            .is_some_and(|items| !items.is_empty())
                        {
                            block.insert("text".into(), json!(join_text(rich_text)));
                        }
                        Value::Object(block)
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "blocks": blocks,
            "count": blocks.len(),
            "has_more": data.get("has_more").cloned().unwrap_or_else(|| json!(false)),
        })
    })
}

fn handler_get_block(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(block_id) = required_str(&args, "block_id") else {
            return error_object("block_id is required");
        };
        if block_id.is_empty() {
            return error_object("block_id is required");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("/blocks/{block_id}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let block_type = string_field(&data, "type");
        let mut result = Map::new();
        result.insert("id".into(), json!(string_field(&data, "id")));
        result.insert("type".into(), json!(block_type));
        result.insert(
            "has_children".into(),
            data.get("has_children")
                .cloned()
                .unwrap_or_else(|| json!(false)),
        );
        result.insert(
            "archived".into(),
            data.get("archived")
                .cloned()
                .unwrap_or_else(|| json!(false)),
        );
        result.insert(
            "created_time".into(),
            json!(string_field(&data, "created_time")),
        );
        result.insert(
            "last_edited_time".into(),
            json!(string_field(&data, "last_edited_time")),
        );
        let empty = json!({});
        let type_data = data.get(&block_type).unwrap_or(&empty);
        let rich_text = type_data.get("rich_text");
        if rich_text
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
        {
            result.insert("text".into(), json!(join_text(rich_text)));
        }
        Value::Object(result)
    })
}

fn handler_update_block(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(block_id) = required_str(&args, "block_id") else {
            return error_object("block_id is required");
        };
        if block_id.is_empty() {
            return error_object("block_id is required");
        }
        let content = optional_str(&args, "content", "");
        let block_type = optional_str(&args, "block_type", "");
        let archived = optional_flag(&args, "archived");

        let mut body = Map::new();
        if !content.is_empty() {
            if block_type.is_empty() {
                return error_object(
                    "block_type is required when setting content. Use notion_get_block to find the type.",
                );
            }
            if !BLOCK_TYPES.contains(&block_type.as_str()) {
                return invalid_block_type(&block_type);
            }
            body.insert(
                block_type,
                json!({"rich_text": [{"type": "text", "text": {"content": content}}]}),
            );
        }
        if let Some(archived) = archived {
            body.insert("archived".into(), json!(archived));
        }
        if body.is_empty() {
            return error_object("No updates provided. Set content or archived.");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/blocks/{block_id}"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "type": string_field(&data, "type"),
            "status": "updated",
        })
    })
}

fn handler_delete_block(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let Ok(block_id) = required_str(&args, "block_id") else {
            return error_object("block_id is required");
        };
        if block_id.is_empty() {
            return error_object("block_id is required");
        }

        let data = request(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!("/blocks/{block_id}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "status": "deleted",
        })
    })
}

fn handler_append_blocks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let block_id = required_str(&args, "block_id").unwrap_or_default();
        let content = required_str(&args, "content").unwrap_or_default();
        if block_id.is_empty() || content.is_empty() {
            return error_object("block_id and content are required");
        }
        let block_type = optional_str(&args, "block_type", "paragraph");
        if !BLOCK_TYPES.contains(&block_type.as_str()) {
            return invalid_block_type(&block_type);
        }

        let lines: Vec<&str> = content
            .split('\n')
            .filter(|line| !line.trim().is_empty())
            .collect();
        if lines.is_empty() {
            return error_object("content is empty after stripping blank lines");
        }
        if lines.len() > 100 {
            return error_object("Too many blocks. Notion API allows max 100 per request.");
        }

        let children: Vec<Value> = lines
            .iter()
            .map(|line| {
                let mut block_type_data = Map::new();
                block_type_data.insert(
                    "rich_text".into(),
                    json!([{"type": "text", "text": {"content": line}}]),
                );
                if block_type == "to_do" {
                    block_type_data.insert("checked".into(), json!(false));
                }
                let mut block = Map::new();
                block.insert("object".into(), json!("block"));
                block.insert("type".into(), json!(block_type));
                block.insert(block_type.clone(), Value::Object(block_type_data));
                Value::Object(block)
            })
            .collect();

        let data = request(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/blocks/{block_id}/children"),
            Vec::new(),
            Some(json!({"children": children})),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "block_id": block_id,
            "blocks_added": children.len(),
            "status": "appended",
        })
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "notion_search",
                "Search Notion pages and databases.",
                vec![
                    ParamDef::optional("query", "string", json!("")),
                    ParamDef::optional("filter_type", "string", json!("")),
                    ParamDef::optional("page_size", "integer", json!(20)),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_search,
        ),
        RegisteredTool::new(
            definition(
                "notion_get_page",
                "Get a Notion page by ID.",
                vec![
                    ParamDef::required("page_id", "string"),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_get_page,
        ),
        RegisteredTool::new(
            definition(
                "notion_create_page",
                "Create a new page in a Notion database or as a child of another page.",
                vec![
                    ParamDef::required("title", "string"),
                    ParamDef::optional("parent_database_id", "string", json!("")),
                    ParamDef::optional("parent_page_id", "string", json!("")),
                    ParamDef::optional("title_property", "string", json!("")),
                    ParamDef::optional("properties_json", "string", json!("")),
                    ParamDef::optional("content", "string", json!("")),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_create_page,
        ),
        RegisteredTool::new(
            definition(
                "notion_query_database",
                "Query rows/pages from a Notion database.",
                vec![
                    ParamDef::required("database_id", "string"),
                    ParamDef::optional("filter_json", "string", json!("")),
                    ParamDef::optional("sorts_json", "string", json!("")),
                    ParamDef::optional("start_cursor", "string", json!("")),
                    ParamDef::optional("page_size", "integer", json!(50)),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_query_database,
        ),
        RegisteredTool::new(
            definition(
                "notion_get_database",
                "Get a Notion database schema.",
                vec![
                    ParamDef::required("database_id", "string"),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_get_database,
        ),
        RegisteredTool::new(
            definition(
                "notion_create_database",
                "Create a new database as a child of an existing page.",
                vec![
                    ParamDef::required("parent_page_id", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::optional("properties_json", "string", json!("")),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_create_database,
        ),
        RegisteredTool::new(
            definition(
                "notion_update_database",
                "Update a database's title, properties, or archive it.",
                vec![
                    ParamDef::required("database_id", "string"),
                    ParamDef::optional("title", "string", json!("")),
                    ParamDef::optional("properties_json", "string", json!("")),
                    ParamDef::optional("archived", "boolean", json!(null)),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_update_database,
        ),
        RegisteredTool::new(
            definition(
                "notion_update_page",
                "Update a Notion page's properties.",
                vec![
                    ParamDef::required("page_id", "string"),
                    ParamDef::optional("properties_json", "string", json!("")),
                    ParamDef::optional("archived", "boolean", json!(null)),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_update_page,
        ),
        RegisteredTool::new(
            definition(
                "notion_get_block_children",
                "Get child blocks (content) of a page or block.",
                vec![
                    ParamDef::required("block_id", "string"),
                    ParamDef::optional("page_size", "integer", json!(50)),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_get_block_children,
        ),
        RegisteredTool::new(
            definition(
                "notion_get_block",
                "Retrieve a single block by ID.",
                vec![
                    ParamDef::required("block_id", "string"),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_get_block,
        ),
        RegisteredTool::new(
            definition(
                "notion_update_block",
                "Update a block's content or archive it.",
                vec![
                    ParamDef::required("block_id", "string"),
                    ParamDef::optional("content", "string", json!("")),
                    ParamDef::optional("block_type", "string", json!("")),
                    ParamDef::optional("archived", "boolean", json!(null)),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_update_block,
        ),
        RegisteredTool::new(
            definition(
                "notion_delete_block",
                "Delete a block (moves to trash).",
                vec![
                    ParamDef::required("block_id", "string"),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_delete_block,
        ),
        RegisteredTool::new(
            definition(
                "notion_append_blocks",
                "Append content blocks to a page or block.",
                vec![
                    ParamDef::required("block_id", "string"),
                    ParamDef::required("content", "string"),
                    ParamDef::optional("block_type", "string", json!("paragraph")),
                    ParamDef::optional("account", "string", json!("")),
                ],
            ),
            handler_append_blocks,
        ),
    ]
}
