//! Behaviour parity for the Shopify module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers, body order and timeout, and an error
//! path (credential guard, argument guards, status table, timeouts and token
//! redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::shopify;

const TOKEN: &str = "shopify-token";
const STORE: &str = "test-store";
const TIMEOUT: Duration = Duration::from_secs(30);

fn base() -> String {
    format!("https://{STORE}.myshopify.com/admin/api/2025-01")
}

fn tool(name: &str) -> RegisteredTool {
    shopify::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("shopify", TOKEN),
            ("shopify_store_name", STORE),
        ])),
    )
}

fn no_credentials_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("shopify", ""),
            ("shopify_store_name", ""),
        ])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("X-Shopify-Access-Token".to_string(), TOKEN.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn assert_request(
    request: &RecordedRequest,
    method: HttpMethod,
    target: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) {
    assert_eq!(request.method, method, "method for {target}");
    assert_eq!(request.url, target, "url");
    assert_eq!(request.query, query, "query for {target}");
    assert_eq!(request.headers, headers(), "headers for {target}");
    assert_eq!(
        request.body,
        body.map(|value| value.to_string()),
        "body for {target}"
    );
    assert_eq!(request.timeout, TIMEOUT, "timeout for {target}");
    assert!(!request.follow_redirects);
}

fn required_args(registered: &RegisteredTool) -> Map<String, Value> {
    registered
        .definition
        .params
        .iter()
        .filter(|param| param.required)
        .map(|param| {
            let value = match param.json_type {
                "integer" => json!(1),
                "number" => json!(1.0),
                "boolean" => json!(true),
                "array" => json!(["x"]),
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[test]
fn every_action_requires_credentials() {
    for registered in shopify::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_credentials_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Shopify credentials not configured",
                "help": "Set SHOPIFY_ACCESS_TOKEN and SHOPIFY_STORE_NAME environment variables or configure via credential store",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_orders_success_projects_and_caps_limit() {
    let response = json!({
        "orders": [{
            "id": 1,
            "name": "#1001",
            "email": "a@example.com",
            "created_at": "2024-01-01T00:00:00Z",
            "financial_status": "paid",
            "fulfillment_status": null,
            "total_price": "10.00",
            "currency": "USD",
            "line_items": [{"title": "A"}, {"title": "B"}],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/orders.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_list_orders")
        .call(
            args(&[
                ("status", json!("open")),
                ("financial_status", json!("paid")),
                ("fulfillment_status", json!("shipped")),
                ("limit", json!(400)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "orders": [{
                "id": 1,
                "name": "#1001",
                "email": "a@example.com",
                "created_at": "2024-01-01T00:00:00Z",
                "financial_status": "paid",
                "fulfillment_status": null,
                "total_price": "10.00",
                "currency": "USD",
                "line_item_count": 2,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/orders.json", base()),
        query(&[
            ("status", "open"),
            ("limit", "250"),
            ("financial_status", "paid"),
            ("fulfillment_status", "shipped"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_order_success_projects_customer_and_line_items() {
    let response = json!({
        "order": {
            "id": 7,
            "name": "#1007",
            "email": "b@example.com",
            "created_at": "c",
            "updated_at": "u",
            "financial_status": "pending",
            "fulfillment_status": "unfulfilled",
            "total_price": "20.00",
            "subtotal_price": "18.00",
            "total_tax": "2.00",
            "currency": "EUR",
            "line_items": [{
                "title": "Widget",
                "quantity": 2,
                "price": "9.00",
                "sku": "W-1",
                "variant_id": 3,
                "product_id": 4,
            }],
            "shipping_address": {"city": "Paris"},
            "billing_address": {"city": "Lyon"},
            "customer": {"id": 9, "email": "b@example.com", "first_name": "B", "last_name": "C"},
            "note": "n",
            "tags": "t1,t2",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/orders/7.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_get_order")
        .call(args(&[("order_id", json!("7"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 7,
            "name": "#1007",
            "email": "b@example.com",
            "created_at": "c",
            "updated_at": "u",
            "financial_status": "pending",
            "fulfillment_status": "unfulfilled",
            "total_price": "20.00",
            "subtotal_price": "18.00",
            "total_tax": "2.00",
            "currency": "EUR",
            "line_items": [{
                "title": "Widget",
                "quantity": 2,
                "price": "9.00",
                "sku": "W-1",
                "variant_id": 3,
                "product_id": 4,
            }],
            "shipping_address": {"city": "Paris"},
            "billing_address": {"city": "Lyon"},
            "customer": {"id": 9, "email": "b@example.com", "first_name": "B", "last_name": "C"},
            "note": "n",
            "tags": "t1,t2",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/orders/7.json", base()),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_products_success_projects_variant_count() {
    let response = json!({
        "products": [{
            "id": 1,
            "title": "Shirt",
            "vendor": "Acme",
            "product_type": "Apparel",
            "status": "active",
            "handle": "shirt",
            "created_at": "c",
            "variants": [{}, {}],
            "tags": "sale",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/products.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_list_products")
        .call(
            args(&[
                ("status", json!("active")),
                ("product_type", json!("Apparel")),
                ("vendor", json!("Acme")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "products": [{
                "id": 1,
                "title": "Shirt",
                "vendor": "Acme",
                "product_type": "Apparel",
                "status": "active",
                "handle": "shirt",
                "created_at": "c",
                "variant_count": 2,
                "tags": "sale",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/products.json", base()),
        query(&[
            ("limit", "50"),
            ("status", "active"),
            ("product_type", "Apparel"),
            ("vendor", "Acme"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_product_success_projects_variants_images_and_options() {
    let response = json!({
        "product": {
            "id": 1,
            "title": "Shirt",
            "body_html": "<p>x</p>",
            "vendor": "Acme",
            "product_type": "Apparel",
            "handle": "shirt",
            "status": "active",
            "created_at": "c",
            "updated_at": "u",
            "tags": "sale",
            "variants": [{
                "id": 2,
                "title": "S",
                "price": "9.00",
                "sku": "S-1",
                "inventory_quantity": 5,
                "option1": "S",
                "option2": null,
                "option3": null,
            }],
            "options": [{"name": "Size", "values": ["S"]}],
            "images": [{"id": 3, "src": "https://img", "position": 1}],
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/products/1.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_get_product")
        .call(args(&[("product_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 1,
            "title": "Shirt",
            "body_html": "<p>x</p>",
            "vendor": "Acme",
            "product_type": "Apparel",
            "handle": "shirt",
            "status": "active",
            "created_at": "c",
            "updated_at": "u",
            "tags": "sale",
            "variants": [{
                "id": 2,
                "title": "S",
                "price": "9.00",
                "sku": "S-1",
                "inventory_quantity": 5,
                "option1": "S",
                "option2": null,
                "option3": null,
            }],
            "options": [{"name": "Size", "values": ["S"]}],
            "images": [{"id": 3, "src": "https://img", "position": 1}],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/products/1.json", base()),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_customers_success_projects() {
    let response = json!({
        "customers": [{
            "id": 5,
            "first_name": "Ada",
            "last_name": "L",
            "email": "ada@example.com",
            "phone": "1",
            "orders_count": 3,
            "total_spent": "40.00",
            "state": "enabled",
            "tags": "vip",
            "created_at": "c",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/customers.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_list_customers")
        .call(args(&[("limit", json!(10))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "customers": [{
                "id": 5,
                "first_name": "Ada",
                "last_name": "L",
                "email": "ada@example.com",
                "phone": "1",
                "orders_count": 3,
                "total_spent": "40.00",
                "state": "enabled",
                "tags": "vip",
                "created_at": "c",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/customers.json", base()),
        query(&[("limit", "10")]),
        None,
    );
}

#[tokio::test]
async fn search_customers_success_orders_query_parameters() {
    let response = json!({
        "customers": [{"id": 5, "email": "ada@example.com"}],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/customers/search.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_search_customers")
        .call(
            args(&[
                ("query", json!("email:ada@example.com")),
                ("limit", json!(5)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "customers": [{
                "id": 5,
                "first_name": null,
                "last_name": null,
                "email": "ada@example.com",
                "phone": null,
                "orders_count": null,
                "total_spent": null,
                "state": null,
                "tags": null,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/customers/search.json", base()),
        query(&[("query", "email:ada@example.com"), ("limit", "5")]),
        None,
    );
}

#[tokio::test]
async fn update_product_success_sends_only_provided_fields() {
    let response = json!({
        "product": {
            "id": 1,
            "title": "New",
            "vendor": "Acme",
            "product_type": "Apparel",
            "status": "draft",
            "tags": "x",
            "updated_at": "u",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &format!("{}/products/1.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_update_product")
        .call(
            args(&[
                ("product_id", json!("1")),
                ("title", json!("New")),
                ("status", json!("draft")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": 1,
            "title": "New",
            "vendor": "Acme",
            "product_type": "Apparel",
            "status": "draft",
            "tags": "x",
            "updated_at": "u",
            "result": "updated",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &format!("{}/products/1.json", base()),
        query(&[]),
        Some(json!({"product": {"title": "New", "status": "draft"}})),
    );
}

#[tokio::test]
async fn get_customer_success_projects_addresses() {
    let response = json!({
        "customer": {
            "id": 5,
            "first_name": "Ada",
            "last_name": "L",
            "email": "ada@example.com",
            "phone": "1",
            "orders_count": 3,
            "total_spent": "40.00",
            "state": "enabled",
            "tags": "vip",
            "note": "n",
            "verified_email": true,
            "tax_exempt": false,
            "created_at": "c",
            "updated_at": "u",
            "addresses": [{
                "id": 6,
                "address1": "1 Main",
                "city": "Town",
                "province": "P",
                "country": "US",
                "zip": "12345",
            }],
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/customers/5.json", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_get_customer")
        .call(args(&[("customer_id", json!("5"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 5,
            "first_name": "Ada",
            "last_name": "L",
            "email": "ada@example.com",
            "phone": "1",
            "orders_count": 3,
            "total_spent": "40.00",
            "state": "enabled",
            "tags": "vip",
            "note": "n",
            "verified_email": true,
            "tax_exempt": false,
            "created_at": "c",
            "updated_at": "u",
            "addresses": [{
                "id": 6,
                "address1": "1 Main",
                "city": "Town",
                "province": "P",
                "country": "US",
                "zip": "12345",
                "default": false,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/customers/5.json", base()),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_draft_order_success_builds_the_body() {
    let response = json!({
        "draft_order": {
            "id": 11,
            "name": "#D11",
            "status": "open",
            "total_price": "18.00",
            "subtotal_price": "18.00",
            "total_tax": "0.00",
            "currency": "USD",
            "invoice_url": "https://invoice",
            "created_at": "c",
            "line_items": [{"title": "A"}],
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{}/draft_orders.json", base()),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("shopify_create_draft_order")
        .call(
            args(&[
                (
                    "line_items_json",
                    json!(r#"[{"variant_id": 1, "quantity": 2}]"#),
                ),
                ("customer_id", json!("42")),
                ("note", json!("n")),
                ("tags", json!("t")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": 11,
            "name": "#D11",
            "status": "open",
            "total_price": "18.00",
            "subtotal_price": "18.00",
            "total_tax": "0.00",
            "currency": "USD",
            "invoice_url": "https://invoice",
            "created_at": "c",
            "line_item_count": 1,
            "result": "created",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{}/draft_orders.json", base()),
        query(&[]),
        Some(json!({
            "draft_order": {
                "line_items": [{"variant_id": 1, "quantity": 2}],
                "customer": {"id": 42},
                "note": "n",
                "tags": "t",
            },
        })),
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("shopify_get_order")
            .call(args(&[("order_id", json!(""))]), &ctx)
            .await,
        json!({"error": "order_id is required"})
    );
    assert_eq!(
        tool("shopify_get_product")
            .call(args(&[("product_id", json!(""))]), &ctx)
            .await,
        json!({"error": "product_id is required"})
    );
    assert_eq!(
        tool("shopify_search_customers")
            .call(args(&[("query", json!(""))]), &ctx)
            .await,
        json!({"error": "query is required"})
    );
    assert_eq!(
        tool("shopify_update_product")
            .call(args(&[("product_id", json!("1"))]), &ctx)
            .await,
        json!({"error": "At least one field to update is required"})
    );
    assert_eq!(
        tool("shopify_get_customer")
            .call(args(&[("customer_id", json!(""))]), &ctx)
            .await,
        json!({"error": "customer_id is required"})
    );
    assert_eq!(
        tool("shopify_create_draft_order")
            .call(args(&[("line_items_json", json!("not json"))]), &ctx)
            .await,
        json!({"error": "line_items_json must be valid JSON"})
    );
    assert_eq!(
        tool("shopify_create_draft_order")
            .call(args(&[("line_items_json", json!("[]"))]), &ctx)
            .await,
        json!({"error": "line_items_json must be a non-empty JSON array"})
    );
    assert_eq!(
        tool("shopify_create_draft_order")
            .call(
                args(&[
                    ("line_items_json", json!("[{}]")),
                    ("customer_id", json!("abc")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "customer_id must be an integer: abc"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_table_matches_upstream() {
    let target = format!("{}/orders.json", base());
    for (status, message) in [
        (401, "Invalid Shopify access token"),
        (402, "Shopify store is frozen or payment required"),
        (403, "Insufficient API scopes for this Shopify resource"),
        (404, "Shopify resource not found"),
        (429, "Shopify rate limit exceeded. Try again later."),
    ] {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &target,
            status,
            "{}",
        ));
        let ctx = context(mock);
        assert_eq!(
            tool("shopify_list_orders").call(args(&[]), &ctx).await,
            json!({"error": message}),
            "status {status}"
        );
    }

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        json!({"errors": "boom"}).to_string(),
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("shopify_list_orders").call(args(&[]), &ctx).await,
        json!({"error": "Shopify API error (HTTP 500): boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        "raw failure",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("shopify_list_orders").call(args(&[]), &ctx).await,
        json!({"error": "Shopify API error (HTTP 500): raw failure"})
    );
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let target = format!("{}/orders.json", base());
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &target));
    let ctx = context(mock);
    assert_eq!(
        tool("shopify_list_orders").call(args(&[]), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock =
        Arc::new(MockHttpClient::new().with_network_error_for(HttpMethod::Get, &target, &message));
    let ctx = context(mock);
    assert_eq!(
        tool("shopify_list_orders").call(args(&[]), &ctx).await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
