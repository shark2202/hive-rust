//! Confluence wiki and knowledge management (8 actions).
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/confluence_tool/confluence_tool.py`.
//! Credentials: `tools/src/aden_tools/credentials/confluence.py`
//! (`confluence_domain`, `confluence_email`, `confluence_token` →
//! `CONFLUENCE_DOMAIN`, `CONFLUENCE_EMAIL`, `CONFLUENCE_API_TOKEN`).
//! Contract: `contracts/integration-tools.json` module `confluence_tool`.
//!
//! Parity: REST calls to `<base>/wiki/api/v2` (base = the configured domain,
//! keeping an explicit `https://` scheme) with Basic auth
//! (`base64(email:token)`), `Content-Type`/`Accept: application/json`, a 30 s
//! timeout, the upstream `limit` clamps (`1..=250`, search `1..=50`) and the
//! CQL construction. Errors keep the upstream dictionaries: 401/404 texts,
//! `Confluence API error <status>: <body[:500]>`, `Request to Confluence
//! timed out` and `Confluence request failed: <message>`; `204` or an empty
//! body maps to `{"status": "ok"}`.
//!
//! Known differences: a success body that is not JSON reports the serde parse
//! message instead of Python's `JSONDecodeError` repr.

use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "confluence_tool";
/// Upstream request timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

fn lookup(ctx: &ToolContext, name: &str, env: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env).ok().filter(|value| !value.is_empty()),
    }
}

fn credentials(ctx: &ToolContext) -> Option<(String, String, String)> {
    Some((
        lookup(ctx, "confluence_domain", "CONFLUENCE_DOMAIN")?,
        lookup(ctx, "confluence_email", "CONFLUENCE_EMAIL")?,
        lookup(ctx, "confluence_token", "CONFLUENCE_API_TOKEN")?,
    ))
}

fn auth_error() -> Value {
    json!({
        "error": "CONFLUENCE_DOMAIN, CONFLUENCE_EMAIL, and CONFLUENCE_API_TOKEN not set",
        "help": "Generate an API token at https://id.atlassian.com/manage/api-tokens",
    })
}

/// Upstream `_base_url`: an explicit `https://` domain is kept (trailing `/`
/// stripped); otherwise `https://` is prepended.
pub fn base_url(domain: &str) -> String {
    if domain.starts_with("https://") {
        domain.trim_end_matches('/').to_string()
    } else {
        format!("https://{domain}")
    }
}

fn auth_header(email: &str, token: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{email}:{token}"));
    format!("Basic {encoded}")
}

fn headers(email: &str, token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", auth_header(email, token)),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
    ]
}

/// Python slicing by character (R-013).
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Confluence timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Confluence request failed: {message}"))
        }
    }
}

async fn request(
    ctx: &ToolContext,
    email: &str,
    token: &str,
    method: HttpMethod,
    url: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let http_request = HttpRequest {
        method,
        url: url.to_string(),
        query,
        headers: headers(email, token)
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
        401 => error_object("Unauthorized. Check your Confluence credentials."),
        404 => error_object("Not found"),
        status if status != 200 && status != 201 && status != 204 => error_object(format!(
            "Confluence API error {status}: {}",
            truncate(&response.body, 500)
        )),
        // Parity: upstream checks the empty body before status 204.
        _ if response.body.is_empty() || response.status == 204 => json!({"status": "ok"}),
        _ => match serde_json::from_str(&response.body) {
            Ok(value) => value,
            Err(error) => error_object(format!("Confluence request failed: {error}")),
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

fn object_or_empty(value: Option<&Value>) -> Value {
    match value {
        Some(value) if value.is_object() => value.clone(),
        _ => json!({}),
    }
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_list_spaces(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let limit = optional_i64(&args, "limit", 25).clamp(1, 250);

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/wiki/api/v2/spaces", base_url(&domain)),
            vec![("limit".to_string(), limit.to_string())],
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let spaces: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|space| {
                        json!({
                            "id": string_field(space, "id"),
                            "key": string_field(space, "key"),
                            "name": string_field(space, "name"),
                            "type": string_field(space, "type"),
                            "status": string_field(space, "status"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"spaces": spaces, "count": spaces.len()})
    })
}

fn handler_list_pages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let space_id = optional_str(&args, "space_id", "");
        let title = optional_str(&args, "title", "");
        let limit = optional_i64(&args, "limit", 25).clamp(1, 250);

        let mut params = vec![("limit".to_string(), limit.to_string())];
        if !title.is_empty() {
            params.push(("title".to_string(), title));
        }
        let path = if space_id.is_empty() {
            "/wiki/api/v2/pages".to_string()
        } else {
            format!("/wiki/api/v2/spaces/{space_id}/pages")
        };

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}{path}", base_url(&domain)),
            params,
            None,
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
                    .map(|page| {
                        let version = object_or_empty(page.get("version"));
                        json!({
                            "id": string_field(page, "id"),
                            "title": string_field(page, "title"),
                            "space_id": string_field(page, "spaceId"),
                            "status": string_field(page, "status"),
                            "version": version.get("number").cloned().unwrap_or_else(|| json!(0)),
                            "created_at": string_field(page, "createdAt"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"pages": pages, "count": pages.len()})
    })
}

fn handler_get_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(page_id) = required_str(&args, "page_id") else {
            return error_object("page_id is required");
        };
        if page_id.is_empty() {
            return error_object("page_id is required");
        }
        let body_format = optional_str(&args, "body_format", "storage");

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/wiki/api/v2/pages/{page_id}", base_url(&domain)),
            vec![("body-format".to_string(), body_format.clone())],
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let version = object_or_empty(data.get("version"));
        let body = object_or_empty(data.get("body"));
        let mut body_content = String::new();
        for format in [body_format.as_str(), "storage", "view"] {
            if let Some(entry) = body.get(format) {
                body_content = entry
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                break;
            }
        }
        if body_content.chars().count() > 5000 {
            body_content = format!("{}... (truncated)", truncate(&body_content, 5000));
        }

        json!({
            "id": string_field(&data, "id"),
            "title": string_field(&data, "title"),
            "space_id": string_field(&data, "spaceId"),
            "status": string_field(&data, "status"),
            "version": version.get("number").cloned().unwrap_or_else(|| json!(0)),
            "body": body_content,
            "created_at": string_field(&data, "createdAt"),
        })
    })
}

fn handler_create_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let space_id = required_str(&args, "space_id").unwrap_or_default();
        let title = required_str(&args, "title").unwrap_or_default();
        let body = required_str(&args, "body").unwrap_or_default();
        let parent_id = optional_str(&args, "parent_id", "");
        if space_id.is_empty() || title.is_empty() || body.is_empty() {
            return error_object("space_id, title, and body are required");
        }

        let mut payload = Map::new();
        payload.insert("spaceId".into(), json!(space_id));
        payload.insert("status".into(), json!("current"));
        payload.insert("title".into(), json!(title));
        payload.insert(
            "body".into(),
            json!({"representation": "storage", "value": body}),
        );
        if !parent_id.is_empty() {
            payload.insert("parentId".into(), json!(parent_id));
        }

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Post,
            &format!("{}/wiki/api/v2/pages", base_url(&domain)),
            Vec::new(),
            Some(Value::Object(payload)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({
            "id": string_field(&data, "id"),
            "title": string_field(&data, "title"),
            "status": "created",
        })
    })
}

fn handler_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(query) = required_str(&args, "query") else {
            return error_object("query is required");
        };
        if query.is_empty() {
            return error_object("query is required");
        }
        let space_key = optional_str(&args, "space_key", "");
        let limit = optional_i64(&args, "limit", 25).clamp(1, 50);

        let mut cql_parts = vec![format!("type = page AND text ~ \"{query}\"")];
        if !space_key.is_empty() {
            cql_parts.push(format!("space = \"{space_key}\""));
        }
        let cql = format!("{} ORDER BY lastModified desc", cql_parts.join(" AND "));

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/wiki/rest/api/search", base_url(&domain)),
            vec![
                ("cql".to_string(), cql),
                ("limit".to_string(), limit.to_string()),
            ],
            None,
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
                    .map(|result| {
                        let content = object_or_empty(result.get("content"));
                        let space = object_or_empty(content.get("space"));
                        let excerpt = result
                            .get("excerpt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        json!({
                            "title": string_field(result, "title"),
                            "excerpt": truncate(&excerpt, 300),
                            "page_id": string_field(&content, "id"),
                            "space_key": string_field(&space, "key"),
                            "space_name": string_field(&space, "name"),
                            "last_modified": string_field(result, "lastModified"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"results": results, "count": results.len()})
    })
}

fn handler_update_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let page_id = required_str(&args, "page_id").unwrap_or_default();
        let title = required_str(&args, "title").unwrap_or_default();
        let body = required_str(&args, "body").unwrap_or_default();
        let version_number = match args.get("version_number") {
            Some(Value::Number(number)) => number.as_i64(),
            Some(Value::String(text)) => text.parse().ok(),
            _ => None,
        };
        let Some(version_number) = version_number else {
            return error_object("version_number is required");
        };
        if page_id.is_empty() || title.is_empty() || body.is_empty() {
            return error_object("page_id, title, and body are required");
        }
        if version_number < 1 {
            return error_object("version_number must be >= 1");
        }

        let payload = json!({
            "id": page_id,
            "status": "current",
            "title": title,
            "body": {"representation": "storage", "value": body},
            "version": {"number": version_number, "message": "Updated via API"},
        });

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Put,
            &format!("{}/wiki/api/v2/pages/{page_id}", base_url(&domain)),
            Vec::new(),
            Some(payload),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let version = object_or_empty(data.get("version"));
        json!({
            "id": string_field(&data, "id"),
            "title": string_field(&data, "title"),
            "version": version.get("number").cloned().unwrap_or_else(|| json!(0)),
            "status": "updated",
        })
    })
}

fn handler_delete_page(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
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
            &email,
            &token,
            HttpMethod::Delete,
            &format!("{}/wiki/api/v2/pages/{page_id}", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        json!({"page_id": page_id, "status": "deleted"})
    })
}

fn handler_get_page_children(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((domain, email, token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(page_id) = required_str(&args, "page_id") else {
            return error_object("page_id is required");
        };
        if page_id.is_empty() {
            return error_object("page_id is required");
        }
        let limit = optional_i64(&args, "limit", 25).clamp(1, 250);

        let data = request(
            &ctx,
            &email,
            &token,
            HttpMethod::Get,
            &format!("{}/wiki/api/v2/pages/{page_id}/children", base_url(&domain)),
            vec![("limit".to_string(), limit.to_string())],
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }

        let children: Vec<Value> = data
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|page| {
                        let version = object_or_empty(page.get("version"));
                        json!({
                            "id": string_field(page, "id"),
                            "title": string_field(page, "title"),
                            "status": string_field(page, "status"),
                            "version": version.get("number").cloned().unwrap_or_else(|| json!(0)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"children": children, "count": children.len()})
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "confluence_list_spaces",
                "List spaces in the Confluence instance.",
                vec![ParamDef::optional("limit", "integer", json!(25))],
            ),
            handler_list_spaces,
        ),
        RegisteredTool::new(
            definition(
                "confluence_list_pages",
                "List pages, optionally filtered by space or title.",
                vec![
                    ParamDef::optional("space_id", "string", json!("")),
                    ParamDef::optional("title", "string", json!("")),
                    ParamDef::optional("limit", "integer", json!(25)),
                ],
            ),
            handler_list_pages,
        ),
        RegisteredTool::new(
            definition(
                "confluence_get_page",
                "Get a specific Confluence page by ID.",
                vec![
                    ParamDef::required("page_id", "string"),
                    ParamDef::optional("body_format", "string", json!("storage")),
                ],
            ),
            handler_get_page,
        ),
        RegisteredTool::new(
            definition(
                "confluence_create_page",
                "Create a new page in Confluence.",
                vec![
                    ParamDef::required("space_id", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::required("body", "string"),
                    ParamDef::optional("parent_id", "string", json!("")),
                ],
            ),
            handler_create_page,
        ),
        RegisteredTool::new(
            definition(
                "confluence_search",
                "Search Confluence content using CQL (Confluence Query Language).",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("space_key", "string", json!("")),
                    ParamDef::optional("limit", "integer", json!(25)),
                ],
            ),
            handler_search,
        ),
        RegisteredTool::new(
            definition(
                "confluence_update_page",
                "Update an existing Confluence page.",
                vec![
                    ParamDef::required("page_id", "string"),
                    ParamDef::required("title", "string"),
                    ParamDef::required("body", "string"),
                    ParamDef::required("version_number", "integer"),
                ],
            ),
            handler_update_page,
        ),
        RegisteredTool::new(
            definition(
                "confluence_delete_page",
                "Delete a Confluence page.",
                vec![ParamDef::required("page_id", "string")],
            ),
            handler_delete_page,
        ),
        RegisteredTool::new(
            definition(
                "confluence_get_page_children",
                "List child pages of a Confluence page.",
                vec![
                    ParamDef::required("page_id", "string"),
                    ParamDef::optional("limit", "integer", json!(25)),
                ],
            ),
            handler_get_page_children,
        ),
    ]
}
