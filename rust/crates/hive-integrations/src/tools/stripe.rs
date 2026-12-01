//! Stripe payments, subscriptions and billing (54 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/stripe_tool/stripe_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/stripe.py` (`stripe` -> `STRIPE_API_KEY`).
//! Contract: `contracts/integration-tools.json` module `stripe_tool`.
//!
//! Parity: the upstream tool drives the official `stripe` Python binding
//! (14.3.0, pinned API version `2026-01-28.clover`). The port speaks the same
//! wire protocol directly:
//! - base `https://api.stripe.com`, resource paths under `/v1`;
//! - `GET`/`DELETE` parameters in the query string, `POST` parameters
//!   form-urlencoded (`application/x-www-form-urlencoded`) with brackets kept
//!   literal (`metadata[key]`, `items[0][price]`, `expand[0]`);
//! - request headers `Authorization: Bearer <key>`, `Stripe-Version`,
//!   `Content-Type` and a generated `Idempotency-Key` for every `POST` (the
//!   binding sets one automatically for all v1 POST requests);
//! - the 80 s default network timeout of the binding;
//! - `limit` clamped to `min(limit, 100)` and `starting_after` forwarded only
//!   when truthy, exactly as upstream;
//! - every response projected through the upstream `_format_*` methods, so the
//!   returned JSON objects (including `metadata`, amounts and currencies) are
//!   byte-for-byte the upstream values.
//!
//! Errors: a successful response that is not JSON becomes the binding's
//! `Invalid response body from API: <body> (HTTP response code was <status>)`;
//! an HTTP error returns the Stripe `error.message` (prefixed with
//! `Request <request-id>: ` when the response carries `request-id`); a missing
//! credential returns the upstream `{"error", "help"}` object. Transport
//! failures surface as `{"error": "Stripe request failed: ..."}` (R-021), a
//! known difference: upstream lets the binding's `APIConnectionError` text
//! escape, which depends on the installed HTTP client. Secrets are redacted
//! from every surfaced message (R-018).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str, required_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "stripe_tool";
/// Stripe REST API root.
pub const API_BASE: &str = "https://api.stripe.com";
/// API version pinned by `stripe` Python 14.3.0 (`_ApiVersion.CURRENT`).
pub const API_VERSION: &str = "2026-01-28.clover";
/// Default network timeout of the stripe Python binding (80 s).
pub const TIMEOUT: Duration = Duration::from_secs(80);
/// Credential-store key registered by `credentials/stripe.py`.
pub const CREDENTIAL_NAME: &str = "stripe";
/// Environment variable backing the credential in production.
pub const ENV_VAR: &str = "STRIPE_API_KEY";

/// Monotonic component of generated idempotency keys.
static IDEMPOTENCY_COUNTER: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn lookup_credential(ctx: &ToolContext) -> Option<String> {
    // Parity: `_get_api_key` only consults the credential store; the
    // production `EnvCredentials` adapter already reads `STRIPE_API_KEY`.
    ctx.credentials
        .get(CREDENTIAL_NAME)
        .filter(|value| !value.is_empty())
}

fn auth_error() -> Value {
    json!({
        "error": "Stripe credentials not configured",
        "help": "Set STRIPE_API_KEY environment variable. Get your credentials at https://dashboard.stripe.com/apikeys",
    })
}

/// Upstream truthiness for the optional string parameters (`if value:`).
fn optional_truthy_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        Some(Value::String(_)) | None | Some(Value::Null) => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Optional integer, keeping the distinction between absent and `null`.
fn optional_integer(args: &Map<String, Value>, name: &str) -> Option<i64> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Optional floating point (`percent_off`).
fn optional_float(args: &Map<String, Value>, name: &str) -> Option<f64> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_f64()
            .or_else(|| number.as_i64().map(|value| value as f64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Optional boolean, keeping the distinction between absent and `null`.
fn optional_boolean(args: &Map<String, Value>, name: &str) -> Option<bool> {
    match args.get(name) {
        Some(Value::Bool(value)) => Some(*value),
        Some(Value::String(text)) => match text.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        Some(Value::Number(number)) => Some(number.as_f64().is_some_and(|value| value != 0.0)),
        _ => None,
    }
}

fn integer_arg(args: &Map<String, Value>, name: &str) -> i64 {
    optional_integer(args, name).unwrap_or_default()
}

/// Required string argument with a Python-style `is required` error.
fn require_non_empty(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    match args.get(name) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value.clone()),
        _ => Err(error_object(format!("{name} is required"))),
    }
}

/// Validate the upstream Stripe ID prefix before any API call.
fn require_id(args: &Map<String, Value>, name: &str, prefix: &str) -> Result<String, Value> {
    match required_str(args, name) {
        Ok(value) if value.starts_with(prefix) => Ok(value),
        _ => Err(error_object(format!(
            "Invalid {name}. Must start with: {prefix}"
        ))),
    }
}

/// Python `not currency or len(currency) != 3`.
fn valid_currency(value: Option<&str>) -> bool {
    value.is_some_and(|currency| currency.chars().count() == 3)
}

/// Python truthiness for JSON values.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `value.get(key)` with a deterministic `null` for absent keys.
fn field(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Form encoding (stripe `_api_encode` + `urlencode` with literal brackets)
// ---------------------------------------------------------------------------

fn push(pairs: &mut Vec<(String, String)>, key: &str, value: String) {
    pairs.push((key.to_string(), value));
}

/// Python `str(bool).lower()` (`true`/`false`).
fn bool_text(flag: bool) -> String {
    (if flag { "true" } else { "false" }).to_string()
}

/// Mirror `_api_encode`: skip `None`, arrays use indexed keys, objects use
/// bracket notation, booleans become `true`/`false`.
fn encode_value(pairs: &mut Vec<(String, String)>, key: &str, value: &Value) {
    match value {
        Value::Null => {}
        Value::Bool(flag) => push(pairs, key, bool_text(*flag)),
        Value::Number(number) => push(pairs, key, number.to_string()),
        Value::String(text) => push(pairs, key, text.clone()),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                encode_value(pairs, &format!("{key}[{index}]"), item);
            }
        }
        Value::Object(map) => {
            for (subkey, subvalue) in map {
                encode_value(pairs, &format!("{key}[{subkey}]"), subvalue);
            }
        }
    }
}

/// `urllib.parse.quote_plus` with the default safe set.
fn quote_plus(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte));
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// Encode the ordered parameter list, restoring literal square brackets like
/// the stripe binding does after `urlencode`.
fn encode_form(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect::<Vec<_>>()
        .join("&")
        .replace("%5B", "[")
        .replace("%5D", "]")
}

// ---------------------------------------------------------------------------
// HTTP + response handling
// ---------------------------------------------------------------------------

/// UUID-shaped idempotency key (`8-4-4-4-12`, version 4, variant 8). The
/// binding generates `uuid.uuid4()` for every v1 POST request; the exact value
/// is opaque to the API, so a deterministic-shape generator avoids a new
/// dependency (R-023).
fn idempotency_key() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default();
    let counter = IDEMPOTENCY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let high = nanos ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let low = high.rotate_left(17) ^ 0xA5A5_5A5A_A5A5_5A5A;
    let hex = format!("{high:016x}{low:016x}");
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

fn redact(message: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        message.to_string()
    } else {
        message.replace(api_key, "[REDACTED]")
    }
}

/// The SDK's non-JSON wording: `Invalid response body from API: <raw> (...)`.
fn invalid_response_body(status: u16, body: &str, api_key: &str) -> Value {
    let body = redact(body, api_key);
    error_object(format!(
        "Invalid response body from API: {body} (HTTP response code was {status})"
    ))
}

fn invalid_response(status: u16, body: &str, api_key: &str) -> Value {
    let body = redact(body, api_key);
    error_object(format!(
        "Invalid response body from API: {body:?} (HTTP response code was {status})"
    ))
}

/// Find a response header case-insensitively.
fn response_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Upstream `str(StripeError)`: the API `error.message`, prefixed with
/// `Request <request-id>: ` when the response carries a request id.
fn stripe_error_body(
    status: u16,
    headers: &[(String, String)],
    body: &str,
    api_key: &str,
) -> Value {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let message = match parsed {
        Some(Value::Object(map)) => match map.get("error") {
            Some(Value::Object(error)) => match error.get("message") {
                Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
                // Parity: stripe-python uses the literal `<empty message>`
                // placeholder when the error object carries no message.
                _ => Some("<empty message>".to_string()),
            },
            Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
            // A JSON object without an error envelope keeps the repr-style
            // invalid-response message (REG-120).
            _ => None,
        },
        // Non-JSON bodies use the SDK's `Invalid response body from API`
        // wording with the raw body (no quotes).
        _ => return invalid_response_body(status, body, api_key),
    };
    let Some(message) = message else {
        return invalid_response(status, body, api_key);
    };
    let message = match response_header(headers, "request-id") {
        Some(request_id) => format!("Request {request_id}: {message}"),
        None => message,
    };
    error_object(redact(&message, api_key))
}

/// Interpret one Stripe response: 2xx JSON passes through; everything else is
/// an upstream `{"error": ...}` object.
fn interpret_response(
    status: u16,
    headers: &[(String, String)],
    body: &str,
    api_key: &str,
) -> Result<Value, Value> {
    if (200..300).contains(&status) {
        serde_json::from_str(body).map_err(|_| invalid_response_body(status, body, api_key))
    } else {
        Err(stripe_error_body(status, headers, body, api_key))
    }
}

/// One API call. `params` are query parameters for `GET`/`DELETE` and the
/// form-encoded body for `POST`.
async fn request(
    ctx: &ToolContext,
    api_key: &str,
    method: HttpMethod,
    path: &str,
    params: Vec<(String, String)>,
) -> Result<Value, Value> {
    let mut headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
    let mut query = Vec::new();
    let mut body = None;
    match method {
        HttpMethod::Get | HttpMethod::Delete | HttpMethod::Head => query = params,
        HttpMethod::Post => {
            headers.push(("Idempotency-Key".to_string(), idempotency_key()));
            headers.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
            body = Some(encode_form(&params));
        }
        HttpMethod::Patch | HttpMethod::Put => body = Some(encode_form(&params)),
    }
    headers.push(("Stripe-Version".to_string(), API_VERSION.to_string()));
    let http_request = HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers,
        body,
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(http_request).await {
        Ok(response) => {
            interpret_response(response.status, &response.headers, &response.body, api_key)
        }
        Err(HttpError::Timeout) => Err(error_object("Stripe request failed: timeout")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => Err(error_object(
            format!("Stripe request failed: {}", redact(&message, api_key)),
        )),
    }
}

// ---------------------------------------------------------------------------
// Response projections (upstream `_format_*`)
// ---------------------------------------------------------------------------

fn format_customer(customer: &Value) -> Value {
    json!({
        "id": field(customer, "id"),
        "email": field(customer, "email"),
        "name": field(customer, "name"),
        "phone": field(customer, "phone"),
        "description": field(customer, "description"),
        "created": field(customer, "created"),
        "currency": field(customer, "currency"),
        "delinquent": field(customer, "delinquent"),
        "metadata": field(customer, "metadata"),
    })
}

fn format_subscription(subscription: &Value) -> Value {
    let items = subscription
        .get("items")
        .and_then(|items| items.get("data"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "id": field(item, "id"),
                        "price_id": item
                            .get("price")
                            .and_then(|price| price.get("id"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "quantity": field(item, "quantity"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "id": field(subscription, "id"),
        "customer": field(subscription, "customer"),
        "status": field(subscription, "status"),
        "current_period_start": field(subscription, "current_period_start"),
        "current_period_end": field(subscription, "current_period_end"),
        "cancel_at_period_end": field(subscription, "cancel_at_period_end"),
        "canceled_at": field(subscription, "canceled_at"),
        "trial_end": field(subscription, "trial_end"),
        "created": field(subscription, "created"),
        "items": items,
        "metadata": field(subscription, "metadata"),
    })
}

fn format_payment_intent(intent: &Value) -> Value {
    json!({
        "id": field(intent, "id"),
        "amount": field(intent, "amount"),
        "amount_received": field(intent, "amount_received"),
        "currency": field(intent, "currency"),
        "status": field(intent, "status"),
        "customer": field(intent, "customer"),
        "description": field(intent, "description"),
        "receipt_email": field(intent, "receipt_email"),
        "payment_method": field(intent, "payment_method"),
        "created": field(intent, "created"),
        "metadata": field(intent, "metadata"),
    })
}

fn format_charge(charge: &Value) -> Value {
    json!({
        "id": field(charge, "id"),
        "amount": field(charge, "amount"),
        "amount_captured": field(charge, "amount_captured"),
        "amount_refunded": field(charge, "amount_refunded"),
        "currency": field(charge, "currency"),
        "status": field(charge, "status"),
        "paid": field(charge, "paid"),
        "refunded": field(charge, "refunded"),
        "customer": field(charge, "customer"),
        "description": field(charge, "description"),
        "receipt_email": field(charge, "receipt_email"),
        "receipt_url": field(charge, "receipt_url"),
        "payment_intent": field(charge, "payment_intent"),
        "created": field(charge, "created"),
        "metadata": field(charge, "metadata"),
    })
}

fn format_refund(refund: &Value) -> Value {
    json!({
        "id": field(refund, "id"),
        "amount": field(refund, "amount"),
        "currency": field(refund, "currency"),
        "status": field(refund, "status"),
        "charge": field(refund, "charge"),
        "payment_intent": field(refund, "payment_intent"),
        "reason": field(refund, "reason"),
        "created": field(refund, "created"),
        "metadata": field(refund, "metadata"),
    })
}

fn format_invoice(invoice: &Value) -> Value {
    json!({
        "id": field(invoice, "id"),
        "customer": field(invoice, "customer"),
        "subscription": field(invoice, "subscription"),
        "status": field(invoice, "status"),
        "amount_due": field(invoice, "amount_due"),
        "amount_paid": field(invoice, "amount_paid"),
        "amount_remaining": field(invoice, "amount_remaining"),
        "currency": field(invoice, "currency"),
        "description": field(invoice, "description"),
        "hosted_invoice_url": field(invoice, "hosted_invoice_url"),
        "invoice_pdf": field(invoice, "invoice_pdf"),
        "due_date": field(invoice, "due_date"),
        "created": field(invoice, "created"),
        "period_start": field(invoice, "period_start"),
        "period_end": field(invoice, "period_end"),
        "metadata": field(invoice, "metadata"),
    })
}

fn format_invoice_item(item: &Value) -> Value {
    json!({
        "id": field(item, "id"),
        "customer": field(item, "customer"),
        "invoice": field(item, "invoice"),
        "amount": field(item, "amount"),
        "currency": field(item, "currency"),
        "description": field(item, "description"),
        "quantity": field(item, "quantity"),
        "created": field(item, "created"),
        "metadata": field(item, "metadata"),
    })
}

fn format_product(product: &Value) -> Value {
    json!({
        "id": field(product, "id"),
        "name": field(product, "name"),
        "description": field(product, "description"),
        "active": field(product, "active"),
        "created": field(product, "created"),
        "updated": field(product, "updated"),
        "metadata": field(product, "metadata"),
    })
}

fn format_price(price: &Value) -> Value {
    let recurring = match price.get("recurring") {
        Some(recurring) if truthy(recurring) => json!({
            "interval": field(recurring, "interval"),
            "interval_count": field(recurring, "interval_count"),
        }),
        _ => Value::Null,
    };
    json!({
        "id": field(price, "id"),
        "product": field(price, "product"),
        "currency": field(price, "currency"),
        "unit_amount": field(price, "unit_amount"),
        "nickname": field(price, "nickname"),
        "active": field(price, "active"),
        "type": field(price, "type"),
        "recurring": recurring,
        "created": field(price, "created"),
        "metadata": field(price, "metadata"),
    })
}

fn format_payment_link(link: &Value) -> Value {
    let line_items = link
        .get("line_items")
        .filter(|items| truthy(items))
        .and_then(|items| items.get("data"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "price": item
                            .get("price")
                            .filter(|price| truthy(price))
                            .and_then(|price| price.get("id"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "quantity": field(item, "quantity"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "id": field(link, "id"),
        "url": field(link, "url"),
        "active": field(link, "active"),
        "currency": field(link, "currency"),
        "line_items": line_items,
        "created": field(link, "created"),
        "metadata": field(link, "metadata"),
    })
}

fn format_coupon(coupon: &Value) -> Value {
    json!({
        "id": field(coupon, "id"),
        "name": field(coupon, "name"),
        "percent_off": field(coupon, "percent_off"),
        "amount_off": field(coupon, "amount_off"),
        "currency": field(coupon, "currency"),
        "duration": field(coupon, "duration"),
        "duration_in_months": field(coupon, "duration_in_months"),
        "max_redemptions": field(coupon, "max_redemptions"),
        "times_redeemed": field(coupon, "times_redeemed"),
        "valid": field(coupon, "valid"),
        "created": field(coupon, "created"),
        "metadata": field(coupon, "metadata"),
    })
}

fn format_balance_amounts(value: &Value) -> Vec<Value> {
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    json!({
                        "amount": field(entry, "amount"),
                        "currency": field(entry, "currency"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn format_balance(balance: &Value) -> Value {
    json!({
        "available": format_balance_amounts(&field(balance, "available")),
        "pending": format_balance_amounts(&field(balance, "pending")),
    })
}

fn format_balance_transaction(transaction: &Value) -> Value {
    json!({
        "id": field(transaction, "id"),
        "amount": field(transaction, "amount"),
        "currency": field(transaction, "currency"),
        "net": field(transaction, "net"),
        "fee": field(transaction, "fee"),
        "type": field(transaction, "type"),
        "status": field(transaction, "status"),
        "description": field(transaction, "description"),
        "created": field(transaction, "created"),
    })
}

fn format_webhook_endpoint(endpoint: &Value) -> Value {
    json!({
        "id": field(endpoint, "id"),
        "url": field(endpoint, "url"),
        "status": field(endpoint, "status"),
        "enabled_events": field(endpoint, "enabled_events"),
        "created": field(endpoint, "created"),
    })
}

fn format_payment_method(payment_method: &Value) -> Value {
    let card = match payment_method.get("card") {
        Some(card) if truthy(card) => json!({
            "brand": field(card, "brand"),
            "last4": field(card, "last4"),
            "exp_month": field(card, "exp_month"),
            "exp_year": field(card, "exp_year"),
            "country": field(card, "country"),
        }),
        _ => Value::Null,
    };
    json!({
        "id": field(payment_method, "id"),
        "type": field(payment_method, "type"),
        "customer": field(payment_method, "customer"),
        "card": card,
        "created": field(payment_method, "created"),
        "metadata": field(payment_method, "metadata"),
    })
}

fn format_dispute(dispute: &Value) -> Value {
    let evidence_due_by = match dispute.get("evidence_details") {
        Some(details) if truthy(details) => field(details, "due_by"),
        _ => Value::Null,
    };
    json!({
        "id": field(dispute, "id"),
        "amount": field(dispute, "amount"),
        "currency": field(dispute, "currency"),
        "charge": field(dispute, "charge"),
        "payment_intent": field(dispute, "payment_intent"),
        "reason": field(dispute, "reason"),
        "status": field(dispute, "status"),
        "created": field(dispute, "created"),
        "evidence_due_by": evidence_due_by,
    })
}

fn format_event(event: &Value) -> Value {
    let object_id = event
        .get("data")
        .and_then(|data| data.get("object"))
        .and_then(|object| {
            if object.is_object() {
                object.get("id")
            } else {
                None
            }
        })
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "id": field(event, "id"),
        "type": field(event, "type"),
        "created": field(event, "created"),
        "object_id": object_id,
    })
}

fn format_checkout_session(session: &Value) -> Value {
    json!({
        "id": field(session, "id"),
        "url": field(session, "url"),
        "mode": field(session, "mode"),
        "status": field(session, "status"),
        "payment_status": field(session, "payment_status"),
        "customer": field(session, "customer"),
        "amount_total": field(session, "amount_total"),
        "currency": field(session, "currency"),
        "created": field(session, "created"),
    })
}

fn format_delete(deleted: &Value) -> Value {
    json!({
        "id": field(deleted, "id"),
        "deleted": field(deleted, "deleted"),
    })
}

// ---------------------------------------------------------------------------
// Shared request builders
// ---------------------------------------------------------------------------

/// Add a JSON value only when it is truthy (upstream `if metadata:`).
fn push_truthy(pairs: &mut Vec<(String, String)>, name: &str, args: &Map<String, Value>) {
    if let Some(value) = args.get(name)
        && truthy(value)
    {
        encode_value(pairs, name, value);
    }
}

fn list_limit(args: &Map<String, Value>) -> i64 {
    optional_integer(args, "limit").unwrap_or(10).min(100)
}

fn push_cursor(pairs: &mut Vec<(String, String)>, args: &Map<String, Value>, name: &str) {
    if let Some(value) = optional_truthy_string(args, name) {
        push(pairs, name, value);
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

macro_rules! prefixed_id {
    ($args:expr, $name:literal, $prefix:literal) => {
        match require_id(&$args, $name, $prefix) {
            Ok(value) => value,
            Err(error) => return error,
        }
    };
}

macro_rules! required_value {
    ($args:expr, $name:literal) => {
        match require_non_empty(&$args, $name) {
            Ok(value) => value,
            Err(error) => return error,
        }
    };
}

fn handler_cancel_payment_intent(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "payment_intent_id", "pi_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/payment_intents/{id}/cancel"),
            Vec::new(),
        )
        .await
        {
            Ok(intent) => format_payment_intent(&intent),
            Err(error) => error,
        }
    })
}

fn handler_cancel_subscription(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "subscription_id", "sub_");
        let at_period_end = optional_boolean(&args, "at_period_end").unwrap_or(false);
        let path = format!("/v1/subscriptions/{id}");
        let result = if at_period_end {
            request(
                &ctx,
                &api_key,
                HttpMethod::Post,
                &path,
                vec![("cancel_at_period_end".to_string(), "true".to_string())],
            )
            .await
        } else {
            request(&ctx, &api_key, HttpMethod::Delete, &path, Vec::new()).await
        };
        match result {
            Ok(subscription) => format_subscription(&subscription),
            Err(error) => error,
        }
    })
}

fn handler_capture_charge(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "charge_id", "ch_");
        let amount = optional_integer(&args, "amount");
        if amount.is_some_and(|value| value <= 0) {
            return error_object("Amount must be positive");
        }
        let mut params = Vec::new();
        if let Some(amount) = amount {
            push(&mut params, "amount", amount.to_string());
        }
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/charges/{id}/capture"),
            params,
        )
        .await
        {
            Ok(charge) => format_charge(&charge),
            Err(error) => error,
        }
    })
}

fn handler_confirm_payment_intent(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "payment_intent_id", "pi_");
        let mut params = Vec::new();
        if let Some(payment_method) = optional_truthy_string(&args, "payment_method") {
            push(&mut params, "payment_method", payment_method);
        }
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/payment_intents/{id}/confirm"),
            params,
        )
        .await
        {
            Ok(intent) => format_payment_intent(&intent),
            Err(error) => error,
        }
    })
}

fn handler_create_checkout_session(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let Ok(line_items_json) = required_str(&args, "line_items_json") else {
            return error_object("line_items_json is required");
        };
        if line_items_json.is_empty() {
            return error_object("line_items_json is required");
        }
        let Ok(line_items) = serde_json::from_str::<Value>(&line_items_json) else {
            return error_object("line_items_json must be valid JSON");
        };
        match line_items.as_array() {
            Some(items) if !items.is_empty() => {}
            _ => return error_object("line_items_json must be a non-empty JSON array"),
        }
        let mode = optional_str(&args, "mode", "payment");
        if !matches!(mode.as_str(), "payment" | "subscription" | "setup") {
            return error_object("mode must be one of: payment, subscription, setup");
        }
        let customer_id = optional_truthy_string(&args, "customer_id");
        if customer_id
            .as_ref()
            .is_some_and(|customer| !customer.starts_with("cus_"))
        {
            return error_object("Invalid customer_id. Must start with: cus_");
        }
        let mut params = Vec::new();
        encode_value(&mut params, "line_items", &line_items);
        push(&mut params, "mode", mode);
        if let Some(success_url) = optional_truthy_string(&args, "success_url") {
            push(&mut params, "success_url", success_url);
        }
        if let Some(cancel_url) = optional_truthy_string(&args, "cancel_url") {
            push(&mut params, "cancel_url", cancel_url);
        }
        if let Some(customer_id) = customer_id {
            push(&mut params, "customer", customer_id);
        }
        push_truthy(&mut params, "metadata", &args);
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            "/v1/checkout/sessions",
            params,
        )
        .await
        {
            Ok(session) => format_checkout_session(&session),
            Err(error) => error,
        }
    })
}

fn handler_create_coupon(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let percent_off = optional_float(&args, "percent_off");
        let amount_off = optional_integer(&args, "amount_off");
        if percent_off.is_none() && amount_off.is_none() {
            return error_object("Either percent_off or amount_off is required");
        }
        if percent_off.is_some() && amount_off.is_some() {
            return error_object("Only one of percent_off or amount_off can be specified");
        }
        let currency = optional_truthy_string(&args, "currency");
        if amount_off.is_some() && currency.is_none() {
            return error_object("currency is required when using amount_off");
        }
        let duration = optional_str(&args, "duration", "once");
        if !matches!(duration.as_str(), "once" | "repeating" | "forever") {
            return error_object("duration must be one of: once, repeating, forever");
        }
        let duration_in_months = optional_integer(&args, "duration_in_months");
        if duration == "repeating" && duration_in_months.is_none() {
            return error_object("duration_in_months is required when duration is repeating");
        }
        let mut params = Vec::new();
        push(&mut params, "duration", duration);
        if let Some(percent_off) = percent_off {
            push(&mut params, "percent_off", format_float(percent_off));
        }
        if let Some(amount_off) = amount_off {
            push(&mut params, "amount_off", amount_off.to_string());
        }
        if let Some(currency) = currency {
            push(&mut params, "currency", currency);
        }
        if let Some(duration_in_months) = duration_in_months {
            push(
                &mut params,
                "duration_in_months",
                duration_in_months.to_string(),
            );
        }
        if let Some(name) = optional_truthy_string(&args, "name") {
            push(&mut params, "name", name);
        }
        if let Some(max_redemptions) = optional_integer(&args, "max_redemptions") {
            push(&mut params, "max_redemptions", max_redemptions.to_string());
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/coupons", params).await {
            Ok(coupon) => format_coupon(&coupon),
            Err(error) => error,
        }
    })
}

/// Python `str(float)`: integral floats keep a trailing `.0`.
fn format_float(value: f64) -> String {
    let text = value.to_string();
    if text.contains(['.', 'e', 'E']) {
        text
    } else {
        format!("{text}.0")
    }
}

fn handler_create_customer(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        for name in ["email", "name", "phone", "description"] {
            if let Some(value) = optional_truthy_string(&args, name) {
                push(&mut params, name, value);
            }
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/customers", params).await {
            Ok(customer) => format_customer(&customer),
            Err(error) => error,
        }
    })
}

fn handler_create_invoice(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let customer_id = prefixed_id!(args, "customer_id", "cus_");
        let mut params = Vec::new();
        push(&mut params, "customer", customer_id);
        push(
            &mut params,
            "auto_advance",
            if optional_boolean(&args, "auto_advance").unwrap_or(true) {
                "true"
            } else {
                "false"
            }
            .to_string(),
        );
        push(
            &mut params,
            "collection_method",
            optional_str(&args, "collection_method", "charge_automatically"),
        );
        if let Some(description) = optional_truthy_string(&args, "description") {
            push(&mut params, "description", description);
        }
        if let Some(days_until_due) = optional_integer(&args, "days_until_due") {
            push(&mut params, "days_until_due", days_until_due.to_string());
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/invoices", params).await {
            Ok(invoice) => format_invoice(&invoice),
            Err(error) => error,
        }
    })
}

fn handler_create_invoice_item(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let customer_id = prefixed_id!(args, "customer_id", "cus_");
        let amount = integer_arg(&args, "amount");
        if amount == 0 {
            return error_object("Amount must be non-zero");
        }
        let Ok(currency) = required_str(&args, "currency") else {
            return error_object("Currency must be a 3-letter ISO code (e.g., usd)");
        };
        if !valid_currency(Some(currency.as_str())) {
            return error_object("Currency must be a 3-letter ISO code (e.g., usd)");
        }
        let mut params = Vec::new();
        push(&mut params, "customer", customer_id);
        push(&mut params, "amount", amount.to_string());
        push(&mut params, "currency", currency);
        if let Some(description) = optional_truthy_string(&args, "description") {
            push(&mut params, "description", description);
        }
        if let Some(invoice_id) = optional_truthy_string(&args, "invoice_id") {
            push(&mut params, "invoice", invoice_id);
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/invoiceitems", params).await {
            Ok(item) => format_invoice_item(&item),
            Err(error) => error,
        }
    })
}

fn handler_create_payment_intent(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let amount = integer_arg(&args, "amount");
        if amount <= 0 {
            return error_object("Amount must be positive");
        }
        let Ok(currency) = required_str(&args, "currency") else {
            return error_object("Currency must be a 3-letter ISO code (e.g., usd, inr)");
        };
        if !valid_currency(Some(currency.as_str())) {
            return error_object("Currency must be a 3-letter ISO code (e.g., usd, inr)");
        }
        let payment_method_types = match args.get("payment_method_types") {
            Some(Value::Array(types)) if !types.is_empty() => Value::Array(types.clone()),
            _ => json!(["card"]),
        };
        let mut params = Vec::new();
        push(&mut params, "amount", amount.to_string());
        push(&mut params, "currency", currency);
        encode_value(&mut params, "payment_method_types", &payment_method_types);
        if let Some(customer_id) = optional_truthy_string(&args, "customer_id") {
            push(&mut params, "customer", customer_id);
        }
        if let Some(description) = optional_truthy_string(&args, "description") {
            push(&mut params, "description", description);
        }
        push_truthy(&mut params, "metadata", &args);
        if let Some(receipt_email) = optional_truthy_string(&args, "receipt_email") {
            push(&mut params, "receipt_email", receipt_email);
        }
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            "/v1/payment_intents",
            params,
        )
        .await
        {
            Ok(intent) => format_payment_intent(&intent),
            Err(error) => error,
        }
    })
}

fn handler_create_payment_link(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let price_id = prefixed_id!(args, "price_id", "price_");
        let quantity = optional_integer(&args, "quantity").unwrap_or(1);
        if quantity < 1 {
            return error_object("Quantity must be at least 1");
        }
        let mut params = Vec::new();
        push(&mut params, "line_items[0][price]", price_id);
        push(&mut params, "line_items[0][quantity]", quantity.to_string());
        push_truthy(&mut params, "metadata", &args);
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            "/v1/payment_links",
            params,
        )
        .await
        {
            Ok(link) => format_payment_link(&link),
            Err(error) => error,
        }
    })
}

fn handler_create_price(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let unit_amount = integer_arg(&args, "unit_amount");
        if unit_amount <= 0 {
            return error_object("unit_amount must be positive");
        }
        let Ok(currency) = required_str(&args, "currency") else {
            return error_object("Currency must be a 3-letter ISO code (e.g., usd)");
        };
        if !valid_currency(Some(currency.as_str())) {
            return error_object("Currency must be a 3-letter ISO code (e.g., usd)");
        }
        let product_id = prefixed_id!(args, "product_id", "prod_");
        let mut params = Vec::new();
        push(&mut params, "unit_amount", unit_amount.to_string());
        push(&mut params, "currency", currency);
        push(&mut params, "product", product_id);
        if let Some(interval) = optional_truthy_string(&args, "recurring_interval") {
            push(&mut params, "recurring[interval]", interval);
            if let Some(count) = optional_integer(&args, "recurring_interval_count") {
                push(&mut params, "recurring[interval_count]", count.to_string());
            }
        }
        if let Some(nickname) = optional_truthy_string(&args, "nickname") {
            push(&mut params, "nickname", nickname);
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/prices", params).await {
            Ok(price) => format_price(&price),
            Err(error) => error,
        }
    })
}

fn handler_create_product(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let name = match required_str(&args, "name") {
            Ok(name) if !name.is_empty() => name,
            _ => return error_object("Product name is required"),
        };
        let mut params = Vec::new();
        push(&mut params, "name", name);
        push(
            &mut params,
            "active",
            if optional_boolean(&args, "active").unwrap_or(true) {
                "true"
            } else {
                "false"
            }
            .to_string(),
        );
        if let Some(description) = optional_truthy_string(&args, "description") {
            push(&mut params, "description", description);
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/products", params).await {
            Ok(product) => format_product(&product),
            Err(error) => error,
        }
    })
}

fn handler_create_refund(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let charge_id = optional_truthy_string(&args, "charge_id");
        let payment_intent_id = optional_truthy_string(&args, "payment_intent_id");
        if charge_id.is_none() && payment_intent_id.is_none() {
            return error_object("Either charge_id or payment_intent_id is required");
        }
        let amount = optional_integer(&args, "amount");
        if amount.is_some_and(|value| value <= 0) {
            return error_object("Refund amount must be positive");
        }
        let mut params = Vec::new();
        if let Some(charge_id) = charge_id {
            push(&mut params, "charge", charge_id);
        }
        if let Some(payment_intent_id) = payment_intent_id {
            push(&mut params, "payment_intent", payment_intent_id);
        }
        if let Some(amount) = amount {
            push(&mut params, "amount", amount.to_string());
        }
        if let Some(reason) = optional_truthy_string(&args, "reason") {
            push(&mut params, "reason", reason);
        }
        push_truthy(&mut params, "metadata", &args);
        match request(&ctx, &api_key, HttpMethod::Post, "/v1/refunds", params).await {
            Ok(refund) => format_refund(&refund),
            Err(error) => error,
        }
    })
}

fn handler_create_subscription(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let customer_id = prefixed_id!(args, "customer_id", "cus_");
        let price_id = prefixed_id!(args, "price_id", "price_");
        let quantity = optional_integer(&args, "quantity").unwrap_or(1);
        if quantity < 1 {
            return error_object("Quantity must be at least 1");
        }
        let mut params = Vec::new();
        push(&mut params, "customer", customer_id);
        push(&mut params, "items[0][price]", price_id);
        push(&mut params, "items[0][quantity]", quantity.to_string());
        if let Some(days) = optional_integer(&args, "trial_period_days") {
            push(&mut params, "trial_period_days", days.to_string());
        }
        push_truthy(&mut params, "metadata", &args);
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            "/v1/subscriptions",
            params,
        )
        .await
        {
            Ok(subscription) => format_subscription(&subscription),
            Err(error) => error,
        }
    })
}

fn handler_delete_coupon(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let coupon_id = required_value!(args, "coupon_id");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Delete,
            &format!("/v1/coupons/{coupon_id}"),
            Vec::new(),
        )
        .await
        {
            Ok(deleted) => format_delete(&deleted),
            Err(error) => error,
        }
    })
}

fn handler_delete_invoice_item(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "invoice_item_id", "ii_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Delete,
            &format!("/v1/invoiceitems/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(deleted) => format_delete(&deleted),
            Err(error) => error,
        }
    })
}

fn handler_detach_payment_method(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "payment_method_id", "pm_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/payment_methods/{id}/detach"),
            Vec::new(),
        )
        .await
        {
            Ok(payment_method) => format_payment_method(&payment_method),
            Err(error) => error,
        }
    })
}

fn handler_finalize_invoice(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "invoice_id", "in_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/invoices/{id}/finalize"),
            Vec::new(),
        )
        .await
        {
            Ok(invoice) => format_invoice(&invoice),
            Err(error) => error,
        }
    })
}

fn handler_get_balance(_args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/balance", Vec::new()).await {
            Ok(balance) => format_balance(&balance),
            Err(error) => error,
        }
    })
}

fn handler_get_charge(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "charge_id", "ch_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/charges/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(charge) => format_charge(&charge),
            Err(error) => error,
        }
    })
}

fn handler_get_customer(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "customer_id", "cus_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/customers/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(customer) => format_customer(&customer),
            Err(error) => error,
        }
    })
}

fn handler_get_customer_by_email(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let Ok(email) = required_str(&args, "email") else {
            return error_object("Invalid email address");
        };
        if email.is_empty() || !email.contains('@') {
            return error_object("Invalid email address");
        }
        let params = vec![
            ("email".to_string(), email.clone()),
            ("limit".to_string(), "1".to_string()),
        ];
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/customers", params).await {
            Ok(response) => match response
                .get("data")
                .and_then(Value::as_array)
                .and_then(|customers| customers.first())
            {
                Some(customer) => format_customer(customer),
                None => error_object(format!("No customer found with email: {email}")),
            },
            Err(error) => error,
        }
    })
}

fn handler_get_invoice(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "invoice_id", "in_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/invoices/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(invoice) => format_invoice(&invoice),
            Err(error) => error,
        }
    })
}

fn handler_get_payment_intent(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "payment_intent_id", "pi_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/payment_intents/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(intent) => format_payment_intent(&intent),
            Err(error) => error,
        }
    })
}

fn handler_get_payment_link(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "payment_link_id", "plink_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/payment_links/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(link) => format_payment_link(&link),
            Err(error) => error,
        }
    })
}

fn handler_get_payment_method(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "payment_method_id", "pm_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/payment_methods/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(payment_method) => format_payment_method(&payment_method),
            Err(error) => error,
        }
    })
}

fn handler_get_price(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "price_id", "price_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/prices/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(price) => format_price(&price),
            Err(error) => error,
        }
    })
}

fn handler_get_product(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "product_id", "prod_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/products/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(product) => format_product(&product),
            Err(error) => error,
        }
    })
}

fn handler_get_refund(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "refund_id", "re_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/refunds/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(refund) => format_refund(&refund),
            Err(error) => error,
        }
    })
}

fn handler_get_subscription(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "subscription_id", "sub_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            &format!("/v1/subscriptions/{id}"),
            Vec::new(),
        )
        .await
        {
            Ok(subscription) => format_subscription(&subscription),
            Err(error) => error,
        }
    })
}

fn handler_get_subscription_status(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let customer_id = prefixed_id!(args, "customer_id", "cus_");
        let params = vec![
            ("customer".to_string(), customer_id.clone()),
            ("limit".to_string(), "10".to_string()),
        ];
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/subscriptions", params).await {
            Ok(response) => {
                let subscriptions = response
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if subscriptions.is_empty() {
                    return json!({
                        "customer_id": customer_id,
                        "status": "no_subscription",
                        "subscriptions": [],
                    });
                }
                let formatted: Vec<Value> = subscriptions.iter().map(format_subscription).collect();
                let status = formatted[0].get("status").cloned().unwrap_or(Value::Null);
                json!({
                    "customer_id": customer_id,
                    "status": status,
                    "subscriptions": formatted,
                })
            }
            Err(error) => error,
        }
    })
}

fn handler_list_balance_transactions(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(type_filter) = optional_truthy_string(&args, "type_filter") {
            push(&mut params, "type", type_filter);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            "/v1/balance_transactions",
            params,
        )
        .await
        {
            Ok(response) => wrap_list(&response, "transactions", format_balance_transaction),
            Err(error) => error,
        }
    })
}

fn handler_list_charges(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(customer_id) = optional_truthy_string(&args, "customer_id") {
            push(&mut params, "customer", customer_id);
        }
        if let Some(payment_intent_id) = optional_truthy_string(&args, "payment_intent_id") {
            push(&mut params, "payment_intent", payment_intent_id);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/charges", params).await {
            Ok(response) => wrap_list(&response, "charges", format_charge),
            Err(error) => error,
        }
    })
}

fn handler_list_coupons(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/coupons", params).await {
            Ok(response) => wrap_list(&response, "coupons", format_coupon),
            Err(error) => error,
        }
    })
}

fn handler_list_customers(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        push_cursor(&mut params, &args, "starting_after");
        if let Some(email) = optional_truthy_string(&args, "email") {
            push(&mut params, "email", email);
        }
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/customers", params).await {
            Ok(response) => wrap_list(&response, "customers", format_customer),
            Err(error) => error,
        }
    })
}

fn handler_list_disputes(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/disputes", params).await {
            Ok(response) => wrap_list(&response, "disputes", format_dispute),
            Err(error) => error,
        }
    })
}

fn handler_list_events(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(type_filter) = optional_truthy_string(&args, "type_filter") {
            push(&mut params, "type", type_filter);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/events", params).await {
            Ok(response) => wrap_list(&response, "events", format_event),
            Err(error) => error,
        }
    })
}

fn handler_list_invoice_items(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(customer_id) = optional_truthy_string(&args, "customer_id") {
            push(&mut params, "customer", customer_id);
        }
        if let Some(invoice_id) = optional_truthy_string(&args, "invoice_id") {
            push(&mut params, "invoice", invoice_id);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/invoiceitems", params).await {
            Ok(response) => wrap_list(&response, "invoice_items", format_invoice_item),
            Err(error) => error,
        }
    })
}

fn handler_list_invoices(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(customer_id) = optional_truthy_string(&args, "customer_id") {
            push(&mut params, "customer", customer_id);
        }
        if let Some(status) = optional_truthy_string(&args, "status") {
            push(&mut params, "status", status);
        }
        if let Some(subscription_id) = optional_truthy_string(&args, "subscription_id") {
            push(&mut params, "subscription", subscription_id);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/invoices", params).await {
            Ok(response) => wrap_list(&response, "invoices", format_invoice),
            Err(error) => error,
        }
    })
}

fn handler_list_payment_intents(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(customer_id) = optional_truthy_string(&args, "customer_id") {
            push(&mut params, "customer", customer_id);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            "/v1/payment_intents",
            params,
        )
        .await
        {
            Ok(response) => wrap_list(&response, "payment_intents", format_payment_intent),
            Err(error) => error,
        }
    })
}

fn handler_list_payment_links(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(active) = optional_boolean(&args, "active") {
            push(&mut params, "active", bool_text(active));
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/payment_links", params).await {
            Ok(response) => wrap_list(&response, "payment_links", format_payment_link),
            Err(error) => error,
        }
    })
}

fn handler_list_payment_methods(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let customer_id = prefixed_id!(args, "customer_id", "cus_");
        let mut params = Vec::new();
        push(&mut params, "customer", customer_id);
        push(
            &mut params,
            "type",
            optional_str(&args, "type_filter", "card"),
        );
        push(&mut params, "limit", list_limit(&args).to_string());
        push_cursor(&mut params, &args, "starting_after");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            "/v1/payment_methods",
            params,
        )
        .await
        {
            Ok(response) => wrap_list(&response, "payment_methods", format_payment_method),
            Err(error) => error,
        }
    })
}

fn handler_list_prices(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(product_id) = optional_truthy_string(&args, "product_id") {
            push(&mut params, "product", product_id);
        }
        if let Some(active) = optional_boolean(&args, "active") {
            push(&mut params, "active", bool_text(active));
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/prices", params).await {
            Ok(response) => wrap_list(&response, "prices", format_price),
            Err(error) => error,
        }
    })
}

fn handler_list_products(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(active) = optional_boolean(&args, "active") {
            push(&mut params, "active", bool_text(active));
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/products", params).await {
            Ok(response) => wrap_list(&response, "products", format_product),
            Err(error) => error,
        }
    })
}

fn handler_list_refunds(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(charge_id) = optional_truthy_string(&args, "charge_id") {
            push(&mut params, "charge", charge_id);
        }
        if let Some(payment_intent_id) = optional_truthy_string(&args, "payment_intent_id") {
            push(&mut params, "payment_intent", payment_intent_id);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/refunds", params).await {
            Ok(response) => wrap_list(&response, "refunds", format_refund),
            Err(error) => error,
        }
    })
}

fn handler_list_subscriptions(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        if let Some(customer_id) = optional_truthy_string(&args, "customer_id") {
            push(&mut params, "customer", customer_id);
        }
        if let Some(status) = optional_truthy_string(&args, "status") {
            push(&mut params, "status", status);
        }
        push_cursor(&mut params, &args, "starting_after");
        match request(&ctx, &api_key, HttpMethod::Get, "/v1/subscriptions", params).await {
            Ok(response) => wrap_list(&response, "subscriptions", format_subscription),
            Err(error) => error,
        }
    })
}

fn handler_list_webhook_endpoints(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let mut params = Vec::new();
        push(&mut params, "limit", list_limit(&args).to_string());
        push_cursor(&mut params, &args, "starting_after");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Get,
            "/v1/webhook_endpoints",
            params,
        )
        .await
        {
            Ok(response) => wrap_list(&response, "webhook_endpoints", format_webhook_endpoint),
            Err(error) => error,
        }
    })
}

fn handler_pay_invoice(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "invoice_id", "in_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/invoices/{id}/pay"),
            Vec::new(),
        )
        .await
        {
            Ok(invoice) => format_invoice(&invoice),
            Err(error) => error,
        }
    })
}

fn handler_update_customer(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "customer_id", "cus_");
        let mut params = Vec::new();
        for name in ["email", "name", "phone", "description"] {
            if let Some(value) = optional_truthy_string(&args, name) {
                push(&mut params, name, value);
            }
        }
        push_truthy(&mut params, "metadata", &args);
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/customers/{id}"),
            params,
        )
        .await
        {
            Ok(customer) => format_customer(&customer),
            Err(error) => error,
        }
    })
}

fn handler_update_price(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "price_id", "price_");
        let mut params = Vec::new();
        if let Some(active) = optional_boolean(&args, "active") {
            push(&mut params, "active", bool_text(active));
        }
        if let Some(nickname) = optional_truthy_string(&args, "nickname") {
            push(&mut params, "nickname", nickname);
        }
        push_truthy(&mut params, "metadata", &args);
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/prices/{id}"),
            params,
        )
        .await
        {
            Ok(price) => format_price(&price),
            Err(error) => error,
        }
    })
}

fn handler_update_product(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "product_id", "prod_");
        let mut params = Vec::new();
        if let Some(name) = optional_truthy_string(&args, "name") {
            push(&mut params, "name", name);
        }
        if let Some(description) = optional_truthy_string(&args, "description") {
            push(&mut params, "description", description);
        }
        if let Some(active) = optional_boolean(&args, "active") {
            push(&mut params, "active", bool_text(active));
        }
        push_truthy(&mut params, "metadata", &args);
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/products/{id}"),
            params,
        )
        .await
        {
            Ok(product) => format_product(&product),
            Err(error) => error,
        }
    })
}

fn handler_update_subscription(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "subscription_id", "sub_");
        let price_id = optional_truthy_string(&args, "price_id");
        let quantity = optional_integer(&args, "quantity");
        let cancel_at_period_end = optional_boolean(&args, "cancel_at_period_end");
        let path = format!("/v1/subscriptions/{id}");
        let mut params = Vec::new();
        push_truthy(&mut params, "metadata", &args);
        if let Some(cancel_at_period_end) = cancel_at_period_end {
            push(
                &mut params,
                "cancel_at_period_end",
                if cancel_at_period_end {
                    "true"
                } else {
                    "false"
                }
                .to_string(),
            );
        }
        if price_id.is_some() || quantity.is_some() {
            let subscription =
                match request(&ctx, &api_key, HttpMethod::Get, &path, Vec::new()).await {
                    Ok(subscription) => subscription,
                    Err(error) => return error,
                };
            let item_id = subscription
                .get("items")
                .and_then(|items| items.get("data"))
                .and_then(Value::as_array)
                .and_then(|items| items.first())
                .and_then(|item| item.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let Some(item_id) = item_id else {
                return error_object("Subscription has no items to update");
            };
            push(&mut params, "items[0][id]", item_id);
            if let Some(price_id) = price_id {
                push(&mut params, "items[0][price]", price_id);
            }
            if let Some(quantity) = quantity {
                push(&mut params, "items[0][quantity]", quantity.to_string());
            }
        }
        match request(&ctx, &api_key, HttpMethod::Post, &path, params).await {
            Ok(subscription) => format_subscription(&subscription),
            Err(error) => error,
        }
    })
}

fn handler_void_invoice(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = lookup_credential(&ctx) else {
            return auth_error();
        };
        let id = prefixed_id!(args, "invoice_id", "in_");
        match request(
            &ctx,
            &api_key,
            HttpMethod::Post,
            &format!("/v1/invoices/{id}/void"),
            Vec::new(),
        )
        .await
        {
            Ok(invoice) => format_invoice(&invoice),
            Err(error) => error,
        }
    })
}

/// Wrap the `data` array of a Stripe list response under `key`.
fn wrap_list(response: &Value, key: &str, format: fn(&Value) -> Value) -> Value {
    let entries = response
        .get("data")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(format).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut output = Map::new();
    output.insert("has_more".to_string(), field(response, "has_more"));
    output.insert(key.to_string(), Value::Array(entries));
    Value::Object(output)
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every Stripe action, in contract order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "stripe_cancel_payment_intent",
                "Cancel a PaymentIntent.",
                vec![ParamDef::required("payment_intent_id", "string")],
            ),
            handler_cancel_payment_intent,
        ),
        RegisteredTool::new(
            definition(
                "stripe_cancel_subscription",
                "Cancel a Stripe subscription.",
                vec![
                    ParamDef::required("subscription_id", "string"),
                    ParamDef::optional("at_period_end", "boolean", json!(false)),
                ],
            ),
            handler_cancel_subscription,
        ),
        RegisteredTool::new(
            definition(
                "stripe_capture_charge",
                "Capture an uncaptured charge.",
                vec![
                    ParamDef::required("charge_id", "string"),
                    ParamDef::optional("amount", "integer", json!(null)),
                ],
            ),
            handler_capture_charge,
        ),
        RegisteredTool::new(
            definition(
                "stripe_confirm_payment_intent",
                "Confirm a PaymentIntent to attempt payment collection.",
                vec![
                    ParamDef::required("payment_intent_id", "string"),
                    ParamDef::optional("payment_method", "string", json!(null)),
                ],
            ),
            handler_confirm_payment_intent,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_checkout_session",
                "Create a Stripe Checkout session for hosted payment.",
                vec![
                    ParamDef::required("line_items_json", "string"),
                    ParamDef::optional("mode", "string", json!("payment")),
                    ParamDef::optional("success_url", "string", json!("")),
                    ParamDef::optional("cancel_url", "string", json!("")),
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_checkout_session,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_coupon",
                "Create a discount coupon.",
                vec![
                    ParamDef::optional("percent_off", "number", json!(null)),
                    ParamDef::optional("amount_off", "integer", json!(null)),
                    ParamDef::optional("currency", "string", json!(null)),
                    ParamDef::optional("duration", "string", json!("once")),
                    ParamDef::optional("duration_in_months", "integer", json!(null)),
                    ParamDef::optional("name", "string", json!(null)),
                    ParamDef::optional("max_redemptions", "integer", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_coupon,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_customer",
                "Create a new Stripe customer.",
                vec![
                    ParamDef::optional("email", "string", json!(null)),
                    ParamDef::optional("name", "string", json!(null)),
                    ParamDef::optional("phone", "string", json!(null)),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_customer,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_invoice",
                "Create a new invoice for a customer.",
                vec![
                    ParamDef::required("customer_id", "string"),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("auto_advance", "boolean", json!(true)),
                    ParamDef::optional(
                        "collection_method",
                        "string",
                        json!("charge_automatically"),
                    ),
                    ParamDef::optional("days_until_due", "integer", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_invoice,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_invoice_item",
                "Add a line item to an existing or upcoming invoice.",
                vec![
                    ParamDef::required("customer_id", "string"),
                    ParamDef::required("amount", "integer"),
                    ParamDef::required("currency", "string"),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("invoice_id", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_invoice_item,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_payment_intent",
                "Create a PaymentIntent to collect a payment.",
                vec![
                    ParamDef::required("amount", "integer"),
                    ParamDef::required("currency", "string"),
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("payment_method_types", "array", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                    ParamDef::optional("receipt_email", "string", json!(null)),
                ],
            ),
            handler_create_payment_intent,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_payment_link",
                "Create a shareable payment link for a price.",
                vec![
                    ParamDef::required("price_id", "string"),
                    ParamDef::optional("quantity", "integer", json!(1)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_payment_link,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_price",
                "Create a price for a product.",
                vec![
                    ParamDef::required("unit_amount", "integer"),
                    ParamDef::required("currency", "string"),
                    ParamDef::required("product_id", "string"),
                    ParamDef::optional("recurring_interval", "string", json!(null)),
                    ParamDef::optional("recurring_interval_count", "integer", json!(null)),
                    ParamDef::optional("nickname", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_price,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_product",
                "Create a new Stripe product.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("active", "boolean", json!(true)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_product,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_refund",
                "Create a full or partial refund.",
                vec![
                    ParamDef::optional("charge_id", "string", json!(null)),
                    ParamDef::optional("payment_intent_id", "string", json!(null)),
                    ParamDef::optional("amount", "integer", json!(null)),
                    ParamDef::optional("reason", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_refund,
        ),
        RegisteredTool::new(
            definition(
                "stripe_create_subscription",
                "Create a new subscription for a customer.",
                vec![
                    ParamDef::required("customer_id", "string"),
                    ParamDef::required("price_id", "string"),
                    ParamDef::optional("quantity", "integer", json!(1)),
                    ParamDef::optional("trial_period_days", "integer", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_create_subscription,
        ),
        RegisteredTool::new(
            definition(
                "stripe_delete_coupon",
                "Delete a coupon.",
                vec![ParamDef::required("coupon_id", "string")],
            ),
            handler_delete_coupon,
        ),
        RegisteredTool::new(
            definition(
                "stripe_delete_invoice_item",
                "Delete a pending invoice item.",
                vec![ParamDef::required("invoice_item_id", "string")],
            ),
            handler_delete_invoice_item,
        ),
        RegisteredTool::new(
            definition(
                "stripe_detach_payment_method",
                "Detach a payment method from its customer.",
                vec![ParamDef::required("payment_method_id", "string")],
            ),
            handler_detach_payment_method,
        ),
        RegisteredTool::new(
            definition(
                "stripe_finalize_invoice",
                "Finalize a draft invoice, moving it to open status.",
                vec![ParamDef::required("invoice_id", "string")],
            ),
            handler_finalize_invoice,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_balance",
                "Retrieve the current account balance.",
                vec![],
            ),
            handler_get_balance,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_charge",
                "Retrieve a charge by ID.",
                vec![ParamDef::required("charge_id", "string")],
            ),
            handler_get_charge,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_customer",
                "Retrieve a Stripe customer by ID.",
                vec![ParamDef::required("customer_id", "string")],
            ),
            handler_get_customer,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_customer_by_email",
                "Look up a Stripe customer by email address.",
                vec![ParamDef::required("email", "string")],
            ),
            handler_get_customer_by_email,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_invoice",
                "Retrieve an invoice by ID.",
                vec![ParamDef::required("invoice_id", "string")],
            ),
            handler_get_invoice,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_payment_intent",
                "Retrieve a PaymentIntent by ID.",
                vec![ParamDef::required("payment_intent_id", "string")],
            ),
            handler_get_payment_intent,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_payment_link",
                "Retrieve a payment link by ID.",
                vec![ParamDef::required("payment_link_id", "string")],
            ),
            handler_get_payment_link,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_payment_method",
                "Retrieve a payment method by ID.",
                vec![ParamDef::required("payment_method_id", "string")],
            ),
            handler_get_payment_method,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_price",
                "Retrieve a price by ID.",
                vec![ParamDef::required("price_id", "string")],
            ),
            handler_get_price,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_product",
                "Retrieve a product by ID.",
                vec![ParamDef::required("product_id", "string")],
            ),
            handler_get_product,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_refund",
                "Retrieve a refund by ID.",
                vec![ParamDef::required("refund_id", "string")],
            ),
            handler_get_refund,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_subscription",
                "Retrieve a Stripe subscription by ID.",
                vec![ParamDef::required("subscription_id", "string")],
            ),
            handler_get_subscription,
        ),
        RegisteredTool::new(
            definition(
                "stripe_get_subscription_status",
                "Check the subscription status for a customer.",
                vec![ParamDef::required("customer_id", "string")],
            ),
            handler_get_subscription_status,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_balance_transactions",
                "List balance transactions (payouts, charges, refunds, etc.).",
                vec![
                    ParamDef::optional("type_filter", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_balance_transactions,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_charges",
                "List Stripe charges with optional filters.",
                vec![
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("payment_intent_id", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_charges,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_coupons",
                "List all coupons.",
                vec![
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_coupons,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_customers",
                "List Stripe customers with optional filters.",
                vec![
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                    ParamDef::optional("email", "string", json!(null)),
                ],
            ),
            handler_list_customers,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_disputes",
                "List payment disputes (chargebacks).",
                vec![
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_disputes,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_events",
                "List recent API events (webhooks, state changes).",
                vec![
                    ParamDef::optional("type_filter", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_events,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_invoice_items",
                "List invoice items with optional filters.",
                vec![
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("invoice_id", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_invoice_items,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_invoices",
                "List Stripe invoices with optional filters.",
                vec![
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("status", "string", json!(null)),
                    ParamDef::optional("subscription_id", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_invoices,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_payment_intents",
                "List PaymentIntents with optional filters.",
                vec![
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_payment_intents,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_payment_links",
                "List payment links with optional filters.",
                vec![
                    ParamDef::optional("active", "boolean", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_payment_links,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_payment_methods",
                "List payment methods attached to a customer.",
                vec![
                    ParamDef::required("customer_id", "string"),
                    ParamDef::optional("type_filter", "string", json!("card")),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_payment_methods,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_prices",
                "List Stripe prices with optional filters.",
                vec![
                    ParamDef::optional("product_id", "string", json!(null)),
                    ParamDef::optional("active", "boolean", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_prices,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_products",
                "List Stripe products with optional filters.",
                vec![
                    ParamDef::optional("active", "boolean", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_products,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_refunds",
                "List refunds with optional filters.",
                vec![
                    ParamDef::optional("charge_id", "string", json!(null)),
                    ParamDef::optional("payment_intent_id", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_refunds,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_subscriptions",
                "List Stripe subscriptions with optional filters.",
                vec![
                    ParamDef::optional("customer_id", "string", json!(null)),
                    ParamDef::optional("status", "string", json!(null)),
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_subscriptions,
        ),
        RegisteredTool::new(
            definition(
                "stripe_list_webhook_endpoints",
                "List all configured webhook endpoints.",
                vec![
                    ParamDef::optional("limit", "integer", json!(10)),
                    ParamDef::optional("starting_after", "string", json!(null)),
                ],
            ),
            handler_list_webhook_endpoints,
        ),
        RegisteredTool::new(
            definition(
                "stripe_pay_invoice",
                "Attempt to pay an open invoice immediately.",
                vec![ParamDef::required("invoice_id", "string")],
            ),
            handler_pay_invoice,
        ),
        RegisteredTool::new(
            definition(
                "stripe_update_customer",
                "Update an existing Stripe customer.",
                vec![
                    ParamDef::required("customer_id", "string"),
                    ParamDef::optional("email", "string", json!(null)),
                    ParamDef::optional("name", "string", json!(null)),
                    ParamDef::optional("phone", "string", json!(null)),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_update_customer,
        ),
        RegisteredTool::new(
            definition(
                "stripe_update_price",
                "Update an existing price (only active, nickname, and metadata can be updated).",
                vec![
                    ParamDef::required("price_id", "string"),
                    ParamDef::optional("active", "boolean", json!(null)),
                    ParamDef::optional("nickname", "string", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_update_price,
        ),
        RegisteredTool::new(
            definition(
                "stripe_update_product",
                "Update an existing product.",
                vec![
                    ParamDef::required("product_id", "string"),
                    ParamDef::optional("name", "string", json!(null)),
                    ParamDef::optional("description", "string", json!(null)),
                    ParamDef::optional("active", "boolean", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                ],
            ),
            handler_update_product,
        ),
        RegisteredTool::new(
            definition(
                "stripe_update_subscription",
                "Update an existing subscription.",
                vec![
                    ParamDef::required("subscription_id", "string"),
                    ParamDef::optional("price_id", "string", json!(null)),
                    ParamDef::optional("quantity", "integer", json!(null)),
                    ParamDef::optional("metadata", "object", json!(null)),
                    ParamDef::optional("cancel_at_period_end", "boolean", json!(null)),
                ],
            ),
            handler_update_subscription,
        ),
        RegisteredTool::new(
            definition(
                "stripe_void_invoice",
                "Void an open invoice, marking it uncollectible.",
                vec![ParamDef::required("invoice_id", "string")],
            ),
            handler_void_invoice,
        ),
    ]
}
