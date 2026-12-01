//! Pipedrive CRM deals, persons, organizations, activities and notes
//! (13 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/pipedrive_tool/pipedrive_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/pipedrive.py` (`pipedrive` ->
//! `PIPEDRIVE_API_TOKEN`, plus `PIPEDRIVE_DOMAIN`). Contract:
//! `contracts/integration-tools.json` module `pipedrive_tool`. Go reference:
//! none (`go_hive` has no Pipedrive integration); Python is the parity source.
//!
//! Parity: the API root is `PIPEDRIVE_DOMAIN` (default
//! `https://api.pipedrive.com/v1`, trailing `/` stripped, `https://` added
//! when the scheme is missing) and every request carries `api_token` first in
//! the query, then the action parameters in upstream insertion order. Bodies
//! preserve upstream insertion order and truthiness (`0`, `""`, empty lists
//! are omitted). Status mapping matches `_get`/`_post`/`_put` (401 text,
//! 404 `Not found`, `Pipedrive API error <status>: <body[:500]>`, POST
//! accepts 200/201, PUT accepts 200), with the upstream projections and
//! defaults. Upstream's `_delete` helper is unused by every action, so it is
//! not ported.
//!
//! Known differences: invalid JSON bodies return
//! `Pipedrive request failed: invalid JSON response` instead of raising
//! `JSONDecodeError` (R-036). The API token is redacted from surfaced
//! transport messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "pipedrive_tool";
/// Default API root when `PIPEDRIVE_DOMAIN` is unset.
pub const DEFAULT_API_BASE: &str = "https://api.pipedrive.com/v1";
/// Upstream timeout (`httpx` calls with `timeout=30.0`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/pipedrive.py`.
pub const CREDENTIAL_NAME: &str = "pipedrive";
/// Environment variable backing the API token.
pub const ENV_VAR: &str = "PIPEDRIVE_API_TOKEN";
/// Environment variable holding the custom domain.
pub const DOMAIN_ENV_VAR: &str = "PIPEDRIVE_DOMAIN";

// ---------------------------------------------------------------------------
// Credentials and base URL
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
        "error": "PIPEDRIVE_API_TOKEN not set",
        "help": "Get your API token from Pipedrive Settings > Personal preferences > API",
    })
}

/// Upstream `_base_url()` for an explicit domain value.
pub fn base_url_for(domain: Option<&str>) -> String {
    match domain.filter(|value| !value.is_empty()) {
        Some(domain) => {
            let domain = domain.trim_end_matches('/');
            let domain = if domain.starts_with("http") {
                domain.to_string()
            } else {
                format!("https://{domain}")
            };
            format!("{domain}/api/v1")
        }
        None => DEFAULT_API_BASE.to_string(),
    }
}

/// Upstream `_base_url()` (reads `PIPEDRIVE_DOMAIN` at call time).
pub fn base_url() -> String {
    let domain = std::env::var(DOMAIN_ENV_VAR).ok();
    base_url_for(domain.as_deref())
}

// ---------------------------------------------------------------------------
// Requests and response handling
// ---------------------------------------------------------------------------

/// Upstream HTTP helper: `GET`, `POST` or `PUT` (upstream's unused `_delete`
/// helper has no action, so it is not ported).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Call {
    Get,
    Post,
    Put,
}

impl Call {
    fn method(self) -> HttpMethod {
        match self {
            Self::Get => HttpMethod::Get,
            Self::Post => HttpMethod::Post,
            Self::Put => HttpMethod::Put,
        }
    }
}

/// Python `text[:limit]` by characters (R-013).
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn unauthorized() -> Value {
    error_object("Unauthorized. Check your PIPEDRIVE_API_TOKEN.")
}

fn api_error(status: u16, body: &str) -> Value {
    error_object(format!(
        "Pipedrive API error {status}: {}",
        truncate(body, 500)
    ))
}

fn parse_body(body: &str) -> Value {
    match serde_json::from_str::<Value>(body) {
        Ok(value) => value,
        Err(_) => error_object("Pipedrive request failed: invalid JSON response"),
    }
}

fn status_result(call: Call, status: u16, body: &str) -> Result<Value, Value> {
    match call {
        Call::Get => {
            if status == 401 {
                Err(unauthorized())
            } else if status == 404 {
                Err(error_object("Not found"))
            } else if status != 200 {
                Err(api_error(status, body))
            } else {
                Ok(parse_body(body))
            }
        }
        Call::Post => {
            if status == 401 {
                Err(unauthorized())
            } else if status != 200 && status != 201 {
                Err(api_error(status, body))
            } else {
                Ok(parse_body(body))
            }
        }
        Call::Put => {
            if status == 401 {
                Err(unauthorized())
            } else if status != 200 {
                Err(api_error(status, body))
            } else {
                Ok(parse_body(body))
            }
        }
    }
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Pipedrive timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = message.replace(token, "[REDACTED]");
            error_object(format!("Pipedrive request failed: {message}"))
        }
    }
}

async fn call(
    ctx: &ToolContext,
    token: &str,
    call: Call,
    endpoint: &str,
    params: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let mut query = vec![("api_token".to_string(), token.to_string())];
    query.extend(params);
    let request = HttpRequest {
        method: call.method(),
        url: format!("{}/{endpoint}", base_url()),
        query,
        headers: Vec::new(),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => match status_result(call, response.status, &response.body) {
            Ok(value) => value,
            Err(error) => error,
        },
        Err(error) => transport_error(error, token),
    }
}

// ---------------------------------------------------------------------------
// JSON / Python-semantics helpers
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

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// `(value or {}).get("name", "")` for nested person/organization objects.
fn nested_name(value: Option<&Value>) -> Value {
    match value {
        Some(value) if is_truthy(value) => get_or(value, "name", json!("")),
        _ => json!(""),
    }
}

/// First `{"value": ...}` entry of an email/phone array.
fn first_contact_value(list: Option<&Value>) -> Value {
    list.and_then(Value::as_array)
        .and_then(|items| items.first())
        .map_or_else(|| json!(""), |item| get_or(item, "value", json!("")))
}

/// Whether a response object reports `success`.
fn succeeded(data: &Value) -> bool {
    data.get("success").is_some_and(is_truthy)
}

/// Upstream `data.get("error", default)` when `success` is falsy.
fn failure(default: &str) -> Value {
    error_object(default)
}

fn optional_f64(args: &Map<String, Value>, name: &str, default: f64) -> f64 {
    match args.get(name) {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(default),
        Some(Value::String(text)) => text.parse().unwrap_or(default),
        _ => default,
    }
}

fn clamp(value: i64, low: i64, high: i64) -> i64 {
    value.max(low).min(high)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_deals(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let params = vec![
            ("status".to_string(), optional_str(&args, "status", "open")),
            (
                "limit".to_string(),
                clamp(optional_i64(&args, "limit", 50), 1, 500).to_string(),
            ),
            (
                "start".to_string(),
                optional_i64(&args, "start", 0).to_string(),
            ),
        ];
        let data = call(&ctx, &token, Call::Get, "deals", params, None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Unknown Pipedrive error");
        }
        let deals: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|deal| {
                        json!({
                            "id": get_or(deal, "id", Value::Null),
                            "title": get_or(deal, "title", json!("")),
                            "value": get_or(deal, "value", json!(0)),
                            "currency": get_or(deal, "currency", json!("")),
                            "status": get_or(deal, "status", json!("")),
                            "person_name": nested_name(deal.get("person_id")),
                            "org_name": nested_name(deal.get("org_id")),
                            "stage_id": get_or(deal, "stage_id", Value::Null),
                            "add_time": get_or(deal, "add_time", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"deals": deals, "count": deals.len()})
    })
}

fn handler_get_deal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let deal_id = optional_i64(&args, "deal_id", 0);
        if deal_id == 0 {
            return error_object("deal_id is required");
        }
        let data = call(
            &ctx,
            &token,
            Call::Get,
            &format!("deals/{deal_id}"),
            Vec::new(),
            None,
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Deal not found");
        }
        let deal = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "id": get_or(&deal, "id", Value::Null),
            "title": get_or(&deal, "title", json!("")),
            "value": get_or(&deal, "value", json!(0)),
            "currency": get_or(&deal, "currency", json!("")),
            "status": get_or(&deal, "status", json!("")),
            "person_name": nested_name(deal.get("person_id")),
            "org_name": nested_name(deal.get("org_id")),
            "stage_id": get_or(&deal, "stage_id", Value::Null),
            "pipeline_id": get_or(&deal, "pipeline_id", Value::Null),
            "expected_close_date": get_or(&deal, "expected_close_date", json!("")),
            "probability": get_or(&deal, "probability", Value::Null),
            "add_time": get_or(&deal, "add_time", json!("")),
            "won_time": get_or(&deal, "won_time", json!("")),
            "lost_time": get_or(&deal, "lost_time", json!("")),
            "lost_reason": get_or(&deal, "lost_reason", json!("")),
        })
    })
}

fn handler_create_deal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let title = optional_str(&args, "title", "");
        if title.is_empty() {
            return error_object("title is required");
        }

        let value = optional_f64(&args, "value", 0.0);
        let currency = optional_str(&args, "currency", "USD");
        let person_id = optional_i64(&args, "person_id", 0);
        let org_id = optional_i64(&args, "org_id", 0);
        let stage_id = optional_i64(&args, "stage_id", 0);
        let mut body = Map::new();
        body.insert("title".to_string(), json!(title));
        if value != 0.0 {
            body.insert("value".to_string(), json!(value));
            body.insert("currency".to_string(), json!(currency));
        }
        if person_id != 0 {
            body.insert("person_id".to_string(), json!(person_id));
        }
        if org_id != 0 {
            body.insert("org_id".to_string(), json!(org_id));
        }
        if stage_id != 0 {
            body.insert("stage_id".to_string(), json!(stage_id));
        }

        let data = call(
            &ctx,
            &token,
            Call::Post,
            "deals",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Failed to create deal");
        }
        let deal = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "id": get_or(&deal, "id", Value::Null),
            "title": get_or(&deal, "title", json!("")),
            "status": "created",
        })
    })
}

fn handler_list_persons(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let params = vec![
            (
                "limit".to_string(),
                clamp(optional_i64(&args, "limit", 50), 1, 500).to_string(),
            ),
            (
                "start".to_string(),
                optional_i64(&args, "start", 0).to_string(),
            ),
        ];
        let data = call(&ctx, &token, Call::Get, "persons", params, None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Unknown error");
        }
        let persons: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|person| {
                        json!({
                            "id": get_or(person, "id", Value::Null),
                            "name": get_or(person, "name", json!("")),
                            "email": first_contact_value(person.get("email")),
                            "phone": first_contact_value(person.get("phone")),
                            "org_name": nested_name(person.get("org_id")),
                            "open_deals_count": get_or(person, "open_deals_count", json!(0)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"persons": persons, "count": persons.len()})
    })
}

fn handler_search_persons(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let query = optional_str(&args, "query", "");
        if query.is_empty() {
            return error_object("query is required");
        }
        let params = vec![
            ("term".to_string(), query.clone()),
            (
                "limit".to_string(),
                clamp(optional_i64(&args, "limit", 20), 1, 100).to_string(),
            ),
        ];
        let data = call(&ctx, &token, Call::Get, "persons/search", params, None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Search failed");
        }
        let items = data
            .get("data")
            .and_then(|data| data.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let results: Vec<Value> = items
            .iter()
            .map(|item| {
                let person = item.get("item").cloned().unwrap_or_else(|| json!({}));
                let email = person
                    .get("emails")
                    .and_then(Value::as_array)
                    .and_then(|emails| emails.first())
                    .cloned()
                    .unwrap_or_else(|| json!(""));
                let phone = person
                    .get("phones")
                    .and_then(Value::as_array)
                    .and_then(|phones| phones.first())
                    .cloned()
                    .unwrap_or_else(|| json!(""));
                json!({
                    "id": get_or(&person, "id", Value::Null),
                    "name": get_or(&person, "name", json!("")),
                    "email": email,
                    "phone": phone,
                    "org_name": nested_name(person.get("organization")),
                })
            })
            .collect();
        json!({"query": query, "results": results})
    })
}

fn handler_list_organizations(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let params = vec![
            (
                "limit".to_string(),
                clamp(optional_i64(&args, "limit", 50), 1, 500).to_string(),
            ),
            (
                "start".to_string(),
                optional_i64(&args, "start", 0).to_string(),
            ),
        ];
        let data = call(&ctx, &token, Call::Get, "organizations", params, None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Unknown error");
        }
        let organizations: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|organization| {
                        json!({
                            "id": get_or(organization, "id", Value::Null),
                            "name": get_or(organization, "name", json!("")),
                            "address": get_or(organization, "address", json!("")),
                            "open_deals_count": get_or(
                                organization,
                                "open_deals_count",
                                json!(0),
                            ),
                            "people_count": get_or(organization, "people_count", json!(0)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"organizations": organizations, "count": organizations.len()})
    })
}

fn handler_list_activities(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let mut params = vec![
            (
                "limit".to_string(),
                clamp(optional_i64(&args, "limit", 50), 1, 500).to_string(),
            ),
            (
                "start".to_string(),
                optional_i64(&args, "start", 0).to_string(),
            ),
        ];
        let done = optional_str(&args, "done", "");
        if !done.is_empty() {
            params.push(("done".to_string(), done));
        }
        let activity_type = optional_str(&args, "activity_type", "");
        if !activity_type.is_empty() {
            params.push(("type".to_string(), activity_type));
        }
        let data = call(&ctx, &token, Call::Get, "activities", params, None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Unknown error");
        }
        let activities: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|activity| {
                        let note = match activity.get("note") {
                            Some(value) if is_truthy(value) => {
                                let text = match value {
                                    Value::String(text) => text.clone(),
                                    other => other.to_string(),
                                };
                                json!(truncate(&text, 200))
                            }
                            _ => json!(""),
                        };
                        json!({
                            "id": get_or(activity, "id", Value::Null),
                            "subject": get_or(activity, "subject", json!("")),
                            "type": get_or(activity, "type", json!("")),
                            "done": get_or(activity, "done", json!(false)),
                            "due_date": get_or(activity, "due_date", json!("")),
                            "due_time": get_or(activity, "due_time", json!("")),
                            "deal_title": get_or(activity, "deal_title", json!("")),
                            "person_name": get_or(activity, "person_name", json!("")),
                            "org_name": get_or(activity, "org_name", json!("")),
                            "note": note,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"activities": activities, "count": activities.len()})
    })
}

fn handler_list_pipelines(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let _ = &args;
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let data = call(&ctx, &token, Call::Get, "pipelines", Vec::new(), None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Unknown error");
        }
        let pipelines: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|pipeline| {
                        json!({
                            "id": get_or(pipeline, "id", Value::Null),
                            "name": get_or(pipeline, "name", json!("")),
                            "active": get_or(pipeline, "active", json!(false)),
                            "deal_probability": get_or(
                                pipeline,
                                "deal_probability",
                                json!(false),
                            ),
                            "order_nr": get_or(pipeline, "order_nr", json!(0)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"pipelines": pipelines})
    })
}

fn handler_list_stages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let pipeline_id = optional_i64(&args, "pipeline_id", 0);
        let mut params = Vec::new();
        if pipeline_id != 0 {
            params.push(("pipeline_id".to_string(), pipeline_id.to_string()));
        }
        let data = call(&ctx, &token, Call::Get, "stages", params, None).await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Unknown error");
        }
        let stages: Vec<Value> = data
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|stage| {
                        json!({
                            "id": get_or(stage, "id", Value::Null),
                            "name": get_or(stage, "name", json!("")),
                            "pipeline_id": get_or(stage, "pipeline_id", Value::Null),
                            "order_nr": get_or(stage, "order_nr", json!(0)),
                            "active_flag": get_or(stage, "active_flag", json!(true)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"stages": stages})
    })
}

fn handler_add_note(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let content = optional_str(&args, "content", "");
        if content.is_empty() {
            return error_object("content is required");
        }
        let deal_id = optional_i64(&args, "deal_id", 0);
        let person_id = optional_i64(&args, "person_id", 0);
        let org_id = optional_i64(&args, "org_id", 0);
        if deal_id == 0 && person_id == 0 && org_id == 0 {
            return error_object("At least one of deal_id, person_id, or org_id is required");
        }

        let mut body = Map::new();
        body.insert("content".to_string(), json!(content));
        if deal_id != 0 {
            body.insert("deal_id".to_string(), json!(deal_id));
        }
        if person_id != 0 {
            body.insert("person_id".to_string(), json!(person_id));
        }
        if org_id != 0 {
            body.insert("org_id".to_string(), json!(org_id));
        }
        let data = call(
            &ctx,
            &token,
            Call::Post,
            "notes",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Failed to add note");
        }
        json!({
            "id": data
                .get("data")
                .and_then(|data| data.get("id"))
                .cloned()
                .unwrap_or(Value::Null),
            "status": "created",
        })
    })
}

fn handler_update_deal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let deal_id = optional_i64(&args, "deal_id", 0);
        if deal_id == 0 {
            return error_object("deal_id is required");
        }

        let title = optional_str(&args, "title", "");
        let value = optional_f64(&args, "value", 0.0);
        let currency = optional_str(&args, "currency", "");
        let status = optional_str(&args, "status", "");
        let stage_id = optional_i64(&args, "stage_id", 0);
        let expected_close_date = optional_str(&args, "expected_close_date", "");
        let lost_reason = optional_str(&args, "lost_reason", "");
        let mut body = Map::new();
        if !title.is_empty() {
            body.insert("title".to_string(), json!(title));
        }
        if value != 0.0 {
            body.insert("value".to_string(), json!(value));
        }
        if !currency.is_empty() {
            body.insert("currency".to_string(), json!(currency));
        }
        if !status.is_empty() {
            body.insert("status".to_string(), json!(status));
        }
        if stage_id != 0 {
            body.insert("stage_id".to_string(), json!(stage_id));
        }
        if !expected_close_date.is_empty() {
            body.insert(
                "expected_close_date".to_string(),
                json!(expected_close_date),
            );
        }
        if !lost_reason.is_empty() {
            body.insert("lost_reason".to_string(), json!(lost_reason));
        }
        if body.is_empty() {
            return error_object("At least one field to update is required");
        }

        let data = call(
            &ctx,
            &token,
            Call::Put,
            &format!("deals/{deal_id}"),
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Failed to update deal");
        }
        let deal = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "id": get_or(&deal, "id", Value::Null),
            "title": get_or(&deal, "title", json!("")),
            "status": get_or(&deal, "status", json!("")),
            "result": "updated",
        })
    })
}

fn handler_create_person(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let name = optional_str(&args, "name", "");
        if name.is_empty() {
            return error_object("name is required");
        }
        let email = optional_str(&args, "email", "");
        let phone = optional_str(&args, "phone", "");
        let org_id = optional_i64(&args, "org_id", 0);
        let mut body = Map::new();
        body.insert("name".to_string(), json!(name));
        if !email.is_empty() {
            body.insert(
                "email".to_string(),
                json!([{"value": email, "primary": true, "label": "work"}]),
            );
        }
        if !phone.is_empty() {
            body.insert(
                "phone".to_string(),
                json!([{"value": phone, "primary": true, "label": "work"}]),
            );
        }
        if org_id != 0 {
            body.insert("org_id".to_string(), json!(org_id));
        }

        let data = call(
            &ctx,
            &token,
            Call::Post,
            "persons",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Failed to create person");
        }
        let person = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "id": get_or(&person, "id", Value::Null),
            "name": get_or(&person, "name", json!("")),
            "status": "created",
        })
    })
}

fn handler_create_activity(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let subject = optional_str(&args, "subject", "");
        if subject.is_empty() {
            return error_object("subject is required");
        }
        let activity_type = optional_str(&args, "activity_type", "task");
        let due_date = optional_str(&args, "due_date", "");
        let due_time = optional_str(&args, "due_time", "");
        let deal_id = optional_i64(&args, "deal_id", 0);
        let person_id = optional_i64(&args, "person_id", 0);
        let org_id = optional_i64(&args, "org_id", 0);
        let note = optional_str(&args, "note", "");
        let mut body = Map::new();
        body.insert("subject".to_string(), json!(subject));
        body.insert("type".to_string(), json!(activity_type));
        if !due_date.is_empty() {
            body.insert("due_date".to_string(), json!(due_date));
        }
        if !due_time.is_empty() {
            body.insert("due_time".to_string(), json!(due_time));
        }
        if deal_id != 0 {
            body.insert("deal_id".to_string(), json!(deal_id));
        }
        if person_id != 0 {
            body.insert("person_id".to_string(), json!(person_id));
        }
        if org_id != 0 {
            body.insert("org_id".to_string(), json!(org_id));
        }
        if !note.is_empty() {
            body.insert("note".to_string(), json!(note));
        }

        let data = call(
            &ctx,
            &token,
            Call::Post,
            "activities",
            Vec::new(),
            Some(Value::Object(body)),
        )
        .await;
        if data.get("error").is_some() {
            return data;
        }
        if !succeeded(&data) {
            return failure("Failed to create activity");
        }
        let activity = data.get("data").cloned().unwrap_or_else(|| json!({}));
        json!({
            "id": get_or(&activity, "id", Value::Null),
            "subject": get_or(&activity, "subject", json!("")),
            "type": get_or(&activity, "type", json!("")),
            "status": "created",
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
                "pipedrive_list_deals",
                "List deals from Pipedrive CRM.",
                vec![
                    ParamDef::optional("status", "string", json!("open")),
                    ParamDef::optional("limit", "integer", json!(50)),
                    ParamDef::optional("start", "integer", json!(0)),
                ],
            ),
            handler_list_deals,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_get_deal",
                "Get details of a specific Pipedrive deal.",
                vec![ParamDef::required("deal_id", "integer")],
            ),
            handler_get_deal,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_create_deal",
                "Create a new deal in Pipedrive.",
                vec![
                    ParamDef::required("title", "string"),
                    ParamDef::optional("value", "number", json!(0)),
                    ParamDef::optional("currency", "string", json!("USD")),
                    ParamDef::optional("person_id", "integer", json!(0)),
                    ParamDef::optional("org_id", "integer", json!(0)),
                    ParamDef::optional("stage_id", "integer", json!(0)),
                ],
            ),
            handler_create_deal,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_list_persons",
                "List persons (contacts) from Pipedrive.",
                vec![
                    ParamDef::optional("limit", "integer", json!(50)),
                    ParamDef::optional("start", "integer", json!(0)),
                ],
            ),
            handler_list_persons,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_search_persons",
                "Search for persons in Pipedrive by name, email, or phone.",
                vec![
                    ParamDef::required("query", "string"),
                    ParamDef::optional("limit", "integer", json!(20)),
                ],
            ),
            handler_search_persons,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_list_organizations",
                "List organizations from Pipedrive.",
                vec![
                    ParamDef::optional("limit", "integer", json!(50)),
                    ParamDef::optional("start", "integer", json!(0)),
                ],
            ),
            handler_list_organizations,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_list_activities",
                "List activities (calls, meetings, tasks, etc.) from Pipedrive.",
                vec![
                    ParamDef::optional("done", "string", json!("")),
                    ParamDef::optional("activity_type", "string", json!("")),
                    ParamDef::optional("limit", "integer", json!(50)),
                    ParamDef::optional("start", "integer", json!(0)),
                ],
            ),
            handler_list_activities,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_list_pipelines",
                "List all sales pipelines in Pipedrive.",
                vec![],
            ),
            handler_list_pipelines,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_list_stages",
                "List pipeline stages in Pipedrive.",
                vec![ParamDef::optional("pipeline_id", "integer", json!(0))],
            ),
            handler_list_stages,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_add_note",
                "Add a note to a deal, person, or organization in Pipedrive.",
                vec![
                    ParamDef::required("content", "string"),
                    ParamDef::optional("deal_id", "integer", json!(0)),
                    ParamDef::optional("person_id", "integer", json!(0)),
                    ParamDef::optional("org_id", "integer", json!(0)),
                ],
            ),
            handler_add_note,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_update_deal",
                "Update an existing Pipedrive deal.",
                vec![
                    ParamDef::required("deal_id", "integer"),
                    ParamDef::optional("title", "string", json!("")),
                    ParamDef::optional("value", "number", json!(0)),
                    ParamDef::optional("currency", "string", json!("")),
                    ParamDef::optional("status", "string", json!("")),
                    ParamDef::optional("stage_id", "integer", json!(0)),
                    ParamDef::optional("expected_close_date", "string", json!("")),
                    ParamDef::optional("lost_reason", "string", json!("")),
                ],
            ),
            handler_update_deal,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_create_person",
                "Create a new person (contact) in Pipedrive.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::optional("email", "string", json!("")),
                    ParamDef::optional("phone", "string", json!("")),
                    ParamDef::optional("org_id", "integer", json!(0)),
                ],
            ),
            handler_create_person,
        ),
        RegisteredTool::new(
            definition(
                "pipedrive_create_activity",
                "Create a new activity (call, meeting, task, etc.) in Pipedrive.",
                vec![
                    ParamDef::required("subject", "string"),
                    ParamDef::optional("activity_type", "string", json!("task")),
                    ParamDef::optional("due_date", "string", json!("")),
                    ParamDef::optional("due_time", "string", json!("")),
                    ParamDef::optional("deal_id", "integer", json!(0)),
                    ParamDef::optional("person_id", "integer", json!(0)),
                    ParamDef::optional("org_id", "integer", json!(0)),
                    ParamDef::optional("note", "string", json!("")),
                ],
            ),
            handler_create_activity,
        ),
    ]
}
