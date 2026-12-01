//! Freshdesk tickets, contacts, agents, groups and companies (17 actions).
//!
//! Trace: TOOL-07. Upstream:
//! `tools/src/aden_tools/tools/freshdesk_tool/freshdesk_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/freshdesk.py` (`freshdesk` →
//! `FRESHDESK_API_KEY`, `freshdesk_domain` → `FRESHDESK_DOMAIN`). Contract:
//! `contracts/integration-tools.json` module `freshdesk_tool`.
//!
//! Parity: every action calls `https://<domain>/api/v2` with Basic auth
//! (`base64("<api_key>:X")`), `Content-Type`/`Accept: application/json`, a
//! 30 s timeout, the upstream query order (`page`, `per_page`, then optional
//! filters, with the documented clamps), JSON bodies in upstream key order,
//! and the upstream projections (500-character truncation by character for
//! descriptions/conversations and API error text, `.get(...)` defaults and
//! `null` for absent fields).
//!
//! Errors keep the upstream dictionaries: 401/403/404/429 texts,
//! `Freshdesk API error <status>: <first 500 chars>` for other statuses,
//! `Failed to parse Freshdesk response` for an undecodable success body, and
//! `Request to Freshdesk timed out` / `Freshdesk request failed: <message>`
//! for transport failures (the latter redacts the API key, R-018).
//!
//! Known differences: an explicit empty credential-store value means "not
//! configured" and does not fall through to the environment (keeps tests
//! hermetic; empty `freshdesk_domain` upstream would fall through); a missing
//! `freshdesk_domain` key still falls back to `FRESHDESK_DOMAIN` like
//! upstream. Malformed response members surface as `null` projections instead
//! of raising an uncaught `AttributeError`.

use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "freshdesk_tool";
/// Upstream per-request timeout (`httpx.*(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/freshdesk.py`.
pub const CREDENTIAL_NAME: &str = "freshdesk";
/// Credential-store key for the tenant hostname.
pub const DOMAIN_CREDENTIAL_NAME: &str = "freshdesk_domain";
/// Environment variable backing the API key.
pub const ENV_API_KEY: &str = "FRESHDESK_API_KEY";
/// Environment variable backing the domain.
pub const ENV_DOMAIN: &str = "FRESHDESK_DOMAIN";

// ---------------------------------------------------------------------------
// Credentials and URLs
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Resolve the API key: credential adapter first, environment fallback.
fn api_key(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_API_KEY),
    }
}

/// Resolve the tenant hostname: credential adapter first, environment fallback.
fn domain(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(DOMAIN_CREDENTIAL_NAME) {
        Some(value) => {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        None => env_nonempty(ENV_DOMAIN)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "FRESHDESK_API_KEY environment variable not set",
        "help": "Get your API key from Freshdesk profile settings and set FRESHDESK_API_KEY, or configure it via the credential store.",
    })
}

fn domain_error() -> Value {
    json!({
        "error": "FRESHDESK_DOMAIN is required",
        "help": "Set FRESHDESK_DOMAIN (e.g. acme.freshdesk.com) or configure freshdesk_domain.",
    })
}

fn resolve(ctx: &ToolContext) -> Result<(String, String), Value> {
    let Some(api_key) = api_key(ctx) else {
        return Err(auth_error());
    };
    let Some(domain) = domain(ctx) else {
        return Err(domain_error());
    };
    Ok((api_key, domain))
}

/// Upstream `_base_url`: strip a leading scheme, then append `/api/v2`.
fn base_url(domain: &str) -> String {
    let mut domain = domain.trim();
    if let Some(rest) = domain.strip_prefix("https://") {
        domain = rest;
    }
    if let Some(rest) = domain.strip_prefix("http://") {
        domain = rest;
    }
    format!("https://{domain}/api/v2")
}

/// Upstream `_auth_header`: `Basic base64("<api_key>:X")`.
fn auth_header(api_key: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{api_key}:X"));
    format!("Basic {encoded}")
}

/// Upstream headers, in insertion order.
fn headers(api_key: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), auth_header(api_key)),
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

fn is_falsy(value: &Value) -> bool {
    !is_truthy(value)
}

/// Upstream `"error" in data` for a decoded object.
fn is_error(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.contains_key("error"))
}

/// Python slicing by character (R-013).
fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

fn field(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

fn field_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// `(value.get(key) or "")[:500]`.
fn truncated_text(value: &Value, key: &str) -> String {
    match value.get(key).filter(|value| is_truthy(value)) {
        Some(Value::String(text)) => truncate(text, 500),
        Some(_) => String::new(),
        None => String::new(),
    }
}

fn split_tags(tags: &str) -> Vec<String> {
    tags.split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect()
}

fn optional_integer(args: &Map<String, Value>, name: &str) -> Option<i64> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Required integer that must be truthy (upstream `if not ticket_id:`).
fn required_integer(args: &Map<String, Value>, name: &str) -> Result<i64, Value> {
    match optional_integer(args, name) {
        Some(value) if value != 0 => Ok(value),
        _ => Err(error_object(format!("{name} is required"))),
    }
}

/// Optional string distinguishing "absent/null" (`None`) from a present value.
fn optional_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Upstream `value[:500]` for the API error text.
fn transport_error(error: HttpError, api_key: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Freshdesk timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let mut message = message;
            if !api_key.is_empty() {
                message = message.replace(api_key, "[REDACTED]");
            }
            let encoded = auth_header(api_key);
            if !api_key.is_empty() {
                message = message.replace(&encoded, "[REDACTED]");
            }
            error_object(format!("Freshdesk request failed: {message}"))
        }
    }
}

/// Upstream `_request` status mapping and JSON decode.
fn handle_response(response: &HttpResponse) -> Value {
    match response.status {
        401 => error_object("Unauthorized. Check your Freshdesk API key."),
        403 => error_object("Forbidden. Check your Freshdesk permissions."),
        404 => error_object("Not found."),
        429 => error_object("Rate limited. Try again shortly."),
        status if !(200..=202).contains(&status) => error_object(format!(
            "Freshdesk API error {status}: {}",
            truncate(&response.body, 500)
        )),
        _ => serde_json::from_str(&response.body)
            .unwrap_or_else(|_| error_object("Failed to parse Freshdesk response")),
    }
}

async fn send(
    ctx: &ToolContext,
    api_key: &str,
    method: HttpMethod,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let request = HttpRequest {
        method,
        url,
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

// ---------------------------------------------------------------------------
// Projections
// ---------------------------------------------------------------------------

fn extract_ticket(ticket: &Value) -> Value {
    json!({
        "id": field(ticket, "id"),
        "subject": field_or(ticket, "subject", json!("")),
        "description": truncated_text(ticket, "description"),
        "status": field(ticket, "status"),
        "priority": field(ticket, "priority"),
        "type": field(ticket, "type"),
        "tags": field_or(ticket, "tags", json!([])),
        "requester_id": field(ticket, "requester_id"),
        "responder_id": field(ticket, "responder_id"),
        "created_at": field(ticket, "created_at"),
        "updated_at": field(ticket, "updated_at"),
    })
}

fn extract_contact(contact: &Value) -> Value {
    json!({
        "id": field(contact, "id"),
        "name": field(contact, "name"),
        "email": field(contact, "email"),
        "phone": field(contact, "phone"),
        "mobile": field(contact, "mobile"),
        "company_id": field(contact, "company_id"),
        "active": field(contact, "active"),
        "created_at": field(contact, "created_at"),
        "updated_at": field(contact, "updated_at"),
    })
}

fn extract_agent(agent: &Value) -> Value {
    let name = agent
        .get("contact")
        .and_then(|contact| contact.get("name"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "id": field(agent, "id"),
        "contact_id": field(agent, "contact_id"),
        "email": field(agent, "email"),
        "occasional": field(agent, "occasional"),
        "available": field(agent, "available"),
        "name": name,
    })
}

fn extract_group(group: &Value) -> Value {
    json!({
        "id": field(group, "id"),
        "name": field(group, "name"),
        "description": field(group, "description"),
        "unassigned_for": field(group, "unassigned_for"),
        "created_at": field(group, "created_at"),
        "updated_at": field(group, "updated_at"),
    })
}

fn extract_company(company: &Value) -> Value {
    json!({
        "id": field(company, "id"),
        "name": field(company, "name"),
        "description": field(company, "description"),
        "domains": field_or(company, "domains", json!([])),
        "note": field(company, "note"),
        "created_at": field(company, "created_at"),
        "updated_at": field(company, "updated_at"),
    })
}

fn extract_conversation(conversation: &Value) -> Value {
    json!({
        "id": field(conversation, "id"),
        "body_text": truncated_text(conversation, "body_text"),
        "private": field(conversation, "private"),
        "user_id": field(conversation, "user_id"),
        "created_at": field(conversation, "created_at"),
    })
}

fn array_of(data: &Value) -> Vec<Value> {
    data.as_array().cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tickets
// ---------------------------------------------------------------------------

fn handler_list_tickets(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 30).clamp(1, 100);
        let mut query = vec![
            ("page".to_string(), page.to_string()),
            ("per_page".to_string(), per_page.to_string()),
        ];
        if let Some(filter) = optional_string(&args, "filter").filter(|value| !value.is_empty()) {
            query.push(("filter".to_string(), filter));
        }
        if let Some(updated_since) =
            optional_string(&args, "updated_since").filter(|value| !value.is_empty())
        {
            query.push(("updated_since".to_string(), updated_since));
        }

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/tickets", base_url(&domain)),
            query,
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let tickets: Vec<Value> = array_of(&data).iter().map(extract_ticket).collect();
        json!({"tickets": tickets, "count": tickets.len()})
    })
}

fn handler_filter_tickets(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let query = match args.get("query") {
            Some(Value::String(value)) if !value.is_empty() => value.clone(),
            _ => return error_object("query is required"),
        };
        let trimmed = query.trim();
        let query_value = if trimmed.starts_with('"') && trimmed.ends_with('"') {
            trimmed.to_string()
        } else {
            format!("\"{trimmed}\"")
        };
        let page = optional_i64(&args, "page", 1).clamp(1, 10);

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/search/tickets", base_url(&domain)),
            vec![
                ("query".to_string(), query_value),
                ("page".to_string(), page.to_string()),
            ],
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let results = data
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let total = data
            .get("total")
            .cloned()
            .unwrap_or_else(|| json!(results.len()));
        let tickets: Vec<Value> = results.iter().map(extract_ticket).collect();
        json!({"tickets": tickets, "count": tickets.len(), "total": total})
    })
}

fn handler_list_ticket_conversations(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let ticket_id = match required_integer(&args, "ticket_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 30).clamp(1, 100);

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/tickets/{ticket_id}/conversations", base_url(&domain)),
            vec![
                ("page".to_string(), page.to_string()),
                ("per_page".to_string(), per_page.to_string()),
            ],
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let raw = if data.is_array() {
            array_of(&data)
        } else {
            data.get("conversations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let conversations: Vec<Value> = raw.iter().map(extract_conversation).collect();
        json!({"conversations": conversations, "count": conversations.len()})
    })
}

fn handler_get_ticket(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let ticket_id = match required_integer(&args, "ticket_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/tickets/{ticket_id}", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        extract_ticket(&data)
    })
}

fn handler_create_ticket(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let email = optional_string(&args, "email").unwrap_or_default();
        let subject = optional_string(&args, "subject").unwrap_or_default();
        let description = optional_string(&args, "description").unwrap_or_default();
        if email.is_empty() || subject.is_empty() || description.is_empty() {
            return error_object("email, subject, and description are required");
        }

        let mut payload = Map::new();
        payload.insert("email".to_string(), json!(email));
        payload.insert("subject".to_string(), json!(subject));
        payload.insert("description".to_string(), json!(description));
        if let Some(priority) = optional_integer(&args, "priority") {
            payload.insert("priority".to_string(), json!(priority));
        }
        if let Some(status) = optional_integer(&args, "status") {
            payload.insert("status".to_string(), json!(status));
        }
        let tags = optional_string(&args, "tags").unwrap_or_default();
        if !tags.is_empty() {
            payload.insert("tags".to_string(), json!(split_tags(&tags)));
        }

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            format!("{}/tickets", base_url(&domain)),
            Vec::new(),
            Some(Value::Object(payload)),
        )
        .await;
        if is_error(&data) {
            return data;
        }

        let ticket_id = field(&data, "id");
        let url = if is_truthy(&ticket_id) {
            json!(format!("https://{domain}/a/tickets/{ticket_id}"))
        } else {
            Value::Null
        };
        json!({
            "id": ticket_id,
            "subject": field_or(&data, "subject", json!("")),
            "status": field(&data, "status"),
            "url": url,
            "result": "created",
        })
    })
}

fn handler_update_ticket(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let ticket_id = match required_integer(&args, "ticket_id") {
            Ok(value) => value,
            Err(error) => return error,
        };

        let mut updates = Map::new();
        if let Some(status) = optional_integer(&args, "status") {
            updates.insert("status".to_string(), json!(status));
        }
        if let Some(priority) = optional_integer(&args, "priority") {
            updates.insert("priority".to_string(), json!(priority));
        }
        let tags = optional_string(&args, "tags").unwrap_or_default();
        if !tags.is_empty() {
            updates.insert("tags".to_string(), json!(split_tags(&tags)));
        }
        let note = optional_string(&args, "note").unwrap_or_default();
        if updates.is_empty() && note.is_empty() {
            return error_object("At least one field (status, priority, tags, note) is required");
        }

        let ticket_url = format!("{}/tickets/{ticket_id}", base_url(&domain));
        let ticket_data = if updates.is_empty() {
            let data = send(
                &ctx,
                &api_key,
                HttpMethod::Get,
                ticket_url,
                Vec::new(),
                None,
            )
            .await;
            if is_error(&data) {
                return data;
            }
            data
        } else {
            let data = send(
                &ctx,
                &api_key,
                HttpMethod::Put,
                ticket_url,
                Vec::new(),
                Some(Value::Object(updates)),
            )
            .await;
            if is_error(&data) {
                return data;
            }
            data
        };

        let mut result = extract_ticket(&ticket_data);
        if !note.is_empty() {
            let note_private = optional_bool(&args, "note_private", true);
            let note_result = send(
                &ctx,
                &api_key,
                HttpMethod::Post,
                format!("{}/tickets/{ticket_id}/notes", base_url(&domain)),
                Vec::new(),
                Some(json!({"body": note, "private": note_private})),
            )
            .await;
            if let Some(error) = note_result.get("error") {
                result["note_error"] = error.clone();
            }
        }
        result
    })
}

fn handler_add_ticket_reply(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let ticket_id = match required_integer(&args, "ticket_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let reply_body = match args.get("body") {
            Some(Value::String(value)) if !value.is_empty() => value.clone(),
            _ => return error_object("body is required"),
        };
        let public = optional_bool(&args, "public", true);
        let from_email = optional_string(&args, "from_email");

        let (url, payload) = if public {
            let mut payload = Map::new();
            payload.insert("body".to_string(), json!(reply_body));
            if let Some(from_email) = from_email {
                payload.insert("from_email".to_string(), json!(from_email));
            }
            (
                format!("{}/tickets/{ticket_id}/reply", base_url(&domain)),
                Value::Object(payload),
            )
        } else {
            (
                format!("{}/tickets/{ticket_id}/notes", base_url(&domain)),
                json!({"body": reply_body, "private": true}),
            )
        };

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            url,
            Vec::new(),
            Some(payload),
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let body_value = match data.get("body") {
            Some(value) if is_truthy(value) => value.clone(),
            _ => data.get("body_text").cloned().unwrap_or_else(|| json!("")),
        };
        json!({
            "id": field(&data, "id"),
            "body": body_value,
            "public": public,
            "created_at": field(&data, "created_at"),
        })
    })
}

// ---------------------------------------------------------------------------
// Contacts
// ---------------------------------------------------------------------------

fn handler_list_contacts(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 30).clamp(1, 100);
        let mut query = vec![
            ("page".to_string(), page.to_string()),
            ("per_page".to_string(), per_page.to_string()),
        ];
        if let Some(email) = optional_string(&args, "email").filter(|value| !value.is_empty()) {
            query.push(("email".to_string(), email));
        }

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/contacts", base_url(&domain)),
            query,
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let contacts: Vec<Value> = array_of(&data).iter().map(extract_contact).collect();
        json!({"contacts": contacts, "count": contacts.len()})
    })
}

fn handler_get_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let contact_id = optional_integer(&args, "contact_id").filter(|value| *value != 0);
        let email = optional_string(&args, "email").filter(|value| !value.is_empty());
        if contact_id.is_none() && email.is_none() {
            return error_object("contact_id or email is required");
        }

        if let Some(contact_id) = contact_id {
            let data = send(
                &ctx,
                &api_key,
                HttpMethod::Get,
                format!("{}/contacts/{contact_id}", base_url(&domain)),
                Vec::new(),
                None,
            )
            .await;
            if is_error(&data) {
                return data;
            }
            return extract_contact(&data);
        }

        let email = email.unwrap_or_default();
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/contacts", base_url(&domain)),
            vec![("email".to_string(), email)],
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        if is_falsy(&data) {
            return error_object("Contact not found");
        }
        let contact = if data.is_array() {
            data.get(0).cloned().unwrap_or(Value::Null)
        } else {
            data
        };
        if contact.is_object() {
            extract_contact(&contact)
        } else {
            error_object("Contact not found")
        }
    })
}

fn handler_create_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let email = optional_string(&args, "email").unwrap_or_default();
        if email.is_empty() {
            return error_object("email is required");
        }

        let mut payload = Map::new();
        payload.insert("email".to_string(), json!(email));
        if let Some(name) = optional_string(&args, "name").filter(|value| !value.is_empty()) {
            payload.insert("name".to_string(), json!(name));
        }
        if let Some(phone) = optional_string(&args, "phone").filter(|value| !value.is_empty()) {
            payload.insert("phone".to_string(), json!(phone));
        }
        if let Some(company_id) = optional_integer(&args, "company_id") {
            payload.insert("company_id".to_string(), json!(company_id));
        }

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Post,
            format!("{}/contacts", base_url(&domain)),
            Vec::new(),
            Some(Value::Object(payload)),
        )
        .await;
        if is_error(&data) {
            return data;
        }
        extract_contact(&data)
    })
}

fn handler_update_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let contact_id = match required_integer(&args, "contact_id") {
            Ok(value) => value,
            Err(error) => return error,
        };

        let mut payload = Map::new();
        if let Some(name) = optional_string(&args, "name") {
            payload.insert("name".to_string(), json!(name));
        }
        // Upstream `is not None`: an explicit empty string is kept.
        for (name, key) in [("email", "email"), ("phone", "phone")] {
            if let Some(value) = optional_string(&args, name) {
                payload.insert(key.to_string(), json!(value));
            }
        }
        if let Some(company_id) = optional_integer(&args, "company_id") {
            payload.insert("company_id".to_string(), json!(company_id));
        }
        if payload.is_empty() {
            return error_object("At least one field (name, email, phone, company_id) is required");
        }

        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Put,
            format!("{}/contacts/{contact_id}", base_url(&domain)),
            Vec::new(),
            Some(Value::Object(payload)),
        )
        .await;
        if is_error(&data) {
            return data;
        }
        extract_contact(&data)
    })
}

// ---------------------------------------------------------------------------
// Agents, groups, companies
// ---------------------------------------------------------------------------

fn handler_list_agents(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 30).clamp(1, 100);
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/agents", base_url(&domain)),
            vec![
                ("page".to_string(), page.to_string()),
                ("per_page".to_string(), per_page.to_string()),
            ],
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let agents: Vec<Value> = array_of(&data).iter().map(extract_agent).collect();
        json!({"agents": agents, "count": agents.len()})
    })
}

fn handler_get_agent(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let agent_id = match required_integer(&args, "agent_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/agents/{agent_id}", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        extract_agent(&data)
    })
}

fn handler_list_groups(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 30).clamp(1, 100);
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/groups", base_url(&domain)),
            vec![
                ("page".to_string(), page.to_string()),
                ("per_page".to_string(), per_page.to_string()),
            ],
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let groups: Vec<Value> = array_of(&data).iter().map(extract_group).collect();
        json!({"groups": groups, "count": groups.len()})
    })
}

fn handler_get_group(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let group_id = match required_integer(&args, "group_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/groups/{group_id}", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        extract_group(&data)
    })
}

fn handler_list_companies(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 30).clamp(1, 100);
        let mut query = vec![
            ("page".to_string(), page.to_string()),
            ("per_page".to_string(), per_page.to_string()),
        ];
        if let Some(updated_since) =
            optional_string(&args, "updated_since").filter(|value| !value.is_empty())
        {
            query.push(("updated_since".to_string(), updated_since));
        }
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/companies", base_url(&domain)),
            query,
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        let companies: Vec<Value> = array_of(&data).iter().map(extract_company).collect();
        json!({"companies": companies, "count": companies.len()})
    })
}

fn handler_get_company(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (api_key, domain) = match resolve(&ctx) {
            Ok(resolved) => resolved,
            Err(error) => return error,
        };
        let company_id = match required_integer(&args, "company_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send(
            &ctx,
            &api_key,
            HttpMethod::Get,
            format!("{}/companies/{company_id}", base_url(&domain)),
            Vec::new(),
            None,
        )
        .await;
        if is_error(&data) {
            return data;
        }
        extract_company(&data)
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
                "freshdesk_list_tickets",
                "List tickets in Freshdesk.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(30)),
                    optional("filter", "string", json!(null)),
                    optional("updated_since", "string", json!(null)),
                ],
            ),
            handler_list_tickets,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_filter_tickets",
                "Search/filter Freshdesk tickets by query.",
                vec![
                    ParamDef::required("query", "string"),
                    optional("page", "integer", json!(1)),
                ],
            ),
            handler_filter_tickets,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_list_ticket_conversations",
                "List conversations (replies and notes) for a Freshdesk ticket.",
                vec![
                    ParamDef::required("ticket_id", "integer"),
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(30)),
                ],
            ),
            handler_list_ticket_conversations,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_get_ticket",
                "Get details about a specific Freshdesk ticket.",
                vec![ParamDef::required("ticket_id", "integer")],
            ),
            handler_get_ticket,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_create_ticket",
                "Create a new Freshdesk ticket.",
                vec![
                    ParamDef::required("email", "string"),
                    ParamDef::required("subject", "string"),
                    ParamDef::required("description", "string"),
                    optional("priority", "integer", json!(null)),
                    optional("status", "integer", json!(null)),
                    optional("tags", "string", json!("")),
                ],
            ),
            handler_create_ticket,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_update_ticket",
                "Update a Freshdesk ticket and optionally add a note.",
                vec![
                    ParamDef::required("ticket_id", "integer"),
                    optional("status", "integer", json!(null)),
                    optional("priority", "integer", json!(null)),
                    optional("tags", "string", json!("")),
                    optional("note", "string", json!("")),
                    optional("note_private", "boolean", json!(true)),
                ],
            ),
            handler_update_ticket,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_add_ticket_reply",
                "Add a reply to a Freshdesk ticket.",
                vec![
                    ParamDef::required("ticket_id", "integer"),
                    ParamDef::required("body", "string"),
                    optional("public", "boolean", json!(true)),
                    optional("from_email", "string", json!(null)),
                ],
            ),
            handler_add_ticket_reply,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_list_contacts",
                "List contacts in Freshdesk, optionally filtered by email.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(30)),
                    optional("email", "string", json!(null)),
                ],
            ),
            handler_list_contacts,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_get_contact",
                "Get a Freshdesk contact by ID or email.",
                vec![
                    optional("contact_id", "integer", json!(null)),
                    optional("email", "string", json!(null)),
                ],
            ),
            handler_get_contact,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_create_contact",
                "Create a new Freshdesk contact.",
                vec![
                    ParamDef::required("email", "string"),
                    optional("name", "string", json!(null)),
                    optional("phone", "string", json!(null)),
                    optional("company_id", "integer", json!(null)),
                ],
            ),
            handler_create_contact,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_update_contact",
                "Update a Freshdesk contact.",
                vec![
                    ParamDef::required("contact_id", "integer"),
                    optional("name", "string", json!(null)),
                    optional("email", "string", json!(null)),
                    optional("phone", "string", json!(null)),
                    optional("company_id", "integer", json!(null)),
                ],
            ),
            handler_update_contact,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_list_agents",
                "List agents in Freshdesk.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(30)),
                ],
            ),
            handler_list_agents,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_get_agent",
                "Get a single Freshdesk agent by ID.",
                vec![ParamDef::required("agent_id", "integer")],
            ),
            handler_get_agent,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_list_groups",
                "List groups in Freshdesk.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(30)),
                ],
            ),
            handler_list_groups,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_get_group",
                "Get a single Freshdesk group by ID.",
                vec![ParamDef::required("group_id", "integer")],
            ),
            handler_get_group,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_list_companies",
                "List companies in Freshdesk.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(30)),
                    optional("updated_since", "string", json!(null)),
                ],
            ),
            handler_list_companies,
        ),
        RegisteredTool::new(
            definition(
                "freshdesk_get_company",
                "Get a single Freshdesk company by ID.",
                vec![ParamDef::required("company_id", "integer")],
            ),
            handler_get_company,
        ),
    ]
}
