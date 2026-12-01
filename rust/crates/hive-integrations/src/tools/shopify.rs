//! Shopify Admin REST API: orders, products and customers (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/shopify_tool/shopify_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/shopify.py` (`shopify` ->
//! `SHOPIFY_ACCESS_TOKEN`, `shopify_store_name` -> `SHOPIFY_STORE_NAME`).
//! Contract: `contracts/integration-tools.json` module `shopify_tool`. Python
//! is the parity source.
//!
//! Parity: base `https://{store}.myshopify.com/admin/api/2025-01`; requests
//! carry `X-Shopify-Access-Token`, `Content-Type` and `Accept` in upstream
//! order. Query parameters keep upstream insertion order and `limit` is capped
//! at 250. The status table maps 401/402/403/404/429 to their texts and other
//! `>= 400` statuses to `Shopify API error (HTTP <status>): <errors|body>`.
//! Response projections match upstream field by field.
//!
//! Known differences: a non-JSON success body returns
//! `Shopify API error: invalid JSON response` instead of raising (R-036); a
//! non-numeric `customer_id` returns an error dictionary instead of raising
//! `ValueError` (R-036). The access token is redacted from surfaced transport
//! messages (R-018).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "shopify_tool";
/// Shopify Admin API version.
pub const API_VERSION: &str = "2025-01";
/// Upstream request timeout (`httpx.*(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key for the access token.
pub const CREDENTIAL_NAME: &str = "shopify";
/// Environment variable backing the access token.
pub const TOKEN_ENV_VAR: &str = "SHOPIFY_ACCESS_TOKEN";
/// Credential-store key for the store subdomain.
pub const STORE_CREDENTIAL_NAME: &str = "shopify_store_name";
/// Environment variable backing the store subdomain.
pub const STORE_ENV_VAR: &str = "SHOPIFY_STORE_NAME";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn credential(ctx: &ToolContext, name: &str, env_name: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env_name)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn credentials(ctx: &ToolContext) -> Result<(String, String), Value> {
    let token = credential(ctx, CREDENTIAL_NAME, TOKEN_ENV_VAR);
    let store = credential(ctx, STORE_CREDENTIAL_NAME, STORE_ENV_VAR);
    match (token, store) {
        (Some(token), Some(store)) => Ok((token, store)),
        _ => Err(json!({
            "error": "Shopify credentials not configured",
            "help": "Set SHOPIFY_ACCESS_TOKEN and SHOPIFY_STORE_NAME environment variables or configure via credential store",
        })),
    }
}

fn base_url(store: &str) -> String {
    format!("https://{store}.myshopify.com/admin/api/{API_VERSION}")
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("X-Shopify-Access-Token".to_string(), token.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

/// Length of a JSON array, or 0 for anything else (Python `len(x or [])`).
fn array_len(value: Option<&Value>) -> usize {
    value.and_then(Value::as_array).map(Vec::len).unwrap_or(0)
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Shopify API error: invalid JSON response"),
    }
}

fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

/// Render the `errors` value of an error body the way the upstream f-string
/// would for strings; structured values fall back to compact JSON (R-036).
fn detail(errors: Value, body: &str) -> String {
    match errors {
        Value::String(text) => text,
        Value::Null => body.to_string(),
        other => other.to_string(),
    }
}

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        401 => error_object("Invalid Shopify access token"),
        402 => error_object("Shopify store is frozen or payment required"),
        403 => error_object("Insufficient API scopes for this Shopify resource"),
        404 => error_object("Shopify resource not found"),
        429 => error_object("Shopify rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let errors = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|value| value.get("errors").cloned());
            let detail = errors
                .map(|errors| detail(errors, body))
                .unwrap_or_else(|| body.to_string());
            error_object(format!("Shopify API error (HTTP {status}): {detail}"))
        }
        _ => parse_json(body),
    }
}

/// Send one request and map transport failures onto the upstream texts.
async fn send(
    ctx: &ToolContext,
    method: HttpMethod,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
    token: &str,
) -> Result<Value, Value> {
    let request = HttpRequest {
        method,
        url,
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => Ok(handle_response(response.status, &response.body)),
        Err(HttpError::Timeout) => Err(error_object("Request timed out")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => Err(error_object(
            format!("Network error: {}", message.replace(token, "[REDACTED]")),
        )),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_list_orders(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let status = optional_str(&args, "status", "any");
        let financial_status = optional_str(&args, "financial_status", "");
        let fulfillment_status = optional_str(&args, "fulfillment_status", "");
        let limit = optional_i64(&args, "limit", 50).min(250);

        let mut query = vec![
            ("status".to_string(), status),
            ("limit".to_string(), limit.to_string()),
        ];
        if !financial_status.is_empty() {
            query.push(("financial_status".to_string(), financial_status));
        }
        if !fulfillment_status.is_empty() {
            query.push(("fulfillment_status".to_string(), fulfillment_status));
        }

        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/orders.json", base_url(&store)),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let orders: Vec<Value> = result
            .get("orders")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|order| {
                        json!({
                            "id": get_or(order, "id", Value::Null),
                            "name": get_or(order, "name", Value::Null),
                            "email": get_or(order, "email", Value::Null),
                            "created_at": get_or(order, "created_at", Value::Null),
                            "financial_status": get_or(order, "financial_status", Value::Null),
                            "fulfillment_status": get_or(order, "fulfillment_status", Value::Null),
                            "total_price": get_or(order, "total_price", Value::Null),
                            "currency": get_or(order, "currency", Value::Null),
                            "line_item_count": array_len(order.get("line_items")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"count": orders.len(), "orders": orders})
    })
}

fn handler_get_order(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let order_id = optional_str(&args, "order_id", "");
        if order_id.is_empty() {
            return error_object("order_id is required");
        }
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/orders/{order_id}.json", base_url(&store)),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let order = get_or(&result, "order", json!({}));
        let line_items: Vec<Value> = order
            .get("line_items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        json!({
                            "title": get_or(item, "title", Value::Null),
                            "quantity": get_or(item, "quantity", Value::Null),
                            "price": get_or(item, "price", Value::Null),
                            "sku": get_or(item, "sku", Value::Null),
                            "variant_id": get_or(item, "variant_id", Value::Null),
                            "product_id": get_or(item, "product_id", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let customer = order.get("customer").cloned().unwrap_or(json!({}));
        json!({
            "id": get_or(&order, "id", Value::Null),
            "name": get_or(&order, "name", Value::Null),
            "email": get_or(&order, "email", Value::Null),
            "created_at": get_or(&order, "created_at", Value::Null),
            "updated_at": get_or(&order, "updated_at", Value::Null),
            "financial_status": get_or(&order, "financial_status", Value::Null),
            "fulfillment_status": get_or(&order, "fulfillment_status", Value::Null),
            "total_price": get_or(&order, "total_price", Value::Null),
            "subtotal_price": get_or(&order, "subtotal_price", Value::Null),
            "total_tax": get_or(&order, "total_tax", Value::Null),
            "currency": get_or(&order, "currency", Value::Null),
            "line_items": line_items,
            "shipping_address": get_or(&order, "shipping_address", Value::Null),
            "billing_address": get_or(&order, "billing_address", Value::Null),
            "customer": {
                "id": get_or(&customer, "id", Value::Null),
                "email": get_or(&customer, "email", Value::Null),
                "first_name": get_or(&customer, "first_name", Value::Null),
                "last_name": get_or(&customer, "last_name", Value::Null),
            },
            "note": get_or(&order, "note", Value::Null),
            "tags": get_or(&order, "tags", Value::Null),
        })
    })
}

fn handler_list_products(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let status = optional_str(&args, "status", "");
        let product_type = optional_str(&args, "product_type", "");
        let vendor = optional_str(&args, "vendor", "");
        let limit = optional_i64(&args, "limit", 50).min(250);

        let mut query = vec![("limit".to_string(), limit.to_string())];
        if !status.is_empty() {
            query.push(("status".to_string(), status));
        }
        if !product_type.is_empty() {
            query.push(("product_type".to_string(), product_type));
        }
        if !vendor.is_empty() {
            query.push(("vendor".to_string(), vendor));
        }

        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/products.json", base_url(&store)),
            query,
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let products: Vec<Value> = result
            .get("products")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|product| {
                        json!({
                            "id": get_or(product, "id", Value::Null),
                            "title": get_or(product, "title", Value::Null),
                            "vendor": get_or(product, "vendor", Value::Null),
                            "product_type": get_or(product, "product_type", Value::Null),
                            "status": get_or(product, "status", Value::Null),
                            "handle": get_or(product, "handle", Value::Null),
                            "created_at": get_or(product, "created_at", Value::Null),
                            "variant_count": array_len(product.get("variants")),
                            "tags": get_or(product, "tags", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"count": products.len(), "products": products})
    })
}

fn handler_get_product(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let product_id = optional_str(&args, "product_id", "");
        if product_id.is_empty() {
            return error_object("product_id is required");
        }
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/products/{product_id}.json", base_url(&store)),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let product = get_or(&result, "product", json!({}));
        let variants: Vec<Value> = product
            .get("variants")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|variant| {
                        json!({
                            "id": get_or(variant, "id", Value::Null),
                            "title": get_or(variant, "title", Value::Null),
                            "price": get_or(variant, "price", Value::Null),
                            "sku": get_or(variant, "sku", Value::Null),
                            "inventory_quantity": get_or(variant, "inventory_quantity", Value::Null),
                            "option1": get_or(variant, "option1", Value::Null),
                            "option2": get_or(variant, "option2", Value::Null),
                            "option3": get_or(variant, "option3", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let images: Vec<Value> = product
            .get("images")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|image| {
                        json!({
                            "id": get_or(image, "id", Value::Null),
                            "src": get_or(image, "src", Value::Null),
                            "position": get_or(image, "position", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "id": get_or(&product, "id", Value::Null),
            "title": get_or(&product, "title", Value::Null),
            "body_html": get_or(&product, "body_html", Value::Null),
            "vendor": get_or(&product, "vendor", Value::Null),
            "product_type": get_or(&product, "product_type", Value::Null),
            "handle": get_or(&product, "handle", Value::Null),
            "status": get_or(&product, "status", Value::Null),
            "created_at": get_or(&product, "created_at", Value::Null),
            "updated_at": get_or(&product, "updated_at", Value::Null),
            "tags": get_or(&product, "tags", Value::Null),
            "variants": variants,
            "options": get_or(&product, "options", json!([])),
            "images": images,
        })
    })
}

fn handler_list_customers(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let limit = optional_i64(&args, "limit", 50).min(250);
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/customers.json", base_url(&store)),
            vec![("limit".to_string(), limit.to_string())],
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let customers: Vec<Value> = result
            .get("customers")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|customer| {
                        json!({
                            "id": get_or(customer, "id", Value::Null),
                            "first_name": get_or(customer, "first_name", Value::Null),
                            "last_name": get_or(customer, "last_name", Value::Null),
                            "email": get_or(customer, "email", Value::Null),
                            "phone": get_or(customer, "phone", Value::Null),
                            "orders_count": get_or(customer, "orders_count", Value::Null),
                            "total_spent": get_or(customer, "total_spent", Value::Null),
                            "state": get_or(customer, "state", Value::Null),
                            "tags": get_or(customer, "tags", Value::Null),
                            "created_at": get_or(customer, "created_at", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"count": customers.len(), "customers": customers})
    })
}

fn handler_search_customers(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let query = optional_str(&args, "query", "");
        if query.is_empty() {
            return error_object("query is required");
        }
        let limit = optional_i64(&args, "limit", 50).min(250);
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/customers/search.json", base_url(&store)),
            vec![
                ("query".to_string(), query),
                ("limit".to_string(), limit.to_string()),
            ],
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let customers: Vec<Value> = result
            .get("customers")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|customer| {
                        json!({
                            "id": get_or(customer, "id", Value::Null),
                            "first_name": get_or(customer, "first_name", Value::Null),
                            "last_name": get_or(customer, "last_name", Value::Null),
                            "email": get_or(customer, "email", Value::Null),
                            "phone": get_or(customer, "phone", Value::Null),
                            "orders_count": get_or(customer, "orders_count", Value::Null),
                            "total_spent": get_or(customer, "total_spent", Value::Null),
                            "state": get_or(customer, "state", Value::Null),
                            "tags": get_or(customer, "tags", Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"count": customers.len(), "customers": customers})
    })
}

fn handler_update_product(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let product_id = optional_str(&args, "product_id", "");
        if product_id.is_empty() {
            return error_object("product_id is required");
        }

        let mut product = Map::new();
        for name in [
            "title",
            "body_html",
            "vendor",
            "product_type",
            "tags",
            "status",
        ] {
            let value = optional_str(&args, name, "");
            if !value.is_empty() {
                product.insert(name.to_string(), json!(value));
            }
        }
        if product.is_empty() {
            return error_object("At least one field to update is required");
        }

        let result = match send(
            &ctx,
            HttpMethod::Put,
            format!("{}/products/{product_id}.json", base_url(&store)),
            Vec::new(),
            Some(json!({"product": Value::Object(product)})),
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let product = get_or(&result, "product", json!({}));
        json!({
            "id": get_or(&product, "id", Value::Null),
            "title": get_or(&product, "title", Value::Null),
            "vendor": get_or(&product, "vendor", Value::Null),
            "product_type": get_or(&product, "product_type", Value::Null),
            "status": get_or(&product, "status", Value::Null),
            "tags": get_or(&product, "tags", Value::Null),
            "updated_at": get_or(&product, "updated_at", Value::Null),
            "result": "updated",
        })
    })
}

fn handler_get_customer(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let customer_id = optional_str(&args, "customer_id", "");
        if customer_id.is_empty() {
            return error_object("customer_id is required");
        }
        let result = match send(
            &ctx,
            HttpMethod::Get,
            format!("{}/customers/{customer_id}.json", base_url(&store)),
            Vec::new(),
            None,
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let customer = get_or(&result, "customer", json!({}));
        let addresses: Vec<Value> = customer
            .get("addresses")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|address| {
                        json!({
                            "id": get_or(address, "id", Value::Null),
                            "address1": get_or(address, "address1", Value::Null),
                            "city": get_or(address, "city", Value::Null),
                            "province": get_or(address, "province", Value::Null),
                            "country": get_or(address, "country", Value::Null),
                            "zip": get_or(address, "zip", Value::Null),
                            "default": get_or(address, "default", json!(false)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "id": get_or(&customer, "id", Value::Null),
            "first_name": get_or(&customer, "first_name", Value::Null),
            "last_name": get_or(&customer, "last_name", Value::Null),
            "email": get_or(&customer, "email", Value::Null),
            "phone": get_or(&customer, "phone", Value::Null),
            "orders_count": get_or(&customer, "orders_count", Value::Null),
            "total_spent": get_or(&customer, "total_spent", Value::Null),
            "state": get_or(&customer, "state", Value::Null),
            "tags": get_or(&customer, "tags", Value::Null),
            "note": get_or(&customer, "note", Value::Null),
            "verified_email": get_or(&customer, "verified_email", Value::Null),
            "tax_exempt": get_or(&customer, "tax_exempt", Value::Null),
            "created_at": get_or(&customer, "created_at", Value::Null),
            "updated_at": get_or(&customer, "updated_at", Value::Null),
            "addresses": addresses,
        })
    })
}

fn handler_create_draft_order(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let (token, store) = match credentials(&ctx) {
            Ok(creds) => creds,
            Err(error) => return error,
        };
        let line_items_json = optional_str(&args, "line_items_json", "");
        if line_items_json.is_empty() {
            return error_object("line_items_json is required");
        }
        let line_items = match serde_json::from_str::<Value>(&line_items_json) {
            Ok(value) => value,
            Err(_) => return error_object("line_items_json must be valid JSON"),
        };
        let is_nonempty_array = line_items.as_array().is_some_and(|items| !items.is_empty());
        if !is_nonempty_array {
            return error_object("line_items_json must be a non-empty JSON array");
        }

        let customer_id = optional_str(&args, "customer_id", "");
        let note = optional_str(&args, "note", "");
        let tags = optional_str(&args, "tags", "");

        let mut draft_order = Map::new();
        draft_order.insert("line_items".to_string(), line_items);
        if !customer_id.is_empty() {
            let Ok(id) = customer_id.trim().parse::<i64>() else {
                return error_object(format!("customer_id must be an integer: {customer_id}"));
            };
            draft_order.insert("customer".to_string(), json!({"id": id}));
        }
        if !note.is_empty() {
            draft_order.insert("note".to_string(), json!(note));
        }
        if !tags.is_empty() {
            draft_order.insert("tags".to_string(), json!(tags));
        }

        let result = match send(
            &ctx,
            HttpMethod::Post,
            format!("{}/draft_orders.json", base_url(&store)),
            Vec::new(),
            Some(json!({"draft_order": Value::Object(draft_order)})),
            &token,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        if has_error(&result) {
            return result;
        }

        let draft = get_or(&result, "draft_order", json!({}));
        json!({
            "id": get_or(&draft, "id", Value::Null),
            "name": get_or(&draft, "name", Value::Null),
            "status": get_or(&draft, "status", Value::Null),
            "total_price": get_or(&draft, "total_price", Value::Null),
            "subtotal_price": get_or(&draft, "subtotal_price", Value::Null),
            "total_tax": get_or(&draft, "total_tax", Value::Null),
            "currency": get_or(&draft, "currency", Value::Null),
            "invoice_url": get_or(&draft, "invoice_url", Value::Null),
            "created_at": get_or(&draft, "created_at", Value::Null),
            "line_item_count": array_len(draft.get("line_items")),
            "result": "created",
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
                "shopify_create_draft_order",
                "Create a draft order in Shopify.",
                vec![
                    ParamDef::required("line_items_json", "string"),
                    optional("customer_id", "string", json!("")),
                    optional("note", "string", json!("")),
                    optional("tags", "string", json!("")),
                ],
            ),
            handler_create_draft_order,
        ),
        RegisteredTool::new(
            definition(
                "shopify_get_customer",
                "Get a single Shopify customer by ID.",
                vec![ParamDef::required("customer_id", "string")],
            ),
            handler_get_customer,
        ),
        RegisteredTool::new(
            definition(
                "shopify_get_order",
                "Get a single Shopify order by ID.",
                vec![ParamDef::required("order_id", "string")],
            ),
            handler_get_order,
        ),
        RegisteredTool::new(
            definition(
                "shopify_get_product",
                "Get a single Shopify product by ID.",
                vec![ParamDef::required("product_id", "string")],
            ),
            handler_get_product,
        ),
        RegisteredTool::new(
            definition(
                "shopify_list_customers",
                "List customers from a Shopify store.",
                vec![optional("limit", "integer", json!(50))],
            ),
            handler_list_customers,
        ),
        RegisteredTool::new(
            definition(
                "shopify_list_orders",
                "List orders from a Shopify store.",
                vec![
                    optional("status", "string", json!("any")),
                    optional("financial_status", "string", json!("")),
                    optional("fulfillment_status", "string", json!("")),
                    optional("limit", "integer", json!(50)),
                ],
            ),
            handler_list_orders,
        ),
        RegisteredTool::new(
            definition(
                "shopify_list_products",
                "List products from a Shopify store.",
                vec![
                    optional("status", "string", json!("")),
                    optional("product_type", "string", json!("")),
                    optional("vendor", "string", json!("")),
                    optional("limit", "integer", json!(50)),
                ],
            ),
            handler_list_products,
        ),
        RegisteredTool::new(
            definition(
                "shopify_search_customers",
                "Search Shopify customers by email, name, or other fields.",
                vec![
                    ParamDef::required("query", "string"),
                    optional("limit", "integer", json!(50)),
                ],
            ),
            handler_search_customers,
        ),
        RegisteredTool::new(
            definition(
                "shopify_update_product",
                "Update an existing Shopify product.",
                vec![
                    ParamDef::required("product_id", "string"),
                    optional("title", "string", json!("")),
                    optional("body_html", "string", json!("")),
                    optional("vendor", "string", json!("")),
                    optional("product_type", "string", json!("")),
                    optional("tags", "string", json!("")),
                    optional("status", "string", json!("")),
                ],
            ),
            handler_update_product,
        ),
    ]
}
