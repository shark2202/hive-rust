//! Brevo transactional email/SMS and contact management (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/brevo_tool/brevo_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/brevo.py` (`brevo` -> `BREVO_API_KEY`).
//! Contract: `contracts/integration-tools.json` module `brevo_tool`. Python is
//! the parity source.
//!
//! Parity: base `https://api.brevo.com/v3`, all requests carry `api-key`,
//! `Content-Type: application/json` and `Accept: application/json` headers in
//! upstream order. The response table maps 401/403/404/429 to their texts,
//! other non-2xx statuses to `HTTP error <status>: <body>`, and treats `204` or
//! an empty body as `{"success": true}`. Optional fields are included only when
//! Python considers them truthy; `limit` is clamped to 1..=1000.
//!
//! Known differences: invalid JSON bodies return
//! `Network error: invalid JSON response` instead of raising
//! `JSONDecodeError` (R-036). The API key is redacted from surfaced transport
//! messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "brevo_tool";
/// Upstream API root.
pub const API_BASE: &str = "https://api.brevo.com/v3";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/brevo.py`.
pub const CREDENTIAL_NAME: &str = "brevo";
/// Environment variable backing the API key.
pub const ENV_VAR: &str = "BREVO_API_KEY";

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
        "error": "Brevo credentials not configured",
        "help": "Set BREVO_API_KEY environment variable or configure via credential store. Get your API key at https://app.brevo.com/settings/keys/api",
    })
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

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

/// `(value or {}).get(key, default)` for nested attribute objects.
fn nested_get(value: Option<&Value>, key: &str, default: Value) -> Value {
    match value {
        Some(value) if is_truthy(value) => get_or(value, key, default),
        _ => default,
    }
}

/// Python `list_ids.split(",")` then `int(x.strip())` for each non-empty token.
fn parse_list_ids(raw: &str) -> Result<Option<Vec<i64>>, Value> {
    if raw.is_empty() {
        return Ok(None);
    }
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(error_object(
                "list_ids must be comma-separated integers (e.g. '2,5,8')",
            ));
        }
        match part.parse::<i64>() {
            Ok(id) => ids.push(id),
            Err(_) => {
                return Err(error_object(
                    "list_ids must be comma-separated integers (e.g. '2,5,8')",
                ));
            }
        }
    }
    Ok(Some(ids))
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Network error: invalid JSON response"),
    }
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("api-key".to_string(), token.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Network error: {message}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid Brevo API key"),
        403 => error_object("Access forbidden - check API key permissions"),
        404 => error_object("Resource not found"),
        429 => error_object("Rate limit exceeded. Try again later."),
        status if status != 200 && status != 201 && status != 204 => {
            error_object(format!("HTTP error {status}: {body}"))
        }
        _ => {
            if status == 204 || body.is_empty() {
                json!({"success": true})
            } else {
                parse_json(body)
            }
        }
    }
}

async fn send(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    endpoint: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let request = HttpRequest {
        method,
        url: format!("{API_BASE}/{endpoint}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => handle_response(response.status, &response.body),
        Err(error) => transport_error(error, token),
    }
}

/// Shared attribute sub-object for create/update contact.
fn contact_attributes(args: &Map<String, Value>) -> Map<String, Value> {
    let mut attributes = Map::new();
    let first_name = optional_str(args, "first_name", "");
    if !first_name.is_empty() {
        attributes.insert("FIRSTNAME".to_string(), json!(first_name));
    }
    let last_name = optional_str(args, "last_name", "");
    if !last_name.is_empty() {
        attributes.insert("LASTNAME".to_string(), json!(last_name));
    }
    let phone = optional_str(args, "phone", "");
    if !phone.is_empty() {
        attributes.insert("SMS".to_string(), json!(phone));
    }
    attributes
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_send_email(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let to_email = optional_str(&args, "to_email", "");
        let to_name = optional_str(&args, "to_name", "");
        let subject = optional_str(&args, "subject", "");
        let html_content = optional_str(&args, "html_content", "");
        let from_email = optional_str(&args, "from_email", "");
        let from_name = optional_str(&args, "from_name", "");
        let text_content = optional_str(&args, "text_content", "");

        if to_email.is_empty() || !to_email.contains('@') {
            return error_object("Invalid recipient email address");
        }
        if subject.is_empty() {
            return error_object("Email subject cannot be empty");
        }
        if html_content.is_empty() {
            return error_object("Email content cannot be empty");
        }

        let mut body = Map::new();
        body.insert(
            "sender".to_string(),
            json!({"email": from_email, "name": from_name}),
        );
        body.insert(
            "to".to_string(),
            json!([{"email": to_email, "name": to_name}]),
        );
        body.insert("subject".to_string(), json!(subject));
        body.insert("htmlContent".to_string(), json!(html_content));
        if !text_content.is_empty() {
            body.insert("textContent".to_string(), json!(text_content));
        }

        let data = send(
            &ctx,
            &token,
            HttpMethod::Post,
            "smtp/email",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({
            "success": true,
            "message_id": get_or(&data, "messageId", Value::Null),
        })
    })
}

fn handler_send_sms(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let to = optional_str(&args, "to", "");
        let content = optional_str(&args, "content", "");
        let sender = optional_str(&args, "sender", "");

        if !to.starts_with('+') {
            return error_object("Phone number must be in international format starting with '+'");
        }
        if content.is_empty() {
            return error_object("SMS content cannot be empty");
        }
        if content.chars().count() > 640 {
            return error_object("SMS content too long (max 640 characters)");
        }

        let mut body = Map::new();
        body.insert("sender".to_string(), json!(sender));
        body.insert("recipient".to_string(), json!(to));
        body.insert("content".to_string(), json!(content));

        let data = send(
            &ctx,
            &token,
            HttpMethod::Post,
            "transactionalSMS/sms",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({
            "success": true,
            "reference": get_or(&data, "reference", Value::Null),
            "remaining_credits": get_or(&data, "remainingCredits", Value::Null),
        })
    })
}

fn handler_create_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let email = optional_str(&args, "email", "");
        if email.is_empty() || !email.contains('@') {
            return error_object("Invalid email address");
        }
        let list_ids = match parse_list_ids(&optional_str(&args, "list_ids", "")) {
            Ok(value) => value,
            Err(error) => return error,
        };

        let mut body = Map::new();
        body.insert("email".to_string(), json!(email));
        body.insert(
            "attributes".to_string(),
            Value::Object(contact_attributes(&args)),
        );
        if let Some(list_ids) = list_ids {
            body.insert("listIds".to_string(), json!(list_ids));
        }

        let data = send(
            &ctx,
            &token,
            HttpMethod::Post,
            "contacts",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({
            "success": true,
            "id": get_or(&data, "id", Value::Null),
            "email": email,
        })
    })
}

fn handler_get_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let email = optional_str(&args, "email", "");
        if email.is_empty() || !email.contains('@') {
            return error_object("Invalid email address");
        }
        let data = send(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("contacts/{email}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        let attributes = data.get("attributes");
        json!({
            "success": true,
            "id": get_or(&data, "id", Value::Null),
            "email": get_or(&data, "email", Value::Null),
            "first_name": nested_get(attributes, "FIRSTNAME", Value::Null),
            "last_name": nested_get(attributes, "LASTNAME", Value::Null),
            "phone": nested_get(attributes, "SMS", Value::Null),
            "list_ids": get_or(&data, "listIds", json!([])),
            "email_blacklisted": get_or(&data, "emailBlacklisted", json!(false)),
            "sms_blacklisted": get_or(&data, "smsBlacklisted", json!(false)),
            "created_at": get_or(&data, "createdAt", Value::Null),
            "modified_at": get_or(&data, "modifiedAt", Value::Null),
        })
    })
}

fn handler_update_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let email = optional_str(&args, "email", "");
        if email.is_empty() || !email.contains('@') {
            return error_object("Invalid email address");
        }
        let list_ids = match parse_list_ids(&optional_str(&args, "list_ids", "")) {
            Ok(value) => value,
            Err(error) => return error,
        };

        let mut body = Map::new();
        body.insert(
            "attributes".to_string(),
            Value::Object(contact_attributes(&args)),
        );
        if let Some(list_ids) = list_ids {
            body.insert("listIds".to_string(), json!(list_ids));
        }

        let data = send(
            &ctx,
            &token,
            HttpMethod::Put,
            &format!("contacts/{email}"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({"success": true, "email": email})
    })
}

fn handler_list_contacts(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let limit = clamp(optional_i64(&args, "limit", 50), 1, 1000);
        let offset = optional_i64(&args, "offset", 0);
        let modified_since = optional_str(&args, "modified_since", "");
        let mut query = vec![
            ("limit".to_string(), limit.to_string()),
            ("offset".to_string(), offset.to_string()),
        ];
        if !modified_since.is_empty() {
            query.push(("modifiedSince".to_string(), modified_since));
        }
        let data = send(&ctx, &token, HttpMethod::Get, "contacts", query, None).await;
        if data.get("error").is_some() {
            return data;
        }
        let contacts: Vec<Value> = data
            .get("contacts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|contact| {
                        let attributes = contact.get("attributes");
                        json!({
                            "id": get_or(contact, "id", Value::Null),
                            "email": get_or(contact, "email", Value::Null),
                            "first_name": nested_get(attributes, "FIRSTNAME", Value::Null),
                            "last_name": nested_get(attributes, "LASTNAME", Value::Null),
                            "list_ids": get_or(contact, "listIds", json!([])),
                            "email_blacklisted": get_or(contact, "emailBlacklisted", json!(false)),
                            "modified_at": get_or(contact, "modifiedAt", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "count": contacts.len(),
            "total": get_or(&data, "count", json!(contacts.len())),
            "contacts": contacts,
        })
    })
}

fn handler_delete_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let email = optional_str(&args, "email", "");
        if email.is_empty() || !email.contains('@') {
            return error_object("Invalid email address");
        }
        let data = send(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!("contacts/{email}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({"success": true, "email": email, "status": "deleted"})
    })
}

fn handler_list_email_campaigns(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let status = optional_str(&args, "status", "");
        let limit = clamp(optional_i64(&args, "limit", 50), 1, 1000);
        let offset = optional_i64(&args, "offset", 0);
        let mut query = vec![
            ("limit".to_string(), limit.to_string()),
            ("offset".to_string(), offset.to_string()),
        ];
        if !status.is_empty() {
            query.push(("status".to_string(), status));
        }
        let data = send(&ctx, &token, HttpMethod::Get, "emailCampaigns", query, None).await;
        if data.get("error").is_some() {
            return data;
        }
        let campaigns: Vec<Value> = data
            .get("campaigns")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|campaign| {
                        let global_stats =
                            nested_get(campaign.get("statistics"), "globalStats", json!({}));
                        json!({
                            "id": get_or(campaign, "id", Value::Null),
                            "name": get_or(campaign, "name", Value::Null),
                            "subject": get_or(campaign, "subject", Value::Null),
                            "status": get_or(campaign, "status", Value::Null),
                            "type": get_or(campaign, "type", Value::Null),
                            "created_at": get_or(campaign, "createdAt", Value::Null),
                            "scheduled_at": get_or(campaign, "scheduledAt", Value::Null),
                            "statistics": global_stats,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "count": campaigns.len(),
            "total": get_or(&data, "count", json!(campaigns.len())),
            "campaigns": campaigns,
        })
    })
}

fn handler_get_email_stats(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let message_id = optional_str(&args, "message_id", "");
        if message_id.is_empty() {
            return error_object("message_id cannot be empty");
        }
        let data = send(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!("smtp/emails/{message_id}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        json!({
            "success": true,
            "message_id": get_or(&data, "messageId", Value::Null),
            "email": get_or(&data, "email", Value::Null),
            "subject": get_or(&data, "subject", Value::Null),
            "date": get_or(&data, "date", Value::Null),
            "events": get_or(&data, "events", json!([])),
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
                "brevo_send_email",
                "Send a transactional email via Brevo.",
                vec![
                    ParamDef::required("to_email", "string"),
                    ParamDef::required("to_name", "string"),
                    ParamDef::required("subject", "string"),
                    ParamDef::required("html_content", "string"),
                    ParamDef::required("from_email", "string"),
                    ParamDef::required("from_name", "string"),
                    ParamDef::optional("text_content", "string", Value::Null),
                ],
            ),
            handler_send_email,
        ),
        RegisteredTool::new(
            definition(
                "brevo_send_sms",
                "Send a transactional SMS via Brevo.",
                vec![
                    ParamDef::required("to", "string"),
                    ParamDef::required("content", "string"),
                    ParamDef::required("sender", "string"),
                ],
            ),
            handler_send_sms,
        ),
        RegisteredTool::new(
            definition(
                "brevo_create_contact",
                "Create a new contact in Brevo.",
                vec![
                    ParamDef::required("email", "string"),
                    ParamDef::optional("first_name", "string", Value::Null),
                    ParamDef::optional("last_name", "string", Value::Null),
                    ParamDef::optional("phone", "string", Value::Null),
                    ParamDef::optional("list_ids", "string", Value::Null),
                ],
            ),
            handler_create_contact,
        ),
        RegisteredTool::new(
            definition(
                "brevo_get_contact",
                "Retrieve a contact from Brevo by email address.",
                vec![ParamDef::required("email", "string")],
            ),
            handler_get_contact,
        ),
        RegisteredTool::new(
            definition(
                "brevo_update_contact",
                "Update an existing contact in Brevo.",
                vec![
                    ParamDef::required("email", "string"),
                    ParamDef::optional("first_name", "string", Value::Null),
                    ParamDef::optional("last_name", "string", Value::Null),
                    ParamDef::optional("phone", "string", Value::Null),
                    ParamDef::optional("list_ids", "string", Value::Null),
                ],
            ),
            handler_update_contact,
        ),
        RegisteredTool::new(
            definition(
                "brevo_list_contacts",
                "List contacts in Brevo with pagination.",
                vec![
                    ParamDef::optional("limit", "integer", json!(50)),
                    ParamDef::optional("offset", "integer", json!(0)),
                    ParamDef::optional("modified_since", "string", json!("")),
                ],
            ),
            handler_list_contacts,
        ),
        RegisteredTool::new(
            definition(
                "brevo_delete_contact",
                "Delete a contact from Brevo by email address.",
                vec![ParamDef::required("email", "string")],
            ),
            handler_delete_contact,
        ),
        RegisteredTool::new(
            definition(
                "brevo_list_email_campaigns",
                "List email campaigns from Brevo.",
                vec![
                    ParamDef::optional("status", "string", json!("")),
                    ParamDef::optional("limit", "integer", json!(50)),
                    ParamDef::optional("offset", "integer", json!(0)),
                ],
            ),
            handler_list_email_campaigns,
        ),
        RegisteredTool::new(
            definition(
                "brevo_get_email_stats",
                "Get delivery statistics for a sent transactional email.",
                vec![ParamDef::required("message_id", "string")],
            ),
            handler_get_email_stats,
        ),
    ]
}
