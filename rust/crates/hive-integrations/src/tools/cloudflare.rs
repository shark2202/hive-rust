//! Cloudflare zones, DNS, security, analytics and account management
//! (54 actions).
//!
//! Trace: TOOL-05. Upstream:
//! `tools/src/aden_tools/tools/cloudflare_tool/cloudflare_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/cloudflare.py` (`cloudflare` ->
//! `CLOUDFLARE_API_TOKEN`, credential id `cloudflare_api_token`). Contract:
//! `contracts/integration-tools.json` module `cloudflare_tool`.
//!
//! Parity: every action calls `https://api.cloudflare.com/client/v4` with the
//! upstream headers (`Authorization: Bearer <token>` and
//! `Content-Type: application/json`), a 30 s timeout, query parameters in
//! upstream insertion order (`page`/`per_page` first, then optional filters,
//! with `per_page` clamped to 100 and `page` floored at 1 for the two paginated
//! zone/DNS lists), JSON bodies in upstream key order, and the upstream
//! projection of every response (including `.get(...)` defaults, `result_info`
//! totals and the raw arrays returned by account/zone sub-resources).
//!
//! The Cloudflare envelope is handled exactly like `_make_request`: the
//! status dictionary for 401/403/404/429, the `204` success object, the
//! `HTTP <status>: <error>` form (first `errors[0].message`, else the first
//! 500 characters of the body), the `success:false` `errors[0].message`
//! mapping (`Unknown error` when absent), and `result` extraction unless the
//! caller asked for the full envelope (`list_zones`, `list_dns_records`,
//! `list_accounts`).
//!
//! `cloudflare_check_domain_dns_health` performs its own two-step diagnosis:
//! it resolves the zone through `/zones?name=...&per_page=1`, fetches up to
//! 100 DNS records, and returns the upstream issue list (`ZONE_NOT_FOUND`,
//! `ZONE_INACTIVE`, `ROOT_MISSING`, `WWW_MISSING`, `MX_MISSING`,
//! `PROXY_INVALID`) plus the exact summary sentence.
//!
//! Known differences: a missing credential returns the upstream
//! `{"error", "help"}` object before any argument validation; an explicit
//! empty credential override is treated as "not configured" and does not fall
//! through to the environment (keeps tests hermetic, as in `github_tool`); an
//! undecodable or non-object success body returns `{"error": "Unexpected
//! error: ..."}` instead of raising an uncaught `JSONDecodeError` /
//! `AttributeError` (R-011/R-036), and malformed envelope members (for example
//! a non-object element inside `result`) surface as `null` projections instead
//! of raising. Transport failures keep the upstream `Request timed out` /
//! `Request failed: <message>` texts with the token redacted (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_i64,
    optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "cloudflare_tool";
/// Cloudflare API root.
pub const API_BASE: &str = "https://api.cloudflare.com/client/v4";
/// Upstream request timeout (`HEALTH_CHECK_TIMEOUT = 30`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/cloudflare.py`.
pub const CREDENTIAL_NAME: &str = "cloudflare";
/// Credential id registered by `credentials/cloudflare.py`.
pub const CREDENTIAL_ID: &str = "cloudflare_api_token";
/// Environment variable backing the credential in production.
pub const ENV_VAR: &str = "CLOUDFLARE_API_TOKEN";
/// Upstream `MAX_PAGE_SIZE`.
pub const MAX_PAGE_SIZE: i64 = 100;

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// Resolve the API token: credential adapter first, environment fallback.
///
/// An explicit adapter value (even empty) wins; an empty value means "not
/// configured" and does not fall through to the environment, which keeps tests
/// hermetic (same convention as `github_tool`).
fn token(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => match ctx.credentials.get(CREDENTIAL_ID) {
            Some(value) => (!value.is_empty()).then_some(value),
            None => std::env::var(ENV_VAR)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
        },
    }
}

fn auth_error() -> Value {
    json!({
        "error": "CLOUDFLARE_API_TOKEN is required",
        "help": "Set CLOUDFLARE_API_TOKEN env var or configure credential store",
    })
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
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

/// Render a JSON value the way an upstream f-string would.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// Python `value.get(key, default)`.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// Python `value.get(outer, {}).get(inner)`.
fn nested_get(value: &Value, outer: &str, inner: &str) -> Value {
    value
        .get(outer)
        .and_then(|container| container.get(inner))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Python `value.get(key, [])` restricted to arrays.
fn array_or(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `result if isinstance(result, list) else []`.
fn list_or_empty(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        _ => Vec::new(),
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

/// Optional integer forwarded only when Python's `if value:` holds.
fn optional_truthy_i64(args: &Map<String, Value>, name: &str) -> Option<i64> {
    optional_i64_present(args, name).filter(|value| *value != 0)
}

/// Optional integer keeping the distinction between absent/null and a value.
fn optional_i64_present(args: &Map<String, Value>, name: &str) -> Option<i64> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Optional boolean keeping the distinction between absent/null and a value.
fn optional_bool_present(args: &Map<String, Value>, name: &str) -> Option<bool> {
    match args.get(name) {
        Some(Value::Bool(flag)) => Some(*flag),
        Some(Value::String(text)) => match text.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        Some(Value::Number(number)) => Some(number.as_f64().is_some_and(|value| value != 0.0)),
        _ => None,
    }
}

/// Required JSON array argument.
fn required_array(args: &Map<String, Value>, name: &str) -> Result<Vec<Value>, Value> {
    match args.get(name) {
        Some(Value::Array(values)) => Ok(values.clone()),
        _ => Err(error_object(format!("Missing required argument: '{name}'"))),
    }
}

/// Python slicing `items[:limit]`.
fn prefix(items: &[Value], limit: i64) -> Vec<Value> {
    let len = items.len() as i64;
    let end = if limit >= 0 {
        limit.min(len)
    } else {
        (len + limit).max(0)
    };
    items[..end as usize].to_vec()
}

/// Python character slicing `text[:limit]`.
fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// Case-insensitive response-header lookup (`response.headers.get(name)`).
fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Upstream `_validate_zone_id` (32 hexadecimal characters).
fn validate_zone_id(zone_id: &str) -> Result<(), Value> {
    if zone_id.is_empty() {
        return Err(error_object("zone_id must be a non-empty string"));
    }
    let len = zone_id.chars().count();
    let hex = zone_id
        .to_lowercase()
        .chars()
        .all(|character| matches!(character, '0'..='9' | 'a'..='f'));
    if len != 32 || !hex {
        return Err(error_object(format!("Invalid zone_id format: {zone_id}")));
    }
    Ok(())
}

/// Required `zone_id` argument, validated before any request.
fn zone_id_arg(args: &Map<String, Value>) -> Result<String, Value> {
    match args.get("zone_id") {
        Some(Value::String(zone_id)) => {
            validate_zone_id(zone_id)?;
            Ok(zone_id.clone())
        }
        Some(_) => Err(error_object("zone_id must be a non-empty string")),
        None => Err(error_object("Missing required argument: 'zone_id'")),
    }
}

/// Upstream `_validate_domain`, returning the normalised domain.
fn validate_domain(domain: &str) -> Result<String, Value> {
    if domain.is_empty() {
        return Err(error_object("domain must be a non-empty string"));
    }
    let domain = domain.trim().to_lowercase();
    let len = domain.chars().count();
    if !(3..=255).contains(&len) {
        return Err(error_object(format!(
            "Domain length must be 3-255 characters: {domain}"
        )));
    }
    if !domain.chars().all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, '.' | '-')
    }) {
        return Err(error_object(format!("Invalid domain format: {domain}")));
    }
    Ok(domain)
}

/// Required `domain` argument, validated and normalised.
fn domain_arg(args: &Map<String, Value>) -> Result<String, Value> {
    match args.get("domain") {
        Some(Value::String(domain)) => validate_domain(domain),
        Some(_) => Err(error_object("domain must be a non-empty string")),
        None => Err(error_object("Missing required argument: 'domain'")),
    }
}

// ---------------------------------------------------------------------------
// HTTP + envelope handling
// ---------------------------------------------------------------------------

fn request(
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> HttpRequest {
    HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

/// Upstream `_make_request` for a `status >= 400` response.
fn http_error(status: u16, body: &str) -> Value {
    let fallback = truncate(body, 500);
    let message = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => match map.get("errors") {
            Some(errors) if is_truthy(errors) => {
                let first = match errors {
                    Value::Array(items) => items.first(),
                    _ => None,
                };
                match first {
                    Some(Value::Object(item)) => item
                        .get("message")
                        .map_or_else(|| "None".to_string(), python_str),
                    _ => fallback,
                }
            }
            _ => fallback,
        },
        _ => fallback,
    };
    json!({"error": format!("HTTP {status}: {message}"), "status_code": status})
}

/// Upstream `_make_request` response handling.
fn decode_response(response: &HttpResponse, full_response: bool) -> Value {
    match response.status {
        401 => json!({
            "error": "Unauthorized - invalid or missing CLOUDFLARE_API_TOKEN",
            "status_code": 401,
        }),
        403 => json!({
            "error": "Forbidden - token lacks required permissions (Zone/DNS read or edit)",
            "status_code": 403,
        }),
        404 => json!({"error": "Not found", "status_code": 404}),
        429 => json!({
            "error": "Too many requests - rate limited",
            "status_code": 429,
            "retry_after": header_value(&response.headers, "Retry-After"),
        }),
        204 => json!({"success": true, "message": "Operation completed successfully"}),
        status if status >= 400 => http_error(status, &response.body),
        _ => {
            let Ok(data) = serde_json::from_str::<Value>(&response.body) else {
                // Upstream raises JSONDecodeError; the port reports it (R-021).
                return error_object(format!(
                    "Unexpected error: invalid JSON response: {}",
                    truncate(&response.body, 500)
                ));
            };
            let Value::Object(object) = data else {
                return error_object("Unexpected error: response is not a JSON object");
            };
            if !object.get("success").is_some_and(is_truthy) {
                let message = match object.get("errors") {
                    Some(errors) if is_truthy(errors) => match errors {
                        Value::Array(items) => match items.first() {
                            Some(Value::Object(item)) => {
                                item.get("message").cloned().unwrap_or(Value::Null)
                            }
                            _ => {
                                return error_object(
                                    "Unexpected error: errors entry is not an object",
                                );
                            }
                        },
                        _ => {
                            return error_object("Unexpected error: errors entry is not an array");
                        }
                    },
                    _ => json!("Unknown error"),
                };
                return json!({"error": message});
            }
            if full_response {
                return Value::Object(object);
            }
            object.get("result").cloned().unwrap_or_else(|| json!({}))
        }
    }
}

/// Map a transport failure with the token redacted (R-018).
fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let message = if token.is_empty() {
                message
            } else {
                message.replace(token, "[REDACTED]")
            };
            if message.contains("Authorization") || message.contains("Bearer") {
                return error_object("Request failed: [REDACTED]");
            }
            error_object(format!("Request failed: {message}"))
        }
    }
}

async fn call(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
    full_response: bool,
) -> Value {
    let http_request = request(token, method, path, query, body);
    match ctx.http.send(http_request).await {
        Ok(response) => decode_response(&response, full_response),
        Err(error) => transport_error(error, token),
    }
}

async fn get(ctx: &ToolContext, token: &str, path: &str) -> Value {
    call(ctx, token, HttpMethod::Get, path, Vec::new(), None, false).await
}

async fn get_query(
    ctx: &ToolContext,
    token: &str,
    path: &str,
    query: Vec<(String, String)>,
    full_response: bool,
) -> Value {
    call(
        ctx,
        token,
        HttpMethod::Get,
        path,
        query,
        None,
        full_response,
    )
    .await
}

async fn send_body(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    body: Option<Value>,
) -> Value {
    call(ctx, token, method, path, Vec::new(), body, false).await
}

fn has_error(value: &Value) -> bool {
    value.get("error").is_some()
}

// ---------------------------------------------------------------------------
// Zone infrastructure
// ---------------------------------------------------------------------------

fn handler_list_zones(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 20).clamp(1, MAX_PAGE_SIZE);
        let mut query = vec![
            ("page".to_string(), page.to_string()),
            ("per_page".to_string(), per_page.to_string()),
        ];
        if let Some(name) = optional_truthy_string(&args, "name") {
            query.push(("name".to_string(), name.trim().to_string()));
        }
        let data = get_query(&ctx, &token, "/zones", query, true).await;
        if has_error(&data) {
            return data;
        }

        let zones_value = get_or(&data, "result", json!([]));
        let zones: Vec<Value> = match zones_value {
            Value::Array(items) => items,
            Value::Object(map) if map.contains_key("id") => vec![Value::Object(map)],
            _ => Vec::new(),
        };
        let normalized: Vec<Value> = zones
            .iter()
            .map(|zone| {
                json!({
                    "id": get_or(zone, "id", Value::Null),
                    "name": get_or(zone, "name", Value::Null),
                    "status": get_or(zone, "status", Value::Null),
                    "name_servers": get_or(zone, "name_servers", json!([])),
                    "plan": plan_name(zone),
                })
            })
            .collect();
        let info = get_or(&data, "result_info", json!({}));
        let total = get_or(&info, "total_count", json!(normalized.len()));
        json!({
            "zones": normalized,
            "page": page,
            "per_page": per_page,
            "total": total,
        })
    })
}

fn plan_name(zone: &Value) -> Value {
    zone.get("plan")
        .and_then(|plan| plan.get("name"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn handler_get_zone(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}")).await;
        if has_error(&data) {
            return data;
        }
        let empty = json!({});
        let zone = if data.is_object() { &data } else { &empty };
        json!({
            "id": get_or(zone, "id", Value::Null),
            "name": get_or(zone, "name", Value::Null),
            "status": get_or(zone, "status", Value::Null),
            "name_servers": get_or(zone, "name_servers", json!([])),
            "created_on": get_or(zone, "created_on", Value::Null),
            "modified_on": get_or(zone, "modified_on", Value::Null),
            "plan": plan_name(zone),
            "type": get_or(zone, "type", Value::Null),
        })
    })
}

fn handler_get_zone_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/settings")).await;
        if has_error(&data) {
            return data;
        }
        json!({"settings": data})
    })
}

fn handler_list_zone_custom_pages(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/custom_pages")).await;
        if has_error(&data) {
            return data;
        }
        json!({"custom_pages": list_or_empty(&data)})
    })
}

fn handler_get_ssl_verification(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/ssl/verification")).await;
        if has_error(&data) {
            return data;
        }
        json!({"ssl_verification": data})
    })
}

fn handler_list_zone_certificates(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let universal = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/ssl/universal/settings"),
        )
        .await;
        let custom = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/custom_certificates"),
        )
        .await;
        json!({
            "universal_ssl": universal,
            "custom_certificates": list_or_empty(&custom),
        })
    })
}

fn handler_list_zone_subscriptions(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/subscriptions")).await;
        if has_error(&data) {
            return data;
        }
        json!({"subscriptions": list_or_empty(&data)})
    })
}

fn handler_get_dnssec_status(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/dnssec")).await;
        if has_error(&data) {
            return data;
        }
        json!({"dnssec": data})
    })
}

fn handler_update_zone_setting(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let Some(value) = args.get("value").cloned() else {
            return error_object("Missing required argument: 'value'");
        };
        let setting_id = match required_str(&args, "setting_id") {
            Ok(setting_id) => setting_id,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/zones/{zone_id}/settings/{setting_id}"),
            Some(json!({"value": value})),
        )
        .await;
        json!({"updated_setting": data})
    })
}

// ---------------------------------------------------------------------------
// DNS management
// ---------------------------------------------------------------------------

fn handler_list_dns_records(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let page = optional_i64(&args, "page", 1).max(1);
        let per_page = optional_i64(&args, "per_page", 20).clamp(1, MAX_PAGE_SIZE);
        let mut query = vec![
            ("page".to_string(), page.to_string()),
            ("per_page".to_string(), per_page.to_string()),
        ];
        if let Some(name) = optional_truthy_string(&args, "name") {
            query.push(("name".to_string(), name.trim().to_string()));
        }
        if let Some(record_type) = optional_truthy_string(&args, "type") {
            query.push(("type".to_string(), record_type.trim().to_uppercase()));
        }
        let data = get_query(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/dns_records"),
            query,
            true,
        )
        .await;
        if has_error(&data) {
            return data;
        }

        let records_value = get_or(&data, "result", json!([]));
        let records: Vec<Value> = match records_value {
            Value::Array(items) => items,
            Value::Object(map) => vec![Value::Object(map)],
            _ => Vec::new(),
        };
        let normalized: Vec<Value> = records
            .iter()
            .map(|record| {
                json!({
                    "id": get_or(record, "id", Value::Null),
                    "type": get_or(record, "type", Value::Null),
                    "name": get_or(record, "name", Value::Null),
                    "content": get_or(record, "content", Value::Null),
                    "ttl": get_or(record, "ttl", Value::Null),
                    "proxied": get_or(record, "proxied", Value::Null),
                    "priority": get_or(record, "priority", Value::Null),
                })
            })
            .collect();
        let info = get_or(&data, "result_info", json!({}));
        let total = get_or(&info, "total_count", json!(normalized.len()));
        json!({
            "records": normalized,
            "zone_id": zone_id,
            "page": page,
            "per_page": per_page,
            "total": total,
        })
    })
}

fn handler_get_dns_record(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let record_id = match args.get("record_id") {
            Some(Value::String(record_id)) if !record_id.is_empty() => record_id.clone(),
            Some(_) => return error_object("record_id must be a non-empty string"),
            None => return error_object("Missing required argument: 'record_id'"),
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/dns_records/{record_id}"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let empty = json!({});
        let record = if data.is_object() { &data } else { &empty };
        json!({
            "id": get_or(record, "id", Value::Null),
            "type": get_or(record, "type", Value::Null),
            "name": get_or(record, "name", Value::Null),
            "content": get_or(record, "content", Value::Null),
            "ttl": get_or(record, "ttl", Value::Null),
            "proxied": get_or(record, "proxied", Value::Null),
            "priority": get_or(record, "priority", Value::Null),
            "created_on": get_or(record, "created_on", Value::Null),
            "modified_on": get_or(record, "modified_on", Value::Null),
        })
    })
}

fn handler_list_dns_record_scan(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/zones/{zone_id}/dns_records/scan"),
            None,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"scan_result": data})
    })
}

fn handler_get_dns_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/dns_settings")).await;
        if has_error(&data) {
            return data;
        }
        json!({"dns_settings": data})
    })
}

fn handler_list_dns_analytics_report(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        // The upstream `limit` argument is accepted but never sent.
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/dns_analytics/report"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"dns_analytics": data})
    })
}

fn handler_check_domain_dns_health(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let domain = match domain_arg(&args) {
            Ok(domain) => domain,
            Err(error) => return error,
        };

        let zone_query = vec![
            ("name".to_string(), domain.clone()),
            ("per_page".to_string(), "1".to_string()),
        ];
        let zones_result = get_query(&ctx, &token, "/zones", zone_query, false).await;
        if has_error(&zones_result) {
            return json!({
                "domain": domain,
                "zone_found": false,
                "error": get_or(&zones_result, "error", Value::Null),
                "issues": [{
                    "code": "ZONE_NOT_FOUND",
                    "message": format!("No zone found for domain {domain}"),
                }],
            });
        }

        let zones = list_or_empty(&zones_result);
        let expected_name = json!(domain);
        let Some(zone) = zones
            .first()
            .filter(|zone| zone.get("name") == Some(&expected_name))
        else {
            return json!({
                "domain": domain,
                "zone_found": false,
                "issues": [{
                    "code": "ZONE_NOT_FOUND",
                    "message": format!("No zone found for domain {domain}"),
                }],
                "summary": format!("Zone not found for {domain}."),
            });
        };

        let zone_id = get_or(zone, "id", Value::Null);
        let zone_status = get_or(zone, "status", Value::Null);

        let records_result = get_query(
            &ctx,
            &token,
            &format!("/zones/{}/dns_records", python_str(&zone_id)),
            vec![("per_page".to_string(), "100".to_string())],
            false,
        )
        .await;
        if has_error(&records_result) {
            return json!({
                "domain": domain,
                "zone_found": true,
                "zone_status": zone_status,
                "error": get_or(&records_result, "error", Value::Null),
                "issues": [{
                    "code": "FETCH_ERROR",
                    "message": "Failed to fetch DNS records",
                }],
            });
        }

        let records = list_or_empty(&records_result);
        let root_records: Vec<Value> = records
            .iter()
            .filter(|record| {
                record_name(record) == Some(domain.as_str())
                    && record_type(record).is_some_and(|kind| kind == "A" || kind == "AAAA")
            })
            .cloned()
            .collect();
        let www_name = format!("www.{domain}");
        let www_records: Vec<Value> = records
            .iter()
            .filter(|record| {
                record_name(record) == Some(www_name.as_str())
                    && record_type(record).is_some_and(|kind| kind == "A" || kind == "AAAA")
            })
            .cloned()
            .collect();
        let cname_records: Vec<Value> = records
            .iter()
            .filter(|record| record_type(record) == Some("CNAME"))
            .cloned()
            .collect();
        let mx_records: Vec<Value> = records
            .iter()
            .filter(|record| record_type(record) == Some("MX"))
            .cloned()
            .collect();
        let ns_records: Vec<Value> = records
            .iter()
            .filter(|record| record_type(record) == Some("NS"))
            .cloned()
            .collect();

        let mut issues: Vec<Value> = Vec::new();
        if zone_status != json!("active") {
            issues.push(json!({
                "code": "ZONE_INACTIVE",
                "message": format!(
                    "Zone status is {}, should be 'active'",
                    python_str(&zone_status)
                ),
            }));
        }
        if root_records.is_empty() {
            issues.push(json!({
                "code": "ROOT_MISSING",
                "message": format!("No A/AAAA records found for root domain {domain}"),
            }));
        }
        if www_records.is_empty() && cname_records.is_empty() {
            issues.push(json!({
                "code": "WWW_MISSING",
                "message": format!(
                    "No www DNS record (A/AAAA or CNAME) found for {domain}"
                ),
            }));
        }
        if mx_records.is_empty() {
            issues.push(json!({
                "code": "MX_MISSING",
                "message": format!("No MX records configured for {domain}"),
            }));
        }
        let mut proxied = root_records.clone();
        proxied.extend(www_records.iter().cloned());
        for record in &proxied {
            let is_proxied = record.get("proxied").is_some_and(is_truthy);
            let content = record.get("content").cloned().unwrap_or(Value::Null);
            if is_proxied && !is_truthy(&content) {
                issues.push(json!({
                    "code": "PROXY_INVALID",
                    "message": format!(
                        "Proxied record {} has no target",
                        python_str(&get_or(record, "name", Value::Null))
                    ),
                }));
            }
        }

        let record_count = records.len();
        let mut summary = format!(
            "Zone is {}. Found {record_count} DNS records.",
            python_str(&zone_status)
        );
        if issues.is_empty() {
            summary.push_str(" No obvious DNS configuration issues detected.");
        } else {
            let codes: Vec<&str> = issues
                .iter()
                .filter_map(|issue| issue.get("code").and_then(Value::as_str))
                .collect();
            summary.push_str(&format!(" Issues detected: {}.", codes.join(", ")));
        }

        json!({
            "domain": domain,
            "zone_found": true,
            "zone_id": zone_id,
            "zone_status": zone_status,
            "root_records": root_records,
            "www_records": www_records,
            "mx_records": mx_records,
            "ns_records": ns_records,
            "total_records": record_count,
            "issues": issues,
            "summary": summary,
        })
    })
}

fn record_name(record: &Value) -> Option<&str> {
    record.get("name").and_then(Value::as_str)
}

fn record_type(record: &Value) -> Option<&str> {
    record.get("type").and_then(Value::as_str)
}

fn handler_create_dns_record(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let record_type = match required_str(&args, "type") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let name = match required_str(&args, "name") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let content = match required_str(&args, "content") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let ttl = optional_i64(&args, "ttl", 1);
        let proxied = optional_bool(&args, "proxied", false);
        let mut body = Map::new();
        body.insert("type".to_string(), json!(record_type.to_uppercase()));
        body.insert("name".to_string(), json!(name));
        body.insert("content".to_string(), json!(content));
        body.insert("ttl".to_string(), json!(ttl));
        body.insert("proxied".to_string(), json!(proxied));
        if let Some(priority) = optional_i64_present(&args, "priority") {
            body.insert("priority".to_string(), json!(priority));
        }
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/zones/{zone_id}/dns_records"),
            Some(Value::Object(body)),
        )
        .await;
        json!({"created_record": data})
    })
}

fn handler_update_dns_record(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let record_id = match required_str(&args, "record_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let mut body = Map::new();
        if let Some(record_type) = optional_truthy_string(&args, "type") {
            body.insert("type".to_string(), json!(record_type.to_uppercase()));
        }
        if let Some(name) = optional_truthy_string(&args, "name") {
            body.insert("name".to_string(), json!(name));
        }
        if let Some(content) = optional_truthy_string(&args, "content") {
            body.insert("content".to_string(), json!(content));
        }
        if let Some(ttl) = optional_truthy_i64(&args, "ttl") {
            body.insert("ttl".to_string(), json!(ttl));
        }
        if let Some(proxied) = optional_bool_present(&args, "proxied") {
            body.insert("proxied".to_string(), json!(proxied));
        }
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/zones/{zone_id}/dns_records/{record_id}"),
            Some(Value::Object(body)),
        )
        .await;
        json!({"updated_record": data})
    })
}

fn handler_delete_dns_record(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let record_id = match required_str(&args, "record_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!("/zones/{zone_id}/dns_records/{record_id}"),
            None,
        )
        .await;
        json!({"deleted": data})
    })
}

// ---------------------------------------------------------------------------
// Analytics and monitoring
// ---------------------------------------------------------------------------

fn dashboard_result(data: Value) -> Value {
    match data {
        Value::Array(items) => items.into_iter().next().unwrap_or_else(|| json!({})),
        other => other,
    }
}

fn handler_get_zone_analytics(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/analytics/dashboard"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let data = dashboard_result(data);
        let totals = get_or(&data, "totals", json!({}));
        json!({
            "requests": nested_get(&totals, "requests", "all"),
            "bandwidth_bytes": nested_get(&totals, "bandwidth", "all"),
            "threats": nested_get(&totals, "threats", "all"),
            "pageviews": nested_get(&totals, "pageviews", "all"),
            "uniques": nested_get(&totals, "uniques", "all"),
            "since": nested_get(&data, "query", "since"),
            "until": nested_get(&data, "query", "until"),
        })
    })
}

fn handler_get_top_analytics(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/analytics/dashboard"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let data = dashboard_result(data);
        let totals = get_or(&data, "totals", json!({}));
        let requests = get_or(&totals, "requests", json!({}));
        json!({
            "top_countries": get_or(&requests, "country", json!({})),
            "top_http_status": get_or(&requests, "http_status", json!({})),
            "top_content_types": get_or(&requests, "content_type", json!({})),
        })
    })
}

fn handler_get_security_analytics(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/security/analytics"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"security_analytics": data})
    })
}

fn handler_get_cache_analytics(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/cache/analytics/dashboard"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        json!({"cache_analytics": data})
    })
}

fn handler_get_performance_analytics(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/analytics/dashboard"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let data = dashboard_result(data);
        let totals = get_or(&data, "totals", json!({}));
        json!({"performance_metrics": get_or(&totals, "performance", json!({}))})
    })
}

fn handler_get_http_analytics_report(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/analytics/dashboard"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let data = dashboard_result(data);
        let totals = get_or(&data, "totals", json!({}));
        let requests = get_or(&totals, "requests", json!({}));
        json!({
            "status_codes": get_or(&requests, "http_status", json!({})),
            "content_types": get_or(&requests, "content_type", json!({})),
            "threats": get_or(&requests, "threats", json!({})),
        })
    })
}

// ---------------------------------------------------------------------------
// Security and firewall
// ---------------------------------------------------------------------------

fn handler_list_firewall_events(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let limit = optional_i64(&args, "limit", 10);
        let query = vec![("per_page".to_string(), limit.min(50).to_string())];
        let data = get_query(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/firewall/events"),
            query,
            false,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let events: Vec<Value> = match &data {
            Value::Array(items) => items.clone(),
            Value::Object(_) => array_or(&data, "events"),
            _ => Vec::new(),
        };
        json!({"events": prefix(&events, limit)})
    })
}

fn value_of_setting(data: &Value) -> Value {
    if data.is_object() {
        get_or(data, "value", Value::Null)
    } else {
        Value::Null
    }
}

fn handler_get_security_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let security_level = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/security_level"),
        )
        .await;
        let ssl_mode = get(&ctx, &token, &format!("/zones/{zone_id}/settings/ssl")).await;
        let waf = get(&ctx, &token, &format!("/zones/{zone_id}/settings/waf")).await;
        let waf_enabled = if waf.is_object() {
            json!(get_or(&waf, "value", Value::Null) == json!("on"))
        } else {
            json!(null)
        };
        json!({
            "security_level": value_of_setting(&security_level),
            "ssl_mode": value_of_setting(&ssl_mode),
            "waf_enabled": waf_enabled,
        })
    })
}

fn handler_list_page_rules(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/pagerules")).await;
        if has_error(&data) {
            return data;
        }
        let rules: Vec<Value> = list_or_empty(&data)
            .iter()
            .map(|rule| {
                json!({
                    "id": get_or(rule, "id", Value::Null),
                    "targets": get_or(rule, "targets", Value::Null),
                    "actions": get_or(rule, "actions", Value::Null),
                    "priority": get_or(rule, "priority", Value::Null),
                    "status": get_or(rule, "status", Value::Null),
                })
            })
            .collect();
        json!({"rules": rules})
    })
}

fn handler_list_waf_rulesets(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/rulesets")).await;
        if has_error(&data) {
            return data;
        }
        json!({"waf_rulesets": data})
    })
}

fn handler_get_bot_management_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/bot_management")).await;
        if has_error(&data) {
            return data;
        }
        json!({"bot_management": data})
    })
}

fn handler_list_managed_transforms(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/managed_headers")).await;
        if has_error(&data) {
            return data;
        }
        json!({"managed_transforms": data})
    })
}

fn handler_get_ddos_protection_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/ddos_protection/settings"),
        )
        .await;
        json!({"ddos_protection": data})
    })
}

fn handler_create_firewall_rule(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let action = match required_str(&args, "action") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let expression = match required_str(&args, "expression") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let description = optional_str(&args, "description", "");
        let description = if description.is_empty() {
            "Rule created via MCP".to_string()
        } else {
            description
        };
        let new_rule = json!({
            "action": action.to_lowercase(),
            "expression": expression,
            "description": description,
            "enabled": true,
        });
        let endpoint = format!(
            "/zones/{zone_id}/rulesets/phases/http_request_firewall_custom/entrypoint/rules"
        );
        let mut result = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &endpoint,
            Some(new_rule.clone()),
        )
        .await;
        let missing_entrypoint = result
            .get("status_code")
            .is_some_and(|status| status == &json!(404));
        if missing_entrypoint {
            result = send_body(
                &ctx,
                &token,
                HttpMethod::Put,
                &format!(
                    "/zones/{zone_id}/rulesets/phases/http_request_firewall_custom/entrypoint"
                ),
                Some(json!({"rules": [new_rule]})),
            )
            .await;
        }
        json!({"created_rules": result})
    })
}

fn handler_delete_firewall_rule(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let rule_id = match required_str(&args, "rule_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!(
                "/zones/{zone_id}/rulesets/phases/http_request_firewall_custom/entrypoint/rules/{rule_id}"
            ),
            None,
        )
        .await;
        json!({"deleted": data})
    })
}

// ---------------------------------------------------------------------------
// Performance and speed
// ---------------------------------------------------------------------------

fn handler_get_speed_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let minify = get(&ctx, &token, &format!("/zones/{zone_id}/settings/minify")).await;
        let brotli = get(&ctx, &token, &format!("/zones/{zone_id}/settings/brotli")).await;
        let rocket = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/rocket_loader"),
        )
        .await;
        json!({
            "minify": value_of_setting(&minify),
            "brotli": value_of_setting(&brotli),
            "rocket_loader": value_of_setting(&rocket),
        })
    })
}

fn handler_get_cache_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let browser_cache = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/browser_cache_ttl"),
        )
        .await;
        let dev_mode = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/development_mode"),
        )
        .await;
        let cache_level = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/cache_level"),
        )
        .await;
        json!({
            "browser_cache_ttl": value_of_setting(&browser_cache),
            "development_mode": value_of_setting(&dev_mode),
            "cache_level": value_of_setting(&cache_level),
        })
    })
}

fn handler_get_http_config(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let http2 = get(&ctx, &token, &format!("/zones/{zone_id}/settings/http2")).await;
        let http3 = get(&ctx, &token, &format!("/zones/{zone_id}/settings/http3")).await;
        let zero_rtt = get(&ctx, &token, &format!("/zones/{zone_id}/settings/0rtt")).await;
        json!({
            "http2": value_of_setting(&http2),
            "http3": value_of_setting(&http3),
            "0rtt": value_of_setting(&zero_rtt),
        })
    })
}

fn handler_get_network_settings(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let websockets = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/websockets"),
        )
        .await;
        let onion = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/settings/onion_routing"),
        )
        .await;
        let ipv6 = get(&ctx, &token, &format!("/zones/{zone_id}/settings/ipv6")).await;
        json!({
            "websockets": value_of_setting(&websockets),
            "onion_routing": value_of_setting(&onion),
            "ipv6": value_of_setting(&ipv6),
        })
    })
}

fn handler_purge_cache_all(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/zones/{zone_id}/purge_cache"),
            Some(json!({"purge_everything": true})),
        )
        .await;
        json!({"purge_status": data})
    })
}

fn handler_purge_cache_files(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let urls = match required_array(&args, "urls") {
            Ok(urls) => urls,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/zones/{zone_id}/purge_cache"),
            Some(json!({"files": urls})),
        )
        .await;
        json!({"purge_status": data})
    })
}

fn handler_list_advanced_services(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let workers = get(&ctx, &token, &format!("/zones/{zone_id}/workers/scripts")).await;
        let load_balancers = get(&ctx, &token, &format!("/zones/{zone_id}/load_balancers")).await;
        let workers_count = match &workers {
            Value::Array(items) => items.len(),
            _ => 0,
        };
        let load_balancers_list = list_or_empty(&load_balancers);
        json!({
            "workers_count": workers_count,
            "load_balancers_count": load_balancers_list.len(),
            "load_balancers": load_balancers_list,
        })
    })
}

// ---------------------------------------------------------------------------
// Account-level insights
// ---------------------------------------------------------------------------

fn handler_list_accounts(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let page = optional_i64(&args, "page", 1);
        let per_page = optional_i64(&args, "per_page", 20);
        let query = vec![
            ("page".to_string(), page.to_string()),
            ("per_page".to_string(), per_page.min(50).to_string()),
        ];
        let data = get_query(&ctx, &token, "/accounts", query, true).await;
        if has_error(&data) {
            return data;
        }
        let result = get_or(&data, "result", json!([]));
        let accounts: Vec<Value> = match &result {
            Value::Array(items) => items.clone(),
            Value::Object(_) => array_or(&result, "accounts"),
            _ => Vec::new(),
        };
        let info = get_or(&data, "result_info", json!({}));
        let total = get_or(
            &info,
            "total_count",
            get_or(&info, "count", json!(accounts.len())),
        );
        let projected: Vec<Value> = accounts
            .iter()
            .map(|account| {
                json!({
                    "id": get_or(account, "id", Value::Null),
                    "name": get_or(account, "name", Value::Null),
                    "status": get_or(account, "status", Value::Null),
                })
            })
            .collect();
        json!({
            "accounts": projected,
            "total": total,
            "page": page,
            "per_page": per_page,
        })
    })
}

fn handler_get_account_details(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/accounts/{account_id}")).await;
        if has_error(&data) {
            return data;
        }
        let data = dashboard_result(data);
        let empty = json!({});
        let account = if data.is_object() { &data } else { &empty };
        json!({
            "id": get_or(account, "id", Value::Null),
            "name": get_or(account, "name", Value::Null),
            "settings": get_or(account, "settings", json!({})),
            "created_on": get_or(account, "created_on", Value::Null),
        })
    })
}

fn handler_list_account_members(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/accounts/{account_id}/members")).await;
        json!({"members": data})
    })
}

fn handler_invite_account_member(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let email = match required_str(&args, "email") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let roles = match required_array(&args, "roles") {
            Ok(roles) => roles,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/accounts/{account_id}/members"),
            Some(json!({"email": email, "roles": roles})),
        )
        .await;
        json!({"invitation": data})
    })
}

fn handler_delete_account_member(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let member_id = match required_str(&args, "member_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Delete,
            &format!("/accounts/{account_id}/members/{member_id}"),
            None,
        )
        .await;
        json!({"deleted": data})
    })
}

// ---------------------------------------------------------------------------
// Advanced services and routing
// ---------------------------------------------------------------------------

fn handler_list_custom_hostnames(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/zones/{zone_id}/custom_hostnames")).await;
        if has_error(&data) {
            return data;
        }
        let hostnames = match &data {
            Value::Array(items) => items.clone(),
            Value::Object(_) => array_or(&data, "custom_hostnames"),
            _ => Vec::new(),
        };
        json!({"custom_hostnames": hostnames})
    })
}

fn handler_list_audit_logs(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let limit = optional_i64(&args, "limit", 20);
        let query = vec![("per_page".to_string(), limit.min(50).to_string())];
        let data = get_query(
            &ctx,
            &token,
            &format!("/accounts/{account_id}/audit_logs"),
            query,
            false,
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let logs: Vec<Value> = match &data {
            Value::Array(items) => items.clone(),
            Value::Object(_) => array_or(&data, "result"),
            _ => Vec::new(),
        };
        json!({"audit_logs": prefix(&logs, limit)})
    })
}

fn handler_list_firewall_rules(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/zones/{zone_id}/rulesets/phases/http_request_firewall_custom/entrypoint"),
        )
        .await;
        if has_error(&data) {
            return data;
        }
        let rules = match &data {
            Value::Object(_) => array_or(&data, "rules"),
            _ => Vec::new(),
        };
        json!({"firewall_rules": rules})
    })
}

fn handler_list_access_applications(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/accounts/{account_id}/access/apps")).await;
        if has_error(&data) {
            return data;
        }
        json!({"access_applications": list_or_empty(&data)})
    })
}

fn handler_list_r2_buckets(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = get(&ctx, &token, &format!("/accounts/{account_id}/r2/buckets")).await;
        json!({"r2_buckets": data})
    })
}

fn handler_list_pages_projects(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = get(
            &ctx,
            &token,
            &format!("/accounts/{account_id}/pages/projects"),
        )
        .await;
        json!({"pages_projects": data})
    })
}

fn handler_create_access_policy(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let account_id = match required_str(&args, "account_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let application_id = match required_str(&args, "application_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let name = match required_str(&args, "name") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let decision = match required_str(&args, "decision") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let include = match required_array(&args, "include") {
            Ok(include) => include,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/accounts/{account_id}/access/apps/{application_id}/policies"),
            Some(json!({"name": name, "decision": decision, "include": include})),
        )
        .await;
        json!({"policy": data})
    })
}

fn handler_create_worker_route(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let pattern = match required_str(&args, "pattern") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let script_name = match required_str(&args, "script_name") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Post,
            &format!("/zones/{zone_id}/workers/routes"),
            Some(json!({"pattern": pattern, "script": script_name})),
        )
        .await;
        json!({"route": data})
    })
}

fn handler_set_ssl_mode(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(token) = token(&ctx) else {
            return auth_error();
        };
        let zone_id = match zone_id_arg(&args) {
            Ok(zone_id) => zone_id,
            Err(error) => return error,
        };
        let mode = match required_str(&args, "mode") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let data = send_body(
            &ctx,
            &token,
            HttpMethod::Patch,
            &format!("/zones/{zone_id}/settings/ssl"),
            Some(json!({"value": mode})),
        )
        .await;
        json!({"ssl_update": data})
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

/// Every Cloudflare action, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "cloudflare_list_zones",
                "List Cloudflare zones (domains) in the account.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(20)),
                    optional("name", "string", json!(null)),
                ],
            ),
            handler_list_zones,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_zone",
                "Get details for a specific Cloudflare zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_zone,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_zone_settings",
                "Get all common settings for a zone (TLS, IPv6, WebSockets, etc.).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_zone_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_zone_custom_pages",
                "List custom error and challenge pages for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_zone_custom_pages,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_ssl_verification",
                "Get SSL certificate verification status for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_ssl_verification,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_zone_certificates",
                "List all SSL/TLS certificates for a zone (Origin, Universal, Custom).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_zone_certificates,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_zone_subscriptions",
                "List active paid subscriptions/apps for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_zone_subscriptions,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_dnssec_status",
                "Get DNSSEC status and configuration for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_dnssec_status,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_update_zone_setting",
                "Update a specific zone setting (IPv6, WebSockets, etc.).",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("setting_id", "string"),
                    ParamDef::required("value", "object"),
                ],
            ),
            handler_update_zone_setting,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_dns_records",
                "List DNS records for a zone.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    optional("name", "string", json!(null)),
                    optional("type", "string", json!(null)),
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(20)),
                ],
            ),
            handler_list_dns_records,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_dns_record",
                "Get a specific DNS record by ID.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("record_id", "string"),
                ],
            ),
            handler_get_dns_record,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_dns_record_scan",
                "Scan for common DNS records that might be missing from Cloudflare. This is useful for importing existing domains.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_dns_record_scan,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_dns_settings",
                "Get DNS-specific settings for a zone (e.g. multi-provider, CNAME flattening).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_dns_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_dns_analytics_report",
                "Get DNS query analytics and statistics (which types of queries are being made).",
                vec![
                    ParamDef::required("zone_id", "string"),
                    optional("limit", "integer", json!(10)),
                ],
            ),
            handler_list_dns_analytics_report,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_check_domain_dns_health",
                "Check DNS health and configuration for a domain.",
                vec![ParamDef::required("domain", "string")],
            ),
            handler_check_domain_dns_health,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_create_dns_record",
                "Create a new DNS record for a zone.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("type", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::required("content", "string"),
                    optional("ttl", "integer", json!(1)),
                    optional("proxied", "boolean", json!(false)),
                    optional("priority", "integer", json!(null)),
                ],
            ),
            handler_create_dns_record,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_update_dns_record",
                "Update an existing DNS record.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("record_id", "string"),
                    optional("type", "string", json!(null)),
                    optional("name", "string", json!(null)),
                    optional("content", "string", json!(null)),
                    optional("ttl", "integer", json!(null)),
                    optional("proxied", "boolean", json!(null)),
                ],
            ),
            handler_update_dns_record,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_delete_dns_record",
                "Delete a single DNS record permanently.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("record_id", "string"),
                ],
            ),
            handler_delete_dns_record,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_zone_analytics",
                "Get analytics for a zone (last 24 hours).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_zone_analytics,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_top_analytics",
                "Get top paths and countries for a zone (last 24 hours).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_top_analytics,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_security_analytics",
                "Get summarized security analytics (WAF, Bot, etc.).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_security_analytics,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_cache_analytics",
                "Get cache performance analytics (Hit ratio, bandwidth saved).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_cache_analytics,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_performance_analytics",
                "Get detailed performance metrics (TTFB, loading times).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_performance_analytics,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_http_analytics_report",
                "Get detailed HTTP traffic reports (Errors, Status codes, Response times).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_http_analytics_report,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_firewall_events",
                "List recent firewall/security events for a zone.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    optional("limit", "integer", json!(10)),
                ],
            ),
            handler_list_firewall_events,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_security_settings",
                "Get current security settings for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_security_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_page_rules",
                "List custom page rules (redirects, cache overrides) for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_page_rules,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_waf_rulesets",
                "List WAF rulesets for a zone (Modern WAF engine).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_waf_rulesets,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_bot_management_settings",
                "Get Bot Management configuration for a zone (Bot Fight Mode, etc.).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_bot_management_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_managed_transforms",
                "List Managed Transforms (HTTP Header modifications) for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_managed_transforms,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_ddos_protection_settings",
                "Get HTTP/L7 DDoS protection settings for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_ddos_protection_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_create_firewall_rule",
                "Create a custom firewall rule (IP/Country/Bot blocking) using Rulesets API.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("action", "string"),
                    ParamDef::required("expression", "string"),
                    optional("description", "string", json!(null)),
                    optional("priority", "integer", json!(1)),
                ],
            ),
            handler_create_firewall_rule,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_delete_firewall_rule",
                "Delete a firewall rule by ID.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("rule_id", "string"),
                ],
            ),
            handler_delete_firewall_rule,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_speed_settings",
                "Check speed optimization settings (Minify, Brotli, etc.).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_speed_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_cache_settings",
                "Get cache settings for a zone (Browser cache TTL, Development mode, etc.).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_cache_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_http_config",
                "Get HTTP protocol settings (HTTP/2, HTTP/3, 0-RTT) for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_http_config,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_network_settings",
                "Get network-level performance settings (WebSockets, Onion Routing).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_get_network_settings,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_purge_cache_all",
                "Purge EVERYTHING from the Cloudflare cache for this zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_purge_cache_all,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_purge_cache_files",
                "Purge specific URLs from the Cloudflare cache.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("urls", "array"),
                ],
            ),
            handler_purge_cache_files,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_advanced_services",
                "List Workers and Load Balancers for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_advanced_services,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_accounts",
                "List all Cloudflare accounts the token has access to.",
                vec![
                    optional("page", "integer", json!(1)),
                    optional("per_page", "integer", json!(20)),
                ],
            ),
            handler_list_accounts,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_get_account_details",
                "Get details for a specific Cloudflare account.",
                vec![ParamDef::required("account_id", "string")],
            ),
            handler_get_account_details,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_account_members",
                "List all members/users in a specific account.",
                vec![ParamDef::required("account_id", "string")],
            ),
            handler_list_account_members,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_invite_account_member",
                "Invite a new member to an account with specific roles.",
                vec![
                    ParamDef::required("account_id", "string"),
                    ParamDef::required("email", "string"),
                    ParamDef::required("roles", "array"),
                ],
            ),
            handler_invite_account_member,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_delete_account_member",
                "Remove a member's access from an account.",
                vec![
                    ParamDef::required("account_id", "string"),
                    ParamDef::required("member_id", "string"),
                ],
            ),
            handler_delete_account_member,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_custom_hostnames",
                "List custom hostnames (SSL for SaaS) for a zone.",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_custom_hostnames,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_audit_logs",
                "List recent audit logs for an account (who changed what).",
                vec![
                    ParamDef::required("account_id", "string"),
                    optional("limit", "integer", json!(20)),
                ],
            ),
            handler_list_audit_logs,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_firewall_rules",
                "List custom firewall rules for a zone (using Modern Rulesets API).",
                vec![ParamDef::required("zone_id", "string")],
            ),
            handler_list_firewall_rules,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_access_applications",
                "List Cloudflare Access (Zero Trust) applications for an account.",
                vec![ParamDef::required("account_id", "string")],
            ),
            handler_list_access_applications,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_r2_buckets",
                "List all R2 storage buckets for an account.",
                vec![ParamDef::required("account_id", "string")],
            ),
            handler_list_r2_buckets,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_list_pages_projects",
                "List all Cloudflare Pages projects for an account.",
                vec![ParamDef::required("account_id", "string")],
            ),
            handler_list_pages_projects,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_create_access_policy",
                "Create a new Zero Trust Access policy.",
                vec![
                    ParamDef::required("account_id", "string"),
                    ParamDef::required("application_id", "string"),
                    ParamDef::required("name", "string"),
                    ParamDef::required("decision", "string"),
                    ParamDef::required("include", "array"),
                ],
            ),
            handler_create_access_policy,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_create_worker_route",
                "Activate a Worker script on a specific URL pattern.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("pattern", "string"),
                    ParamDef::required("script_name", "string"),
                ],
            ),
            handler_create_worker_route,
        ),
        RegisteredTool::new(
            definition(
                "cloudflare_set_ssl_mode",
                "Directly set the SSL mode for a zone.",
                vec![
                    ParamDef::required("zone_id", "string"),
                    ParamDef::required("mode", "string"),
                ],
            ),
            handler_set_ssl_mode,
        ),
    ]
}
