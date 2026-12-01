//! Intercom conversations, contacts, tags and assignment (11 actions).
//!
//! Trace: TOOL-08. Upstream:
//! `tools/src/aden_tools/tools/intercom_tool/intercom_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/intercom.py` (`intercom` →
//! `INTERCOM_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json`
//! module `intercom_tool`.
//!
//! Parity: every action calls `https://api.intercom.io` with
//! `Authorization: Bearer <token>`,
//! `Content-Type`/`Accept: application/json`, `Intercom-Version: 2.11`, a 30 s
//! timeout, the upstream query order (`display_as`, `starting_after`; the
//! `per_page` clamp to 150), bodies in upstream key order, the lazy `/me`
//! admin lookup required by replies, assignments, tags and closes, and the
//! upstream projections (raw responses, contact search fallback, `Tag not
//! found`, projected occurrences).
//!
//! Errors keep the upstream dictionaries: 401/403/404/429 texts,
//! `Intercom API error (HTTP <status>): <errors[0].message|body>` for other
//! `status >= 400`, the validation objects (`limit must be between 1 and
//! 150`, `status must be 'open', 'closed', or 'snoozed'`, `created_after must
//! be a valid ISO date string (e.g., '2026-01-15')`, `Tag not found: ...`,
//! `Either contact_id or email must be provided`, `Either conversation_id or
//! contact_id must be provided`, `Provide conversation_id or contact_id, not
//! both`, `assignee_type must be 'admin' or 'team'`, `conversation_id is
//! required`, `role must be 'user' or 'lead'`), and `Request timed out` /
//! `Network error: <message>` for transport failures (the latter redacts the
//! access token, R-018).
//!
//! Known differences: an undecodable success body returns
//! `{"error": "Invalid JSON response: ..."}` instead of raising; a malformed
//! `/me` or tag response without an `id` returns an error object instead of
//! raising `KeyError`; `created_after` accepts the common ISO-8601 spellings
//! parsed by `chrono` (RFC 3339, `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS[.fff]`,
//! space-separated forms) rather than every variant of Python
//! `datetime.fromisoformat`.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "intercom_tool";
/// Intercom API root.
pub const API_BASE: &str = "https://api.intercom.io";
/// Upstream request timeout.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/intercom.py`.
pub const CREDENTIAL_NAME: &str = "intercom";
/// Environment variable backing the access token.
pub const ENV_VAR: &str = "INTERCOM_ACCESS_TOKEN";
/// Intercom API version header value.
pub const API_VERSION: &str = "2.11";
/// Maximum page size accepted by the API.
pub const MAX_PAGE_SIZE: i64 = 150;

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Access token: credential adapter first, environment fallback.
fn access_token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_VAR),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Intercom credentials not configured",
        "help": "Set INTERCOM_ACCESS_TOKEN environment variable or configure via credential store",
    })
}

fn client(ctx: &ToolContext) -> Result<String, Value> {
    access_token(ctx).ok_or_else(auth_error)
}

// ---------------------------------------------------------------------------
// Requests and JSON helpers
// ---------------------------------------------------------------------------

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
        ("Intercom-Version".to_string(), API_VERSION.to_string()),
    ]
}

fn query_pairs(query: &[(&str, String)]) -> Vec<(String, String)> {
    query
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn build_get(token: &str, path: &str, query: &[(&str, String)]) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Get,
        url: format!("{API_BASE}{path}"),
        query: query_pairs(query),
        headers: headers(token),
        body: None,
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

fn build_post(token: &str, path: &str, body: &Value) -> HttpRequest {
    HttpRequest {
        method: HttpMethod::Post,
        url: format!("{API_BASE}{path}"),
        query: Vec::new(),
        headers: headers(token),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

/// Optional string forwarded only when Python's `if value:` holds.
fn optional_truthy_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        Some(Value::String(_)) | None | Some(Value::Null) => None,
        Some(other) => Some(other.to_string()),
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

fn array_or(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Upstream `_handle_response`.
fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid or expired Intercom access token"),
        403 => error_object("Insufficient permissions. Check your Intercom app scopes."),
        404 => error_object("Resource not found"),
        429 => error_object("Intercom rate limit exceeded. Try again later."),
        status if status >= 400 => error_object(format!(
            "Intercom API error (HTTP {status}): {}",
            error_detail(body)
        )),
        _ => match serde_json::from_str::<Value>(body) {
            Ok(value) => value,
            Err(_) => error_object(format!("Invalid JSON response: {body}")),
        },
    }
}

/// `errors[0].get("message", response.text)` with the upstream fallbacks.
fn error_detail(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(value) => {
            let errors = value.get("errors").and_then(Value::as_array);
            match errors.and_then(|errors| errors.first()) {
                Some(error) => error
                    .get("message")
                    .map_or_else(|| body.to_string(), python_str),
                None => body.to_string(),
            }
        }
        Err(_) => body.to_string(),
    }
}

/// Map a transport failure with token redaction (R-018).
fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Network error: {message}"))
        }
    }
}

async fn send_value(ctx: &ToolContext, request: HttpRequest, token: &str) -> Value {
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

/// Python `min(limit, 150)`.
fn page_size(limit: i64) -> i64 {
    limit.min(MAX_PAGE_SIZE)
}

// ---------------------------------------------------------------------------
// Admin lookup
// ---------------------------------------------------------------------------

/// Upstream `_get_admin_id`: `GET /me`, then `str(response.json()["id"])`.
async fn admin_id(ctx: &ToolContext, token: &str) -> Result<String, Value> {
    let response = match ctx.http.send(build_get(token, "/me", &[])).await {
        Ok(response) => response,
        Err(error) => return Err(transport_error(error, token)),
    };
    if response.status != 200 {
        return Err(handle_response(response.status, &response.body));
    }
    let data = match serde_json::from_str::<Value>(&response.body) {
        Ok(data) => data,
        Err(_) => {
            return Err(error_object(format!(
                "Invalid JSON response: {}",
                response.body
            )));
        }
    };
    match data.get("id") {
        Some(id) => Ok(python_str(id)),
        None => Err(error_object("Intercom /me response is missing id")),
    }
}

// ---------------------------------------------------------------------------
// created_after parsing
// ---------------------------------------------------------------------------

/// Parse the ISO-8601 spellings the tool accepts into a Unix timestamp.
fn iso_timestamp(text: &str) -> Option<i64> {
    if let Ok(value) = DateTime::parse_from_rfc3339(text) {
        return Some(value.timestamp());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(value) = NaiveDateTime::parse_from_str(text, format) {
            return Some(Utc.from_utc_datetime(&value).timestamp());
        }
    }
    for format in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(value) = NaiveDateTime::parse_from_str(text, format) {
            return Some(Utc.from_utc_datetime(&value).timestamp());
        }
    }
    if let Ok(value) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return Some(
            Utc.from_utc_datetime(&value.and_hms_opt(0, 0, 0)?)
                .timestamp(),
        );
    }
    None
}

// ---------------------------------------------------------------------------
// Client operations
// ---------------------------------------------------------------------------

async fn search_conversations(ctx: &ToolContext, token: &str, query: &Value, limit: i64) -> Value {
    let body = json!({
        "query": query,
        "pagination": {"per_page": page_size(limit)},
    });
    send_value(
        ctx,
        build_post(token, "/conversations/search", &body),
        token,
    )
    .await
}

async fn get_conversation(ctx: &ToolContext, token: &str, conversation_id: &str) -> Value {
    send_value(
        ctx,
        build_get(
            token,
            &format!("/conversations/{conversation_id}"),
            &[("display_as", "plaintext".to_string())],
        ),
        token,
    )
    .await
}

async fn get_contact(ctx: &ToolContext, token: &str, contact_id: &str) -> Value {
    send_value(
        ctx,
        build_get(token, &format!("/contacts/{contact_id}"), &[]),
        token,
    )
    .await
}

async fn search_contacts(ctx: &ToolContext, token: &str, query: &Value, limit: i64) -> Value {
    let body = json!({
        "query": query,
        "pagination": {"per_page": page_size(limit)},
    });
    send_value(ctx, build_post(token, "/contacts/search", &body), token).await
}

async fn list_teams(ctx: &ToolContext, token: &str) -> Value {
    send_value(ctx, build_get(token, "/teams", &[]), token).await
}

async fn list_tags(ctx: &ToolContext, token: &str) -> Value {
    send_value(ctx, build_get(token, "/tags", &[]), token).await
}

async fn reply_to_conversation(
    ctx: &ToolContext,
    token: &str,
    conversation_id: &str,
    body_text: &str,
    message_type: &str,
) -> Value {
    let admin = match admin_id(ctx, token).await {
        Ok(admin) => admin,
        Err(error) => return error,
    };
    let payload = json!({
        "type": "admin",
        "admin_id": admin,
        "message_type": message_type,
        "body": body_text,
    });
    send_value(
        ctx,
        build_post(
            token,
            &format!("/conversations/{conversation_id}/reply"),
            &payload,
        ),
        token,
    )
    .await
}

async fn assign_conversation(
    ctx: &ToolContext,
    token: &str,
    conversation_id: &str,
    assignee_id: &str,
    assignee_type: &str,
    body_text: &str,
) -> Value {
    let admin = match admin_id(ctx, token).await {
        Ok(admin) => admin,
        Err(error) => return error,
    };
    let payload = json!({
        "type": "admin",
        "admin_id": admin,
        "assignee_id": assignee_id,
        "assignee_type": assignee_type,
        "message_type": "assignment",
        "body": body_text,
    });
    send_value(
        ctx,
        build_post(
            token,
            &format!("/conversations/{conversation_id}/parts"),
            &payload,
        ),
        token,
    )
    .await
}

async fn create_or_get_tag(ctx: &ToolContext, token: &str, name: &str) -> Value {
    let body = json!({"name": name});
    send_value(ctx, build_post(token, "/tags", &body), token).await
}

async fn tag_conversation(
    ctx: &ToolContext,
    token: &str,
    conversation_id: &str,
    tag_id: &str,
) -> Value {
    let admin = match admin_id(ctx, token).await {
        Ok(admin) => admin,
        Err(error) => return error,
    };
    let body = json!({"id": tag_id, "admin_id": admin});
    send_value(
        ctx,
        build_post(
            token,
            &format!("/conversations/{conversation_id}/tags"),
            &body,
        ),
        token,
    )
    .await
}

async fn tag_contact(ctx: &ToolContext, token: &str, contact_id: &str, tag_id: &str) -> Value {
    let body = json!({"id": tag_id});
    send_value(
        ctx,
        build_post(token, &format!("/contacts/{contact_id}/tags"), &body),
        token,
    )
    .await
}

async fn close_conversation(
    ctx: &ToolContext,
    token: &str,
    conversation_id: &str,
    body_text: &str,
) -> Value {
    let admin = match admin_id(ctx, token).await {
        Ok(admin) => admin,
        Err(error) => return error,
    };
    let mut payload = Map::new();
    payload.insert("type".to_string(), json!("admin"));
    payload.insert("admin_id".to_string(), json!(admin));
    payload.insert("message_type".to_string(), json!("close"));
    if !body_text.is_empty() {
        payload.insert("body".to_string(), json!(body_text));
    }
    let payload = Value::Object(payload);
    send_value(
        ctx,
        build_post(
            token,
            &format!("/conversations/{conversation_id}/parts"),
            &payload,
        ),
        token,
    )
    .await
}

async fn create_contact(
    ctx: &ToolContext,
    token: &str,
    role: &str,
    email: Option<&str>,
    name: Option<&str>,
    phone: Option<&str>,
    external_id: Option<&str>,
) -> Value {
    let mut payload = Map::new();
    payload.insert("role".to_string(), json!(role));
    for (key, value) in [
        ("email", email),
        ("name", name),
        ("phone", phone),
        ("external_id", external_id),
    ] {
        if let Some(value) = value {
            payload.insert(key.to_string(), json!(value));
        }
    }
    let payload = Value::Object(payload);
    send_value(ctx, build_post(token, "/contacts", &payload), token).await
}

async fn list_conversations(
    ctx: &ToolContext,
    token: &str,
    limit: i64,
    starting_after: Option<&str>,
) -> Value {
    let mut query: Vec<(&str, String)> = vec![
        ("per_page", page_size(limit).to_string()),
        ("display_as", "plaintext".to_string()),
    ];
    if let Some(cursor) = starting_after {
        query.push(("starting_after", cursor.to_string()));
    }
    send_value(ctx, build_get(token, "/conversations", &query), token).await
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_search_conversations(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let limit = optional_i64(&args, "limit", 20);
        if !(1..=MAX_PAGE_SIZE).contains(&limit) {
            return error_object("limit must be between 1 and 150");
        }
        let status = optional_str(&args, "status", "");
        if !status.is_empty() && !matches!(status.as_str(), "open" | "closed" | "snoozed") {
            return error_object("status must be 'open', 'closed', or 'snoozed'");
        }
        let assignee_id = optional_str(&args, "assignee_id", "");
        let tag = optional_str(&args, "tag", "");
        let created_after = optional_str(&args, "created_after", "");

        let mut filters: Vec<Value> = Vec::new();
        if !status.is_empty() {
            filters.push(json!({"field": "state", "operator": "=", "value": status}));
        }
        if !assignee_id.is_empty() {
            filters.push(json!({
                "field": "admin_assignee_id",
                "operator": "=",
                "value": assignee_id,
            }));
        }
        if !tag.is_empty() {
            let tags_result = list_tags(&ctx, &token).await;
            if tags_result.get("error").is_some() {
                return tags_result;
            }
            let tag_obj = array_or(&tags_result, "data")
                .into_iter()
                .find(|candidate| candidate.get("name") == Some(&Value::String(tag.clone())));
            let Some(tag_obj) = tag_obj else {
                return error_object(format!("Tag not found: {tag}"));
            };
            let Some(tag_id) = tag_obj.get("id") else {
                return error_object("Intercom tag response is missing id");
            };
            filters.push(json!({
                "field": "tag_ids",
                "operator": "IN",
                "value": [tag_id.clone()],
            }));
        }
        if !created_after.is_empty() {
            let Some(timestamp) = iso_timestamp(&created_after) else {
                return error_object(
                    "created_after must be a valid ISO date string (e.g., '2026-01-15')",
                );
            };
            filters.push(json!({
                "field": "created_at",
                "operator": ">",
                "value": timestamp,
            }));
        }

        let query = match filters.len() {
            0 => json!({"field": "created_at", "operator": ">", "value": 0}),
            1 => filters.remove(0),
            _ => json!({"operator": "AND", "value": filters}),
        };
        search_conversations(&ctx, &token, &query, limit).await
    })
}

fn handler_get_conversation(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(conversation_id) = required_str(&args, "conversation_id") else {
            return error_object("Missing required argument: 'conversation_id'");
        };
        get_conversation(&ctx, &token, &conversation_id).await
    })
}

fn handler_get_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let contact_id = optional_str(&args, "contact_id", "");
        let email = optional_str(&args, "email", "");
        if contact_id.is_empty() && email.is_empty() {
            return error_object("Either contact_id or email must be provided");
        }
        if !contact_id.is_empty() {
            return get_contact(&ctx, &token, &contact_id).await;
        }
        let query = json!({"field": "email", "operator": "=", "value": email});
        let result = search_contacts(&ctx, &token, &query, 1).await;
        if result.get("error").is_some() {
            return result;
        }
        let contacts = array_or(&result, "data");
        match contacts.first() {
            Some(contact) => contact.clone(),
            None => error_object(format!("No contact found with email: {email}")),
        }
    })
}

fn handler_search_contacts(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(query_text) = required_str(&args, "query") else {
            return error_object("Missing required argument: 'query'");
        };
        let limit = optional_i64(&args, "limit", 20);
        if !(1..=MAX_PAGE_SIZE).contains(&limit) {
            return error_object("limit must be between 1 and 150");
        }
        let search_query = json!({
            "operator": "OR",
            "value": [
                {"field": "email", "operator": "=", "value": query_text},
                {"field": "name", "operator": "~", "value": query_text},
            ],
        });
        search_contacts(&ctx, &token, &search_query, limit).await
    })
}

fn handler_add_note(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(conversation_id) = required_str(&args, "conversation_id") else {
            return error_object("Missing required argument: 'conversation_id'");
        };
        let Ok(body) = required_str(&args, "body") else {
            return error_object("Missing required argument: 'body'");
        };
        reply_to_conversation(&ctx, &token, &conversation_id, &body, "note").await
    })
}

fn handler_add_tag(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(name) = required_str(&args, "name") else {
            return error_object("Missing required argument: 'name'");
        };
        let conversation_id = optional_str(&args, "conversation_id", "");
        let contact_id = optional_str(&args, "contact_id", "");
        if conversation_id.is_empty() && contact_id.is_empty() {
            return error_object("Either conversation_id or contact_id must be provided");
        }
        if !conversation_id.is_empty() && !contact_id.is_empty() {
            return error_object("Provide conversation_id or contact_id, not both");
        }
        let tag_result = create_or_get_tag(&ctx, &token, &name).await;
        if tag_result.get("error").is_some() {
            return tag_result;
        }
        let Some(tag_id) = tag_result.get("id") else {
            return error_object("Intercom tag response is missing id");
        };
        let tag_id = python_str(tag_id);
        if !conversation_id.is_empty() {
            return tag_conversation(&ctx, &token, &conversation_id, &tag_id).await;
        }
        tag_contact(&ctx, &token, &contact_id, &tag_id).await
    })
}

fn handler_assign_conversation(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(conversation_id) = required_str(&args, "conversation_id") else {
            return error_object("Missing required argument: 'conversation_id'");
        };
        let Ok(assignee_id) = required_str(&args, "assignee_id") else {
            return error_object("Missing required argument: 'assignee_id'");
        };
        let assignee_type = optional_str(&args, "assignee_type", "admin");
        let body = optional_str(&args, "body", "");
        if !matches!(assignee_type.as_str(), "admin" | "team") {
            return error_object("assignee_type must be 'admin' or 'team'");
        }
        assign_conversation(
            &ctx,
            &token,
            &conversation_id,
            &assignee_id,
            &assignee_type,
            &body,
        )
        .await
    })
}

fn handler_list_teams(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        list_teams(&ctx, &token).await
    })
}

fn handler_close_conversation(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let Ok(conversation_id) = required_str(&args, "conversation_id") else {
            return error_object("Missing required argument: 'conversation_id'");
        };
        if conversation_id.is_empty() {
            return error_object("conversation_id is required");
        }
        let body = optional_str(&args, "body", "");
        close_conversation(&ctx, &token, &conversation_id, &body).await
    })
}

fn handler_create_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let role = optional_str(&args, "role", "user");
        let email = optional_str(&args, "email", "");
        let name = optional_str(&args, "name", "");
        let phone = optional_str(&args, "phone", "");
        let external_id = optional_str(&args, "external_id", "");
        if !matches!(role.as_str(), "user" | "lead") {
            return error_object("role must be 'user' or 'lead'");
        }
        let email = (!email.is_empty()).then_some(email);
        let name = (!name.is_empty()).then_some(name);
        let phone = (!phone.is_empty()).then_some(phone);
        let external_id = (!external_id.is_empty()).then_some(external_id);
        create_contact(
            &ctx,
            &token,
            &role,
            email.as_deref(),
            name.as_deref(),
            phone.as_deref(),
            external_id.as_deref(),
        )
        .await
    })
}

fn handler_list_conversations(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Ok(token) = client(&ctx) else {
            return auth_error();
        };
        let limit = optional_i64(&args, "limit", 20);
        let starting_after = optional_truthy_string(&args, "starting_after");
        list_conversations(&ctx, &token, limit, starting_after.as_deref()).await
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "intercom_search_conversations",
                "Search Intercom conversations with optional filters.",
                vec![
                    optional("status", "string", json!(null)),
                    optional("assignee_id", "string", json!(null)),
                    optional("tag", "string", json!(null)),
                    optional("created_after", "string", json!(null)),
                    optional("limit", "integer", json!(20)),
                ],
            ),
            handler_search_conversations,
        ),
        RegisteredTool::new(
            definition(
                "intercom_get_conversation",
                "Get full conversation details including message history.",
                vec![ParamDef::required("conversation_id", "string")],
            ),
            handler_get_conversation,
        ),
        RegisteredTool::new(
            definition(
                "intercom_get_contact",
                "Get an Intercom contact by ID or email.",
                vec![
                    optional("contact_id", "string", json!(null)),
                    optional("email", "string", json!(null)),
                ],
            ),
            handler_get_contact,
        ),
        RegisteredTool::new(
            definition(
                "intercom_search_contacts",
                "Search contacts by email, name, or custom attributes.",
                vec![
                    ParamDef::required("query", "string"),
                    optional("limit", "integer", json!(20)),
                ],
            ),
            handler_search_contacts,
        ),
        RegisteredTool::new(
            definition(
                "intercom_add_note",
                "Add an internal note to a conversation.",
                vec![
                    ParamDef::required("conversation_id", "string"),
                    ParamDef::required("body", "string"),
                ],
            ),
            handler_add_note,
        ),
        RegisteredTool::new(
            definition(
                "intercom_add_tag",
                "Add a tag to a conversation or contact.",
                vec![
                    ParamDef::required("name", "string"),
                    optional("conversation_id", "string", json!(null)),
                    optional("contact_id", "string", json!(null)),
                ],
            ),
            handler_add_tag,
        ),
        RegisteredTool::new(
            definition(
                "intercom_assign_conversation",
                "Assign a conversation to an admin or team.",
                vec![
                    ParamDef::required("conversation_id", "string"),
                    ParamDef::required("assignee_id", "string"),
                    optional("assignee_type", "string", json!("admin")),
                    optional("body", "string", json!("")),
                ],
            ),
            handler_assign_conversation,
        ),
        RegisteredTool::new(
            definition(
                "intercom_list_teams",
                "List available Intercom teams for conversation routing.",
                vec![],
            ),
            handler_list_teams,
        ),
        RegisteredTool::new(
            definition(
                "intercom_close_conversation",
                "Close an Intercom conversation.",
                vec![
                    ParamDef::required("conversation_id", "string"),
                    optional("body", "string", json!("")),
                ],
            ),
            handler_close_conversation,
        ),
        RegisteredTool::new(
            definition(
                "intercom_create_contact",
                "Create a new Intercom contact (user or lead).",
                vec![
                    optional("role", "string", json!("user")),
                    optional("email", "string", json!("")),
                    optional("name", "string", json!("")),
                    optional("phone", "string", json!("")),
                    optional("external_id", "string", json!("")),
                ],
            ),
            handler_create_contact,
        ),
        RegisteredTool::new(
            definition(
                "intercom_list_conversations",
                "List Intercom conversations with pagination.",
                vec![
                    optional("limit", "integer", json!(20)),
                    optional("starting_after", "string", json!("")),
                ],
            ),
            handler_list_conversations,
        ),
    ]
}
