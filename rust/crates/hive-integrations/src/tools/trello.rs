//! Trello boards, lists, cards and search (12 actions).
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/trello_tool/trello_tool.py` and
//! `trello_client.py`. Credentials: `tools/src/aden_tools/credentials/trello.py`
//! (`trello_key`, `trello_token` → `TRELLO_API_KEY`, `TRELLO_API_TOKEN`).
//! Contract: `contracts/integration-tools.json` module `trello_tool`.
//!
//! Parity: REST calls to `https://api.trello.com/1` with `key`/`token` query
//! parameters first, then the action parameters in upstream insertion order
//! (values that are `None` are omitted, booleans become `true`/`false`, empty
//! strings are sent), a 30 s timeout, and the upstream `limit` (`1..=1000`)
//! and description (`16384` characters) validations. List responses are
//! wrapped (`boards`/`lists`/`cards`) and non-JSON success bodies become
//! `{"result": <text>}`. Errors keep the upstream dictionaries: 401/403/404
//! texts, `Trello rate limit exceeded. Try again later.`, and
//! `Trello API error (HTTP <status>): <message-or-body>`.
//!
//! Known differences: upstream lets transport exceptions escape; the port
//! returns `{"error": "Trello request failed: <message>"}` (R-021). The
//! upstream tool asks the credential store for `trello_api_key` /
//! `trello_api_token` while the spec registers `trello_key` / `trello_token`;
//! the port accepts both names and falls back to the environment variables.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "trello_tool";
/// Trello REST API root.
pub const API_BASE: &str = "https://api.trello.com/1";
/// Upstream request timeout (`httpx.request(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// `limit` lower bound.
pub const LIMIT_MIN: i64 = 1;
/// `limit` upper bound.
pub const LIMIT_MAX: i64 = 1000;
/// `desc` character limit.
pub const CARD_DESC_MAX: usize = 16_384;

fn lookup(ctx: &ToolContext, name: &str) -> Option<String> {
    ctx.credentials.get(name).filter(|value| !value.is_empty())
}

fn credentials(ctx: &ToolContext) -> Option<(String, String)> {
    let api_key = lookup(ctx, "trello_key")
        .or_else(|| lookup(ctx, "trello_api_key"))
        .or_else(|| {
            std::env::var("TRELLO_API_KEY")
                .ok()
                .filter(|value| !value.is_empty())
        })?;
    let api_token = lookup(ctx, "trello_token")
        .or_else(|| lookup(ctx, "trello_api_token"))
        .or_else(|| {
            std::env::var("TRELLO_API_TOKEN")
                .ok()
                .filter(|value| !value.is_empty())
        })?;
    Some((api_key, api_token))
}

fn auth_error() -> Value {
    json!({
        "error": "Trello credentials not configured",
        "help": "Set TRELLO_API_KEY and TRELLO_API_TOKEN environment variables or configure via credential store",
    })
}

fn validate_limit(args: &Map<String, Value>) -> Result<Option<i64>, Value> {
    let limit = match args.get("limit") {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    };
    match limit {
        Some(limit) if !(LIMIT_MIN..=LIMIT_MAX).contains(&limit) => Err(json!({
            "error": format!("limit must be between {LIMIT_MIN} and {LIMIT_MAX}"),
            "field": "limit",
            "help": "Reduce the limit or paginate by calling again with a smaller limit to fetch additional results.",
        })),
        _ => Ok(limit),
    }
}

fn validate_card_desc(args: &Map<String, Value>) -> Result<(), Value> {
    let Some(Value::String(desc)) = args.get("desc") else {
        return Ok(());
    };
    if desc.chars().count() > CARD_DESC_MAX {
        return Err(json!({
            "error": format!("desc exceeds the {CARD_DESC_MAX}-character limit"),
            "field": "desc",
            "help": "Trim the description and retry.",
        }));
    }
    Ok(())
}

/// Optional string distinguishing "absent/null" (`None`) from `""`.
fn optional_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(value) if !value.is_null() => Some(value.to_string()),
        _ => None,
    }
}

fn string_list(args: &Map<String, Value>, name: &str) -> Option<Vec<String>> {
    match args.get(name) {
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    }
}

/// `",".join(values) if values else None`.
fn joined_list(values: Option<Vec<String>>) -> Option<String> {
    values
        .filter(|items| !items.is_empty())
        .map(|items| items.join(","))
}

/// Upstream `",".join(fields) if fields else default`.
fn fields_param(args: &Map<String, Value>, default: &str) -> String {
    joined_list(string_list(args, "fields")).unwrap_or_else(|| default.to_string())
}

/// Map a transport failure; upstream lets the exception escape. The secret is
/// redacted from the message because the Trello key/token travel in the query
/// string and transport errors may echo the URL (R-018).
fn transport_error(error: HttpError, api_key: &str, api_token: &str) -> Value {
    fn redact(message: &str, api_key: &str, api_token: &str) -> String {
        let mut message = message.to_string();
        for secret in [api_key, api_token] {
            if !secret.is_empty() {
                message = message.replace(secret, "[REDACTED]");
            }
        }
        message
    }
    match error {
        HttpError::Timeout => error_object("Trello request failed: timeout"),
        HttpError::Network(message) | HttpError::Other(message) => error_object(format!(
            "Trello request failed: {}",
            redact(&message, api_key, api_token)
        )),
    }
}

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid Trello API key or token"),
        403 => error_object("Insufficient permissions. Check your Trello token scopes."),
        404 => error_object("Resource not found"),
        429 => error_object("Trello rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let detail = match serde_json::from_str::<Value>(body) {
                Ok(value) => match value.get("message") {
                    Some(Value::String(message)) => message.clone(),
                    Some(other) => other.to_string(),
                    None => body.to_string(),
                },
                Err(_) => body.to_string(),
            };
            error_object(format!("Trello API error (HTTP {status}): {detail}"))
        }
        _ => match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => json!({"result": body}),
        },
    }
}

async fn request(
    ctx: &ToolContext,
    api_key: &str,
    api_token: &str,
    method: HttpMethod,
    path: &str,
    params: Vec<(&'static str, Option<String>)>,
) -> Value {
    let mut query = vec![
        ("key".to_string(), api_key.to_string()),
        ("token".to_string(), api_token.to_string()),
    ];
    for (name, value) in params {
        if let Some(value) = value {
            query.push((name.to_string(), value));
        }
    }
    let http_request = HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers: Vec::new(),
        body: None,
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(http_request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, api_key, api_token),
    }
}

/// Wrap a JSON array response under `key`; objects pass through unchanged.
fn wrap_list(value: Value, key: &str) -> Value {
    if value.is_array() {
        let mut wrapper = Map::new();
        wrapper.insert(key.to_string(), value);
        Value::Object(wrapper)
    } else {
        value
    }
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn handler_list_boards(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let limit = match validate_limit(&args) {
            Ok(limit) => limit,
            Err(error) => return error,
        };
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let member_id = optional_str(&args, "member_id", "me");
        let fields = fields_param(&args, "id,name,url");
        let data = request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Get,
            &format!("/members/{member_id}/boards"),
            vec![
                ("fields", Some(fields)),
                ("limit", limit.map(|value| value.to_string())),
            ],
        )
        .await;
        wrap_list(data, "boards")
    })
}

fn handler_get_member(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let member_id = optional_str(&args, "member_id", "me");
        let fields = fields_param(&args, "id,fullName,username,url");
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Get,
            &format!("/members/{member_id}"),
            vec![("fields", Some(fields))],
        )
        .await
    })
}

fn handler_list_lists(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(board_id) = required_str(&args, "board_id") else {
            return error_object("board_id is required");
        };
        let fields = fields_param(&args, "id,name,closed");
        let data = request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Get,
            &format!("/boards/{board_id}/lists"),
            vec![("fields", Some(fields))],
        )
        .await;
        wrap_list(data, "lists")
    })
}

fn handler_list_cards(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let limit = match validate_limit(&args) {
            Ok(limit) => limit,
            Err(error) => return error,
        };
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(list_id) = required_str(&args, "list_id") else {
            return error_object("list_id is required");
        };
        let fields = fields_param(&args, "id,name,desc,url");
        let data = request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Get,
            &format!("/lists/{list_id}/cards"),
            vec![
                ("fields", Some(fields)),
                ("limit", limit.map(|value| value.to_string())),
            ],
        )
        .await;
        wrap_list(data, "cards")
    })
}

fn handler_create_card(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(name) = required_str(&args, "name") else {
            return error_object("Card name is required");
        };
        if name.is_empty() {
            return error_object("Card name is required");
        }
        if let Err(error) = validate_card_desc(&args) {
            return error;
        }
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(list_id) = required_str(&args, "list_id") else {
            return error_object("list_id is required");
        };
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Post,
            "/cards",
            vec![
                ("idList", Some(list_id)),
                ("name", Some(name)),
                ("desc", optional_string(&args, "desc")),
                ("due", optional_string(&args, "due")),
                ("idMembers", joined_list(string_list(&args, "id_members"))),
                ("idLabels", joined_list(string_list(&args, "id_labels"))),
                ("pos", optional_string(&args, "pos")),
            ],
        )
        .await
    })
}

fn handler_move_card(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let card_id = required_str(&args, "card_id").unwrap_or_default();
        if card_id.is_empty() {
            return error_object("card_id is required");
        }
        let list_id = required_str(&args, "list_id").unwrap_or_default();
        if list_id.is_empty() {
            return error_object("list_id is required");
        }
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Put,
            &format!("/cards/{card_id}"),
            vec![
                ("idList", Some(list_id)),
                ("pos", optional_string(&args, "pos")),
            ],
        )
        .await
    })
}

fn handler_update_card(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        if let Err(error) = validate_card_desc(&args) {
            return error;
        }
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(card_id) = required_str(&args, "card_id") else {
            return error_object("card_id is required");
        };
        let closed = optional_bool(&args, "closed", false);
        let closed = match args.get("closed") {
            Some(Value::Bool(_)) | Some(Value::String(_)) => {
                Some(if closed { "true" } else { "false" }.to_string())
            }
            _ => None,
        };
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Put,
            &format!("/cards/{card_id}"),
            vec![
                ("name", optional_string(&args, "name")),
                ("desc", optional_string(&args, "desc")),
                ("due", optional_string(&args, "due")),
                ("closed", closed),
                ("idList", optional_string(&args, "list_id")),
                ("pos", optional_string(&args, "pos")),
            ],
        )
        .await
    })
}

fn handler_add_comment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let text = required_str(&args, "text").unwrap_or_default();
        if text.is_empty() {
            return error_object("Comment text is required");
        }
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(card_id) = required_str(&args, "card_id") else {
            return error_object("card_id is required");
        };
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Post,
            &format!("/cards/{card_id}/actions/comments"),
            vec![("text", Some(text))],
        )
        .await
    })
}

fn handler_add_attachment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let attachment_url = required_str(&args, "attachment_url").unwrap_or_default();
        if attachment_url.is_empty() {
            return error_object("attachment_url is required");
        }
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(card_id) = required_str(&args, "card_id") else {
            return error_object("card_id is required");
        };
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Post,
            &format!("/cards/{card_id}/attachments"),
            vec![
                ("url", Some(attachment_url)),
                ("name", optional_string(&args, "name")),
            ],
        )
        .await
    })
}

fn handler_get_card(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(card_id) = required_str(&args, "card_id") else {
            return error_object("card_id is required");
        };
        let fields = fields_param(&args, "all");
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Get,
            &format!("/cards/{card_id}"),
            vec![
                ("fields", Some(fields)),
                ("members", Some("true".to_string())),
                ("member_fields", Some("fullName,username".to_string())),
                ("checklists", Some("all".to_string())),
                ("checklist_fields", Some("name".to_string())),
                ("attachments", Some("true".to_string())),
                ("attachment_fields", Some("name,url".to_string())),
            ],
        )
        .await
    })
}

fn handler_create_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let name = required_str(&args, "name").unwrap_or_default();
        if name.is_empty() {
            return error_object("List name is required");
        }
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let Ok(board_id) = required_str(&args, "board_id") else {
            return error_object("board_id is required");
        };
        request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Post,
            "/lists",
            vec![
                ("idBoard", Some(board_id)),
                ("name", Some(name)),
                ("pos", optional_string(&args, "pos")),
            ],
        )
        .await
    })
}

fn handler_search_cards(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(query) = required_str(&args, "query") else {
            return error_object("Search query is required");
        };
        if query.is_empty() {
            return error_object("Search query is required");
        }
        let limit = match validate_limit(&args) {
            Ok(limit) => limit,
            Err(error) => return error,
        };
        let Some((api_key, api_token)) = credentials(&ctx) else {
            return auth_error();
        };
        let cards_limit = limit.unwrap_or(10).min(1000);
        let board_id = optional_string(&args, "board_id").filter(|value| !value.is_empty());

        let data = request(
            &ctx,
            &api_key,
            &api_token,
            HttpMethod::Get,
            "/search",
            vec![
                ("query", Some(query)),
                ("modelTypes", Some("cards".to_string())),
                ("cards_limit", Some(cards_limit.to_string())),
                ("idBoards", board_id),
            ],
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let cards = data
            .get("cards")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({"cards": cards, "count": cards.len()})
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "trello_list_boards",
                "List Trello boards for a member.",
                vec![
                    ParamDef::optional("member_id", "string", json!("me")),
                    ParamDef::optional("fields", "array", json!(null)),
                    ParamDef::optional("limit", "integer", json!(null)),
                ],
            ),
            handler_list_boards,
        ),
        RegisteredTool::new(
            definition(
                "trello_get_member",
                "Get Trello member info.",
                vec![
                    ParamDef::optional("member_id", "string", json!("me")),
                    ParamDef::optional("fields", "array", json!(null)),
                ],
            ),
            handler_get_member,
        ),
        RegisteredTool::new(
            definition(
                "trello_list_lists",
                "List lists in a Trello board.",
                vec![
                    ParamDef::required("board_id", "string"),
                    ParamDef::optional("fields", "array", json!(null)),
                ],
            ),
            handler_list_lists,
        ),
        RegisteredTool::new(
            definition(
                "trello_list_cards",
                "List cards in a Trello list.",
                vec![
                    ParamDef::required("list_id", "string"),
                    ParamDef::optional("fields", "array", json!(null)),
                    ParamDef::optional("limit", "integer", json!(null)),
                ],
            ),
            handler_list_cards,
        ),
        RegisteredTool::new(
            definition(
                "trello_create_card",
                "Create a Trello card.",
                vec![
                    ParamDef::required("list_id", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::optional("desc", "string", json!(null)),
                    ParamDef::optional("due", "string", json!(null)),
                    ParamDef::optional("id_members", "array", json!(null)),
                    ParamDef::optional("id_labels", "array", json!(null)),
                    ParamDef::optional("pos", "string", json!(null)),
                ],
            ),
            handler_create_card,
        ),
        RegisteredTool::new(
            definition(
                "trello_move_card",
                "Move a card to another list.",
                vec![
                    ParamDef::required("card_id", "string"),
                    ParamDef::required("list_id", "string"),
                    ParamDef::optional("pos", "string", json!(null)),
                ],
            ),
            handler_move_card,
        ),
        RegisteredTool::new(
            definition(
                "trello_update_card",
                "Update a Trello card.",
                vec![
                    ParamDef::required("card_id", "string"),
                    ParamDef::optional("name", "string", json!(null)),
                    ParamDef::optional("desc", "string", json!(null)),
                    ParamDef::optional("due", "string", json!(null)),
                    ParamDef::optional("closed", "boolean", json!(null)),
                    ParamDef::optional("list_id", "string", json!(null)),
                    ParamDef::optional("pos", "string", json!(null)),
                ],
            ),
            handler_update_card,
        ),
        RegisteredTool::new(
            definition(
                "trello_add_comment",
                "Add a comment to a Trello card.",
                vec![
                    ParamDef::required("card_id", "string"),
                    ParamDef::required("text", "string"),
                ],
            ),
            handler_add_comment,
        ),
        RegisteredTool::new(
            definition(
                "trello_add_attachment",
                "Add an attachment to a Trello card (URL attachment).",
                vec![
                    ParamDef::required("card_id", "string"),
                    ParamDef::required("attachment_url", "string"),
                    ParamDef::optional("name", "string", json!(null)),
                ],
            ),
            handler_add_attachment,
        ),
        RegisteredTool::new(
            definition(
                "trello_get_card",
                "Get full details of a Trello card.",
                vec![
                    ParamDef::required("card_id", "string"),
                    ParamDef::optional("fields", "array", json!(null)),
                ],
            ),
            handler_get_card,
        ),
        RegisteredTool::new(
            definition(
                "trello_create_list",
                "Create a new list on a Trello board.",
                vec![
                    ParamDef::required("board_id", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::optional("pos", "string", json!(null)),
                ],
            ),
            handler_create_list,
        ),
        RegisteredTool::new(
            definition(
                "trello_search_cards",
                "Search for Trello cards by keyword.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("board_id", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                ],
            ),
            handler_search_cards,
        ),
    ]
}
