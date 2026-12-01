//! Calendly scheduling API v2 (8 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/calendly_tool/calendly_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/calendly.py` (`calendly_pat` ->
//! `CALENDLY_PAT`). Contract: `contracts/integration-tools.json` module
//! `calendly_tool`. Python is the parity source.
//!
//! Parity: base `https://api.calendly.com`; requests carry `Authorization:
//! Bearer <pat>` and `Content-Type: application/json`. Query parameters keep
//! upstream insertion order and `count` is capped at 100. Full resource URIs
//! are reduced to their trailing UUID (`rstrip("/").rsplit("/", 1)[-1]`).
//! `>= 400` statuses map to `HTTP <status>: <body[:500]>`; an empty POST body
//! maps to `{"status": "ok"}`. Projections match upstream field by field.
//!
//! Known differences: the token is resolved through the credential adapter
//! (`calendly_pat`) with an environment fallback; upstream reads
//! `CALENDLY_PAT` directly, and the adapter-first order is the port-wide
//! convention (`redshift_tool`, `brevo_tool`). Non-JSON success bodies return
//! `Calendly API error: invalid JSON response` (R-036). The PAT is redacted
//! from surfaced transport messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "calendly_tool";
/// Calendly API root.
pub const API_BASE: &str = "https://api.calendly.com";
/// Upstream request timeout (`httpx.*(..., timeout=30)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/calendly.py`.
pub const CREDENTIAL_NAME: &str = "calendly_pat";
/// Environment variable backing the Personal Access Token.
pub const ENV_VAR: &str = "CALENDLY_PAT";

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
        "error": "CALENDLY_PAT is required",
        "help": "Set CALENDLY_PAT environment variable",
    })
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Calendly API error: invalid JSON response"),
    }
}

fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

async fn send(
    ctx: &ToolContext,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
    token: &str,
) -> Result<Value, Value> {
    let request = HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => {
            if response.status >= 400 {
                return Ok(error_object(format!(
                    "HTTP {}: {}",
                    response.status,
                    truncate(&response.body, 500)
                )));
            }
            if response.body.is_empty() {
                return Ok(json!({"status": "ok"}));
            }
            Ok(parse_json(&response.body))
        }
        Err(HttpError::Timeout) => Err(error_object("Request timed out")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => Err(error_object(
            format!("Network error: {}", message.replace(token, "[REDACTED]")),
        )),
    }
}

/// Extract the trailing URI segment (`uri.rstrip("/").rsplit("/", 1)[-1]`).
fn uri_uuid(uri: &str) -> String {
    uri.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_get_current_user(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let data = match send(&ctx, HttpMethod::Get, "/users/me", Vec::new(), None, &token).await {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let user = get_or(&data, "resource", json!({}));
        json!({
            "uri": get_or(&user, "uri", Value::Null),
            "name": get_or(&user, "name", Value::Null),
            "email": get_or(&user, "email", Value::Null),
            "scheduling_url": get_or(&user, "scheduling_url", Value::Null),
            "timezone": get_or(&user, "timezone", Value::Null),
            "organization": get_or(&user, "current_organization", Value::Null),
        })
    })
}

fn handler_list_event_types(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let user_uri = optional_str(&args, "user_uri", "");
        if user_uri.is_empty() {
            return error_object("user_uri is required");
        }
        let active = optional_bool(&args, "active", true);
        let count = optional_i64(&args, "count", 20).min(100);

        let mut query = vec![
            ("user".to_string(), user_uri),
            ("count".to_string(), count.to_string()),
        ];
        if active {
            query.push(("active".to_string(), "true".to_string()));
        }

        let data = match send(&ctx, HttpMethod::Get, "/event_types", query, None, &token).await {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let items = data
            .get("collection")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let event_types: Vec<Value> = items
            .iter()
            .map(|event_type| {
                json!({
                    "uri": get_or(event_type, "uri", Value::Null),
                    "name": get_or(event_type, "name", Value::Null),
                    "slug": get_or(event_type, "slug", Value::Null),
                    "active": get_or(event_type, "active", Value::Null),
                    "duration": get_or(event_type, "duration", Value::Null),
                    "kind": get_or(event_type, "kind", Value::Null),
                    "scheduling_url": get_or(event_type, "scheduling_url", Value::Null),
                    "description": get_or(event_type, "description_plain", Value::Null),
                })
            })
            .collect();
        json!({"count": event_types.len(), "event_types": event_types})
    })
}

fn handler_list_scheduled_events(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let user_uri = optional_str(&args, "user_uri", "");
        if user_uri.is_empty() {
            return error_object("user_uri is required");
        }
        let status = optional_str(&args, "status", "active");
        let min_start_time = optional_str(&args, "min_start_time", "");
        let max_start_time = optional_str(&args, "max_start_time", "");
        let count = optional_i64(&args, "count", 20).min(100);

        let mut query = vec![
            ("user".to_string(), user_uri),
            ("count".to_string(), count.to_string()),
        ];
        if !status.is_empty() {
            query.push(("status".to_string(), status));
        }
        if !min_start_time.is_empty() {
            query.push(("min_start_time".to_string(), min_start_time));
        }
        if !max_start_time.is_empty() {
            query.push(("max_start_time".to_string(), max_start_time));
        }

        let data = match send(
            &ctx,
            HttpMethod::Get,
            "/scheduled_events",
            query,
            None,
            &token,
        )
        .await
        {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let items = data
            .get("collection")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let events: Vec<Value> = items
            .iter()
            .map(|event| {
                let location = get_or(event, "location", json!({}));
                let counter = get_or(event, "invitees_counter", json!({}));
                json!({
                    "uri": get_or(event, "uri", Value::Null),
                    "name": get_or(event, "name", Value::Null),
                    "status": get_or(event, "status", Value::Null),
                    "start_time": get_or(event, "start_time", Value::Null),
                    "end_time": get_or(event, "end_time", Value::Null),
                    "event_type": get_or(event, "event_type", Value::Null),
                    "location": get_or(&location, "location", Value::Null),
                    "invitees_count": get_or(&counter, "total", json!(0)),
                })
            })
            .collect();
        json!({"count": events.len(), "events": events})
    })
}

fn handler_get_scheduled_event(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_uri = optional_str(&args, "event_uri", "");
        if event_uri.is_empty() {
            return error_object("event_uri is required");
        }
        let uuid = uri_uuid(&event_uri);
        let data = match send(
            &ctx,
            HttpMethod::Get,
            &format!("/scheduled_events/{uuid}"),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let event = get_or(&data, "resource", json!({}));
        json!({
            "uri": get_or(&event, "uri", Value::Null),
            "name": get_or(&event, "name", Value::Null),
            "status": get_or(&event, "status", Value::Null),
            "start_time": get_or(&event, "start_time", Value::Null),
            "end_time": get_or(&event, "end_time", Value::Null),
            "event_type": get_or(&event, "event_type", Value::Null),
            "location": get_or(&event, "location", Value::Null),
            "invitees_counter": get_or(&event, "invitees_counter", Value::Null),
            "event_memberships": get_or(&event, "event_memberships", Value::Null),
            "created_at": get_or(&event, "created_at", Value::Null),
        })
    })
}

fn handler_list_invitees(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_uri = optional_str(&args, "event_uri", "");
        if event_uri.is_empty() {
            return error_object("event_uri is required");
        }
        let count = optional_i64(&args, "count", 25).min(100);
        let uuid = uri_uuid(&event_uri);
        let data = match send(
            &ctx,
            HttpMethod::Get,
            &format!("/scheduled_events/{uuid}/invitees"),
            vec![("count".to_string(), count.to_string())],
            None,
            &token,
        )
        .await
        {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let items = data
            .get("collection")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let invitees: Vec<Value> = items
            .iter()
            .map(|invitee| {
                json!({
                    "uri": get_or(invitee, "uri", Value::Null),
                    "name": get_or(invitee, "name", Value::Null),
                    "email": get_or(invitee, "email", Value::Null),
                    "status": get_or(invitee, "status", Value::Null),
                    "timezone": get_or(invitee, "timezone", Value::Null),
                    "questions_and_answers": get_or(invitee, "questions_and_answers", json!([])),
                    "created_at": get_or(invitee, "created_at", Value::Null),
                })
            })
            .collect();
        json!({"count": invitees.len(), "invitees": invitees})
    })
}

fn handler_cancel_event(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_uri = optional_str(&args, "event_uri", "");
        if event_uri.is_empty() {
            return error_object("event_uri is required");
        }
        let reason = optional_str(&args, "reason", "");
        let uuid = uri_uuid(&event_uri);

        let mut body = Map::new();
        if !reason.is_empty() {
            body.insert("reason".to_string(), json!(reason));
        }
        let data = match send(
            &ctx,
            HttpMethod::Post,
            &format!("/scheduled_events/{uuid}/cancellation"),
            Vec::new(),
            Some(Value::Object(body)),
            &token,
        )
        .await
        {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let resource = get_or(&data, "resource", json!({}));
        json!({
            "canceled_by": get_or(&resource, "canceled_by", json!("")),
            "reason": get_or(&resource, "reason", json!("")),
            "created_at": get_or(&resource, "created_at", json!("")),
            "status": "canceled",
        })
    })
}

fn handler_list_webhooks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let organization_uri = optional_str(&args, "organization_uri", "");
        if organization_uri.is_empty() {
            return error_object("organization_uri is required");
        }
        let scope = optional_str(&args, "scope", "organization");
        let count = optional_i64(&args, "count", 20).min(100);
        let query = vec![
            ("organization".to_string(), organization_uri),
            ("scope".to_string(), scope),
            ("count".to_string(), count.to_string()),
        ];
        let data = match send(
            &ctx,
            HttpMethod::Get,
            "/webhook_subscriptions",
            query,
            None,
            &token,
        )
        .await
        {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let items = data
            .get("collection")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let webhooks: Vec<Value> = items
            .iter()
            .map(|webhook| {
                json!({
                    "uri": get_or(webhook, "uri", json!("")),
                    "callback_url": get_or(webhook, "callback_url", json!("")),
                    "state": get_or(webhook, "state", json!("")),
                    "events": get_or(webhook, "events", json!([])),
                    "scope": get_or(webhook, "scope", json!("")),
                    "created_at": get_or(webhook, "created_at", json!("")),
                })
            })
            .collect();
        json!({"count": webhooks.len(), "webhooks": webhooks})
    })
}

fn handler_get_event_type(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let event_type_uri = optional_str(&args, "event_type_uri", "");
        if event_type_uri.is_empty() {
            return error_object("event_type_uri is required");
        }
        let uuid = uri_uuid(&event_type_uri);
        let data = match send(
            &ctx,
            HttpMethod::Get,
            &format!("/event_types/{uuid}"),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(data) => data,
            Err(error) => return error,
        };
        if has_error(&data) {
            return data;
        }
        let event_type = get_or(&data, "resource", json!({}));
        json!({
            "uri": get_or(&event_type, "uri", json!("")),
            "name": get_or(&event_type, "name", json!("")),
            "slug": get_or(&event_type, "slug", json!("")),
            "active": get_or(&event_type, "active", json!(false)),
            "duration": get_or(&event_type, "duration", json!(0)),
            "kind": get_or(&event_type, "kind", json!("")),
            "type": get_or(&event_type, "type", json!("")),
            "color": get_or(&event_type, "color", json!("")),
            "scheduling_url": get_or(&event_type, "scheduling_url", json!("")),
            "description": get_or(&event_type, "description_plain", json!("")),
            "custom_questions": get_or(&event_type, "custom_questions", json!([])),
        })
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

/// Every tool in this module, in contract order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "calendly_cancel_event",
                "Cancel a scheduled Calendly event.",
                vec![
                    ParamDef::required("event_uri", "string"),
                    optional("reason", "string", json!("")),
                ],
            ),
            handler_cancel_event,
        ),
        RegisteredTool::new(
            definition(
                "calendly_get_current_user",
                "Get the current authenticated Calendly user.",
                vec![],
            ),
            handler_get_current_user,
        ),
        RegisteredTool::new(
            definition(
                "calendly_get_event_type",
                "Get details of a specific Calendly event type (meeting template).",
                vec![ParamDef::required("event_type_uri", "string")],
            ),
            handler_get_event_type,
        ),
        RegisteredTool::new(
            definition(
                "calendly_get_scheduled_event",
                "Get details of a specific scheduled Calendly event.",
                vec![ParamDef::required("event_uri", "string")],
            ),
            handler_get_scheduled_event,
        ),
        RegisteredTool::new(
            definition(
                "calendly_list_event_types",
                "List Calendly event types (meeting templates) for a user.",
                vec![
                    ParamDef::required("user_uri", "string"),
                    optional("active", "boolean", json!(true)),
                    optional("count", "integer", json!(20)),
                ],
            ),
            handler_list_event_types,
        ),
        RegisteredTool::new(
            definition(
                "calendly_list_invitees",
                "List invitees for a scheduled Calendly event.",
                vec![
                    ParamDef::required("event_uri", "string"),
                    optional("count", "integer", json!(25)),
                ],
            ),
            handler_list_invitees,
        ),
        RegisteredTool::new(
            definition(
                "calendly_list_scheduled_events",
                "List scheduled Calendly events (booked meetings).",
                vec![
                    ParamDef::required("user_uri", "string"),
                    optional("status", "string", json!("active")),
                    optional("min_start_time", "string", json!("")),
                    optional("max_start_time", "string", json!("")),
                    optional("count", "integer", json!(20)),
                ],
            ),
            handler_list_scheduled_events,
        ),
        RegisteredTool::new(
            definition(
                "calendly_list_webhooks",
                "List webhook subscriptions for a Calendly organization or user.",
                vec![
                    ParamDef::required("organization_uri", "string"),
                    optional("scope", "string", json!("organization")),
                    optional("count", "integer", json!(20)),
                ],
            ),
            handler_list_webhooks,
        ),
    ]
}
