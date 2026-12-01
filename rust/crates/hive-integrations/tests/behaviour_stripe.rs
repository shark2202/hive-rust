//! Behaviour parity for the Stripe module (TOOL-04).
//!
//! Every request goes through `MockHttpClient` (R-020); no test reaches the
//! public network. Each of the 54 actions has a success case asserting the
//! complete returned JSON, the method, URL, query/form body, headers
//! (`Authorization`, `Stripe-Version`, `Content-Type`, `Idempotency-Key`),
//! timeout and redirect policy. Error cases cover missing credentials,
//! 401/402/404/429 with Stripe `error.message`, invalid JSON responses,
//! timeouts, transport failures (with secret redaction), every upstream
//! validation branch and the two-request subscription update.

use std::sync::Arc;

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::stripe::{self, API_BASE, API_VERSION, TIMEOUT};
use serde_json::{Map, Value, json};

const KEY: &str = "sk_test_fixture_key";

fn tool(name: &str) -> RegisteredTool {
    stripe::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("stripe", KEY)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("stripe", "")]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn target(path: &str) -> String {
    format!("{API_BASE}{path}")
}

fn pairs(values: &[(&str, &str)]) -> Vec<(String, String)> {
    values
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn assert_headers(request: &RecordedRequest, post: bool) {
    assert_eq!(request.timeout, TIMEOUT);
    assert!(!request.follow_redirects);
    assert_eq!(request.headers[0].0, "Authorization");
    assert_eq!(request.headers[0].1, format!("Bearer {KEY}"));
    if post {
        assert_eq!(request.headers[1].0, "Idempotency-Key");
        let idempotency = &request.headers[1].1;
        assert_eq!(idempotency.len(), 36, "uuid shape: {idempotency}");
        let bytes = idempotency.as_bytes();
        for index in [8, 13, 18, 23] {
            assert_eq!(bytes[index], b'-', "uuid shape: {idempotency}");
        }
        assert_eq!(idempotency.as_bytes()[14], b'4', "uuid v4: {idempotency}");
        assert_eq!(request.headers[2].0, "Content-Type");
        assert_eq!(request.headers[2].1, "application/x-www-form-urlencoded");
        assert_eq!(
            request.headers[3],
            ("Stripe-Version".to_string(), API_VERSION.to_string())
        );
        assert_eq!(request.headers.len(), 4);
    } else {
        assert_eq!(
            request.headers[1],
            ("Stripe-Version".to_string(), API_VERSION.to_string())
        );
        assert_eq!(request.headers.len(), 2);
    }
}

fn assert_get(request: &RecordedRequest, path: &str, query: Vec<(String, String)>) {
    assert_eq!(request.method, HttpMethod::Get);
    assert_eq!(request.url, target(path));
    assert_eq!(request.query, query);
    assert_eq!(request.body, None);
    assert_headers(request, false);
}

fn assert_post(request: &RecordedRequest, path: &str, body: &str) {
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, target(path));
    assert!(request.query.is_empty());
    assert_eq!(request.body, Some(body.to_string()));
    assert_headers(request, true);
}

fn assert_delete(request: &RecordedRequest, path: &str) {
    assert_eq!(request.method, HttpMethod::Delete);
    assert_eq!(request.url, target(path));
    assert!(request.query.is_empty());
    assert_eq!(request.body, None);
    assert_headers(request, false);
}

async fn run_get(
    name: &str,
    arguments: Map<String, Value>,
    path: &str,
    query: Vec<(String, String)>,
    response: Value,
    expected: Value,
) {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target(path),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    assert_eq!(tool(name).call(arguments, &ctx).await, expected, "{name}");
    assert_get(&mock.requests()[0], path, query);
}

async fn run_post(
    name: &str,
    arguments: Map<String, Value>,
    path: &str,
    body: &str,
    response: Value,
    expected: Value,
) {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &target(path),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    assert_eq!(tool(name).call(arguments, &ctx).await, expected, "{name}");
    assert_post(&mock.requests()[0], path, body);
}

async fn run_delete(
    name: &str,
    arguments: Map<String, Value>,
    path: &str,
    response: Value,
    expected: Value,
) {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &target(path),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    assert_eq!(tool(name).call(arguments, &ctx).await, expected, "{name}");
    assert_delete(&mock.requests()[0], path);
}

fn list_response(items: Value) -> Value {
    json!({"object": "list", "data": items, "has_more": false})
}

// ---------------------------------------------------------------------------
// Fixtures (exactly the fields the upstream `_format_*` methods project)
// ---------------------------------------------------------------------------

fn customer() -> Value {
    json!({
        "id": "cus_1",
        "email": "alice@example.com",
        "name": "Alice",
        "phone": "+15551234567",
        "description": "VIP",
        "created": 1_700_000_000,
        "currency": "usd",
        "delinquent": false,
        "metadata": {"tier": "gold"},
    })
}

fn subscription_api() -> Value {
    json!({
        "id": "sub_1",
        "customer": "cus_1",
        "status": "active",
        "current_period_start": 1_700_000_000,
        "current_period_end": 1_702_592_000,
        "cancel_at_period_end": false,
        "canceled_at": null,
        "trial_end": null,
        "created": 1_699_990_000,
        "items": {"data": [{"id": "si_1", "price": {"id": "price_1"}, "quantity": 2}]},
        "metadata": {"plan": "pro"},
    })
}

fn subscription_expected() -> Value {
    json!({
        "id": "sub_1",
        "customer": "cus_1",
        "status": "active",
        "current_period_start": 1_700_000_000,
        "current_period_end": 1_702_592_000,
        "cancel_at_period_end": false,
        "canceled_at": null,
        "trial_end": null,
        "created": 1_699_990_000,
        "items": [{"id": "si_1", "price_id": "price_1", "quantity": 2}],
        "metadata": {"plan": "pro"},
    })
}

fn payment_intent() -> Value {
    json!({
        "id": "pi_1",
        "amount": 2000,
        "amount_received": 2000,
        "currency": "usd",
        "status": "succeeded",
        "customer": "cus_1",
        "description": "Order #123",
        "receipt_email": "r@example.com",
        "payment_method": "pm_1",
        "created": 1_700_000_000,
        "metadata": {"order": "123"},
    })
}

fn charge() -> Value {
    json!({
        "id": "ch_1",
        "amount": 2000,
        "amount_captured": 2000,
        "amount_refunded": 0,
        "currency": "usd",
        "status": "succeeded",
        "paid": true,
        "refunded": false,
        "customer": "cus_1",
        "description": "Charge",
        "receipt_email": "r@example.com",
        "receipt_url": "https://pay.stripe.com/receipts/ch_1",
        "payment_intent": "pi_1",
        "created": 1_700_000_000,
        "metadata": {"m": "1"},
    })
}

fn refund() -> Value {
    json!({
        "id": "re_1",
        "amount": 1000,
        "currency": "usd",
        "status": "succeeded",
        "charge": "ch_1",
        "payment_intent": "pi_1",
        "reason": "customer_request",
        "created": 1_700_000_000,
        "metadata": {"m": "1"},
    })
}

fn invoice() -> Value {
    json!({
        "id": "in_1",
        "customer": "cus_1",
        "subscription": "sub_1",
        "status": "open",
        "amount_due": 2000,
        "amount_paid": 0,
        "amount_remaining": 2000,
        "currency": "usd",
        "description": "March",
        "hosted_invoice_url": "https://invoice.stripe.com/i/in_1",
        "invoice_pdf": "https://invoice.stripe.com/i/in_1.pdf",
        "due_date": 1_702_592_000,
        "created": 1_700_000_000,
        "period_start": 1_699_990_000,
        "period_end": 1_702_592_000,
        "metadata": {"m": "1"},
    })
}

fn invoice_item() -> Value {
    json!({
        "id": "ii_1",
        "customer": "cus_1",
        "invoice": "in_1",
        "amount": -500,
        "currency": "usd",
        "description": "Credit",
        "quantity": 1,
        "created": 1_700_000_000,
        "metadata": {"m": "1"},
    })
}

fn product() -> Value {
    json!({
        "id": "prod_1",
        "name": "Premium Plan",
        "description": "Full access",
        "active": true,
        "created": 1_700_000_000,
        "updated": 1_700_000_100,
        "metadata": {"tier": "premium"},
    })
}

fn price() -> Value {
    json!({
        "id": "price_1",
        "product": "prod_1",
        "currency": "usd",
        "unit_amount": 999,
        "nickname": "Basic",
        "active": true,
        "type": "recurring",
        "recurring": {"interval": "month", "interval_count": 2},
        "created": 1_700_000_000,
        "metadata": {"tier": "basic"},
    })
}

fn payment_link_api() -> Value {
    json!({
        "id": "plink_1",
        "url": "https://buy.stripe.com/test",
        "active": true,
        "currency": "usd",
        "line_items": {"data": [{"price": {"id": "price_1"}, "quantity": 2}]},
        "created": 1_700_000_000,
        "metadata": {"m": "1"},
    })
}

fn payment_link_expected() -> Value {
    json!({
        "id": "plink_1",
        "url": "https://buy.stripe.com/test",
        "active": true,
        "currency": "usd",
        "line_items": [{"price": "price_1", "quantity": 2}],
        "created": 1_700_000_000,
        "metadata": {"m": "1"},
    })
}

fn coupon() -> Value {
    json!({
        "id": "WELCOME25",
        "name": "WELCOME25",
        "percent_off": 25.0,
        "amount_off": null,
        "currency": null,
        "duration": "once",
        "duration_in_months": null,
        "max_redemptions": null,
        "times_redeemed": 0,
        "valid": true,
        "created": 1_700_000_000,
        "metadata": {"campaign": "fall"},
    })
}

fn balance() -> Value {
    json!({
        "available": [{"amount": 1000, "currency": "usd"}],
        "pending": [{"amount": 200, "currency": "usd"}],
    })
}

fn balance_transaction() -> Value {
    json!({
        "id": "txn_1",
        "amount": 2000,
        "currency": "usd",
        "net": 1900,
        "fee": 100,
        "type": "charge",
        "status": "available",
        "description": "Charge",
        "created": 1_700_000_000,
    })
}

fn webhook_endpoint() -> Value {
    json!({
        "id": "we_1",
        "url": "https://example.com/hook",
        "status": "enabled",
        "enabled_events": ["charge.succeeded"],
        "created": 1_700_000_000,
    })
}

fn payment_method() -> Value {
    json!({
        "id": "pm_1",
        "type": "card",
        "customer": "cus_1",
        "card": {
            "brand": "visa",
            "last4": "4242",
            "exp_month": 12,
            "exp_year": 2030,
            "country": "US",
        },
        "created": 1_700_000_000,
        "metadata": {"m": "1"},
    })
}

fn dispute_api() -> Value {
    json!({
        "id": "dp_1",
        "amount": 2000,
        "currency": "usd",
        "charge": "ch_1",
        "payment_intent": "pi_1",
        "reason": "fraudulent",
        "status": "needs_response",
        "created": 1_700_000_000,
        "evidence_details": {"due_by": 1_702_592_000},
    })
}

fn dispute_expected() -> Value {
    json!({
        "id": "dp_1",
        "amount": 2000,
        "currency": "usd",
        "charge": "ch_1",
        "payment_intent": "pi_1",
        "reason": "fraudulent",
        "status": "needs_response",
        "created": 1_700_000_000,
        "evidence_due_by": 1_702_592_000,
    })
}

fn event_api() -> Value {
    json!({
        "id": "evt_1",
        "type": "charge.succeeded",
        "created": 1_700_000_000,
        "data": {"object": {"id": "ch_1"}},
    })
}

fn event_expected() -> Value {
    json!({
        "id": "evt_1",
        "type": "charge.succeeded",
        "created": 1_700_000_000,
        "object_id": "ch_1",
    })
}

fn checkout_session() -> Value {
    json!({
        "id": "cs_test_1",
        "url": "https://checkout.stripe.com/c/pay/cs_test_1",
        "mode": "payment",
        "status": "open",
        "payment_status": "unpaid",
        "customer": "cus_1",
        "amount_total": 2000,
        "currency": "usd",
        "created": 1_700_000_000,
    })
}

// ---------------------------------------------------------------------------
// Success cases: one per action
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stripe_customers_success_cases() {
    run_post(
        "stripe_create_customer",
        args(&[
            ("email", json!("alice@example.com")),
            ("name", json!("Alice")),
            ("phone", json!("+15551234567")),
            ("description", json!("VIP")),
            ("metadata", json!({"tier": "gold"})),
        ]),
        "/v1/customers",
        "email=alice%40example.com&name=Alice&phone=%2B15551234567&description=VIP&metadata[tier]=gold",
        customer(),
        customer(),
    )
    .await;

    run_get(
        "stripe_get_customer",
        args(&[("customer_id", json!("cus_1"))]),
        "/v1/customers/cus_1",
        Vec::new(),
        customer(),
        customer(),
    )
    .await;

    run_get(
        "stripe_get_customer_by_email",
        args(&[("email", json!("alice@example.com"))]),
        "/v1/customers",
        pairs(&[("email", "alice@example.com"), ("limit", "1")]),
        list_response(json!([customer()])),
        customer(),
    )
    .await;

    run_post(
        "stripe_update_customer",
        args(&[
            ("customer_id", json!("cus_1")),
            ("email", json!("new@example.com")),
            ("name", json!("Alice B")),
            ("phone", json!("+15550000000")),
            ("description", json!("VIP+")),
            ("metadata", json!({"tier": "platinum"})),
        ]),
        "/v1/customers/cus_1",
        "email=new%40example.com&name=Alice+B&phone=%2B15550000000&description=VIP%2B&metadata[tier]=platinum",
        customer(),
        customer(),
    )
    .await;

    run_get(
        "stripe_list_customers",
        args(&[
            ("limit", json!(5)),
            ("starting_after", json!("cus_0")),
            ("email", json!("alice@example.com")),
        ]),
        "/v1/customers",
        pairs(&[
            ("limit", "5"),
            ("starting_after", "cus_0"),
            ("email", "alice@example.com"),
        ]),
        list_response(json!([customer()])),
        json!({"has_more": false, "customers": [customer()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_subscriptions_success_cases() {
    run_get(
        "stripe_get_subscription",
        args(&[("subscription_id", json!("sub_1"))]),
        "/v1/subscriptions/sub_1",
        Vec::new(),
        subscription_api(),
        subscription_expected(),
    )
    .await;

    run_get(
        "stripe_get_subscription_status",
        args(&[("customer_id", json!("cus_1"))]),
        "/v1/subscriptions",
        pairs(&[("customer", "cus_1"), ("limit", "10")]),
        list_response(json!([subscription_api()])),
        json!({
            "customer_id": "cus_1",
            "status": "active",
            "subscriptions": [subscription_expected()],
        }),
    )
    .await;

    run_get(
        "stripe_list_subscriptions",
        args(&[
            ("customer_id", json!("cus_1")),
            ("status", json!("active")),
            ("limit", json!(10)),
            ("starting_after", json!("sub_0")),
        ]),
        "/v1/subscriptions",
        pairs(&[
            ("limit", "10"),
            ("customer", "cus_1"),
            ("status", "active"),
            ("starting_after", "sub_0"),
        ]),
        list_response(json!([subscription_api()])),
        json!({"has_more": false, "subscriptions": [subscription_expected()]}),
    )
    .await;

    run_post(
        "stripe_create_subscription",
        args(&[
            ("customer_id", json!("cus_1")),
            ("price_id", json!("price_1")),
            ("quantity", json!(2)),
            ("trial_period_days", json!(14)),
            ("metadata", json!({"m": "1"})),
        ]),
        "/v1/subscriptions",
        "customer=cus_1&items[0][price]=price_1&items[0][quantity]=2&trial_period_days=14&metadata[m]=1",
        subscription_api(),
        subscription_expected(),
    )
    .await;

    // Updating price/quantity first retrieves the subscription to discover the
    // existing item id, then POSTs the item update (two upstream requests).
    let path = "/v1/subscriptions/sub_1";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &target(path),
                200,
                subscription_api().to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &target(path),
                200,
                subscription_api().to_string(),
            ),
    );
    let ctx = context(mock.clone());
    let value = tool("stripe_update_subscription")
        .call(
            args(&[
                ("subscription_id", json!("sub_1")),
                ("price_id", json!("price_2")),
                ("quantity", json!(3)),
                ("metadata", json!({"m": "1"})),
                ("cancel_at_period_end", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, subscription_expected());
    let requests = mock.requests();
    assert_get(&requests[0], path, Vec::new());
    assert_post(
        &requests[1],
        path,
        "metadata[m]=1&cancel_at_period_end=true&items[0][id]=si_1&items[0][price]=price_2&items[0][quantity]=3",
    );

    run_delete(
        "stripe_cancel_subscription",
        args(&[
            ("subscription_id", json!("sub_1")),
            ("at_period_end", json!(false)),
        ]),
        "/v1/subscriptions/sub_1",
        subscription_api(),
        subscription_expected(),
    )
    .await;

    run_post(
        "stripe_cancel_subscription",
        args(&[
            ("subscription_id", json!("sub_1")),
            ("at_period_end", json!(true)),
        ]),
        "/v1/subscriptions/sub_1",
        "cancel_at_period_end=true",
        subscription_api(),
        subscription_expected(),
    )
    .await;
}

#[tokio::test]
async fn stripe_payment_intent_success_cases() {
    run_post(
        "stripe_create_payment_intent",
        args(&[
            ("amount", json!(2000)),
            ("currency", json!("usd")),
            ("customer_id", json!("cus_1")),
            ("description", json!("Order #123")),
            ("payment_method_types", json!(["card", "link"])),
            ("metadata", json!({"order": "123"})),
            ("receipt_email", json!("r@example.com")),
        ]),
        "/v1/payment_intents",
        "amount=2000&currency=usd&payment_method_types[0]=card&payment_method_types[1]=link&customer=cus_1&description=Order+%23123&metadata[order]=123&receipt_email=r%40example.com",
        payment_intent(),
        payment_intent(),
    )
    .await;

    run_get(
        "stripe_get_payment_intent",
        args(&[("payment_intent_id", json!("pi_1"))]),
        "/v1/payment_intents/pi_1",
        Vec::new(),
        payment_intent(),
        payment_intent(),
    )
    .await;

    run_post(
        "stripe_confirm_payment_intent",
        args(&[
            ("payment_intent_id", json!("pi_1")),
            ("payment_method", json!("pm_1")),
        ]),
        "/v1/payment_intents/pi_1/confirm",
        "payment_method=pm_1",
        payment_intent(),
        payment_intent(),
    )
    .await;

    run_post(
        "stripe_cancel_payment_intent",
        args(&[("payment_intent_id", json!("pi_1"))]),
        "/v1/payment_intents/pi_1/cancel",
        "",
        payment_intent(),
        payment_intent(),
    )
    .await;

    run_get(
        "stripe_list_payment_intents",
        args(&[
            ("customer_id", json!("cus_1")),
            ("limit", json!(10)),
            ("starting_after", json!("pi_0")),
        ]),
        "/v1/payment_intents",
        pairs(&[
            ("limit", "10"),
            ("customer", "cus_1"),
            ("starting_after", "pi_0"),
        ]),
        list_response(json!([payment_intent()])),
        json!({"has_more": false, "payment_intents": [payment_intent()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_charge_success_cases() {
    run_get(
        "stripe_list_charges",
        args(&[
            ("customer_id", json!("cus_1")),
            ("payment_intent_id", json!("pi_1")),
            ("limit", json!(250)),
            ("starting_after", json!("ch_0")),
        ]),
        "/v1/charges",
        pairs(&[
            ("limit", "100"),
            ("customer", "cus_1"),
            ("payment_intent", "pi_1"),
            ("starting_after", "ch_0"),
        ]),
        list_response(json!([charge()])),
        json!({"has_more": false, "charges": [charge()]}),
    )
    .await;

    run_get(
        "stripe_get_charge",
        args(&[("charge_id", json!("ch_1"))]),
        "/v1/charges/ch_1",
        Vec::new(),
        charge(),
        charge(),
    )
    .await;

    run_post(
        "stripe_capture_charge",
        args(&[("charge_id", json!("ch_1")), ("amount", json!(500))]),
        "/v1/charges/ch_1/capture",
        "amount=500",
        charge(),
        charge(),
    )
    .await;
}

#[tokio::test]
async fn stripe_refund_success_cases() {
    run_post(
        "stripe_create_refund",
        args(&[
            ("charge_id", json!("ch_1")),
            ("amount", json!(1000)),
            ("reason", json!("customer_request")),
            ("metadata", json!({"m": "1"})),
        ]),
        "/v1/refunds",
        "charge=ch_1&amount=1000&reason=customer_request&metadata[m]=1",
        refund(),
        refund(),
    )
    .await;

    run_get(
        "stripe_get_refund",
        args(&[("refund_id", json!("re_1"))]),
        "/v1/refunds/re_1",
        Vec::new(),
        refund(),
        refund(),
    )
    .await;

    run_get(
        "stripe_list_refunds",
        args(&[
            ("charge_id", json!("ch_1")),
            ("payment_intent_id", json!("pi_1")),
            ("limit", json!(10)),
            ("starting_after", json!("re_0")),
        ]),
        "/v1/refunds",
        pairs(&[
            ("limit", "10"),
            ("charge", "ch_1"),
            ("payment_intent", "pi_1"),
            ("starting_after", "re_0"),
        ]),
        list_response(json!([refund()])),
        json!({"has_more": false, "refunds": [refund()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_invoice_success_cases() {
    run_get(
        "stripe_list_invoices",
        args(&[
            ("customer_id", json!("cus_1")),
            ("status", json!("open")),
            ("subscription_id", json!("sub_1")),
            ("limit", json!(10)),
            ("starting_after", json!("in_0")),
        ]),
        "/v1/invoices",
        pairs(&[
            ("limit", "10"),
            ("customer", "cus_1"),
            ("status", "open"),
            ("subscription", "sub_1"),
            ("starting_after", "in_0"),
        ]),
        list_response(json!([invoice()])),
        json!({"has_more": false, "invoices": [invoice()]}),
    )
    .await;

    run_get(
        "stripe_get_invoice",
        args(&[("invoice_id", json!("in_1"))]),
        "/v1/invoices/in_1",
        Vec::new(),
        invoice(),
        invoice(),
    )
    .await;

    run_post(
        "stripe_create_invoice",
        args(&[
            ("customer_id", json!("cus_1")),
            ("description", json!("March")),
            ("auto_advance", json!(false)),
            ("collection_method", json!("send_invoice")),
            ("days_until_due", json!(30)),
            ("metadata", json!({"m": "1"})),
        ]),
        "/v1/invoices",
        "customer=cus_1&auto_advance=false&collection_method=send_invoice&description=March&days_until_due=30&metadata[m]=1",
        invoice(),
        invoice(),
    )
    .await;

    run_post(
        "stripe_finalize_invoice",
        args(&[("invoice_id", json!("in_1"))]),
        "/v1/invoices/in_1/finalize",
        "",
        invoice(),
        invoice(),
    )
    .await;

    run_post(
        "stripe_pay_invoice",
        args(&[("invoice_id", json!("in_1"))]),
        "/v1/invoices/in_1/pay",
        "",
        invoice(),
        invoice(),
    )
    .await;

    run_post(
        "stripe_void_invoice",
        args(&[("invoice_id", json!("in_1"))]),
        "/v1/invoices/in_1/void",
        "",
        invoice(),
        invoice(),
    )
    .await;
}

#[tokio::test]
async fn stripe_invoice_item_success_cases() {
    run_post(
        "stripe_create_invoice_item",
        args(&[
            ("customer_id", json!("cus_1")),
            ("amount", json!(-500)),
            ("currency", json!("usd")),
            ("description", json!("Credit")),
            ("invoice_id", json!("in_1")),
            ("metadata", json!({"m": "1"})),
        ]),
        "/v1/invoiceitems",
        "customer=cus_1&amount=-500&currency=usd&description=Credit&invoice=in_1&metadata[m]=1",
        invoice_item(),
        invoice_item(),
    )
    .await;

    run_get(
        "stripe_list_invoice_items",
        args(&[
            ("customer_id", json!("cus_1")),
            ("invoice_id", json!("in_1")),
            ("limit", json!(10)),
            ("starting_after", json!("ii_0")),
        ]),
        "/v1/invoiceitems",
        pairs(&[
            ("limit", "10"),
            ("customer", "cus_1"),
            ("invoice", "in_1"),
            ("starting_after", "ii_0"),
        ]),
        list_response(json!([invoice_item()])),
        json!({"has_more": false, "invoice_items": [invoice_item()]}),
    )
    .await;

    run_delete(
        "stripe_delete_invoice_item",
        args(&[("invoice_item_id", json!("ii_1"))]),
        "/v1/invoiceitems/ii_1",
        json!({"id": "ii_1", "deleted": true}),
        json!({"id": "ii_1", "deleted": true}),
    )
    .await;
}

#[tokio::test]
async fn stripe_product_success_cases() {
    run_post(
        "stripe_create_product",
        args(&[
            ("name", json!("Premium Plan")),
            ("description", json!("Full access")),
            ("active", json!(true)),
            ("metadata", json!({"tier": "premium"})),
        ]),
        "/v1/products",
        "name=Premium+Plan&active=true&description=Full+access&metadata[tier]=premium",
        product(),
        product(),
    )
    .await;

    run_get(
        "stripe_get_product",
        args(&[("product_id", json!("prod_1"))]),
        "/v1/products/prod_1",
        Vec::new(),
        product(),
        product(),
    )
    .await;

    run_get(
        "stripe_list_products",
        args(&[
            ("active", json!(true)),
            ("limit", json!(10)),
            ("starting_after", json!("prod_0")),
        ]),
        "/v1/products",
        pairs(&[
            ("limit", "10"),
            ("active", "true"),
            ("starting_after", "prod_0"),
        ]),
        list_response(json!([product()])),
        json!({"has_more": false, "products": [product()]}),
    )
    .await;

    run_post(
        "stripe_update_product",
        args(&[
            ("product_id", json!("prod_1")),
            ("name", json!("Premium Plan v2")),
            ("description", json!("Full access+")),
            ("active", json!(false)),
            ("metadata", json!({"tier": "legacy"})),
        ]),
        "/v1/products/prod_1",
        "name=Premium+Plan+v2&description=Full+access%2B&active=false&metadata[tier]=legacy",
        product(),
        product(),
    )
    .await;
}

#[tokio::test]
async fn stripe_price_success_cases() {
    run_post(
        "stripe_create_price",
        args(&[
            ("unit_amount", json!(999)),
            ("currency", json!("usd")),
            ("product_id", json!("prod_1")),
            ("recurring_interval", json!("month")),
            ("recurring_interval_count", json!(2)),
            ("nickname", json!("Basic")),
            ("metadata", json!({"tier": "basic"})),
        ]),
        "/v1/prices",
        "unit_amount=999&currency=usd&product=prod_1&recurring[interval]=month&recurring[interval_count]=2&nickname=Basic&metadata[tier]=basic",
        price(),
        price(),
    )
    .await;

    run_get(
        "stripe_get_price",
        args(&[("price_id", json!("price_1"))]),
        "/v1/prices/price_1",
        Vec::new(),
        price(),
        price(),
    )
    .await;

    run_get(
        "stripe_list_prices",
        args(&[
            ("product_id", json!("prod_1")),
            ("active", json!(false)),
            ("limit", json!(10)),
            ("starting_after", json!("price_0")),
        ]),
        "/v1/prices",
        pairs(&[
            ("limit", "10"),
            ("product", "prod_1"),
            ("active", "false"),
            ("starting_after", "price_0"),
        ]),
        list_response(json!([price()])),
        json!({"has_more": false, "prices": [price()]}),
    )
    .await;

    run_post(
        "stripe_update_price",
        args(&[
            ("price_id", json!("price_1")),
            ("active", json!(false)),
            ("nickname", json!("Legacy")),
            ("metadata", json!({"tier": "legacy"})),
        ]),
        "/v1/prices/price_1",
        "active=false&nickname=Legacy&metadata[tier]=legacy",
        price(),
        price(),
    )
    .await;
}

#[tokio::test]
async fn stripe_payment_link_success_cases() {
    run_post(
        "stripe_create_payment_link",
        args(&[
            ("price_id", json!("price_1")),
            ("quantity", json!(2)),
            ("metadata", json!({"m": "1"})),
        ]),
        "/v1/payment_links",
        "line_items[0][price]=price_1&line_items[0][quantity]=2&metadata[m]=1",
        payment_link_api(),
        payment_link_expected(),
    )
    .await;

    run_get(
        "stripe_get_payment_link",
        args(&[("payment_link_id", json!("plink_1"))]),
        "/v1/payment_links/plink_1",
        Vec::new(),
        payment_link_api(),
        payment_link_expected(),
    )
    .await;

    run_get(
        "stripe_list_payment_links",
        args(&[
            ("active", json!(true)),
            ("limit", json!(10)),
            ("starting_after", json!("plink_0")),
        ]),
        "/v1/payment_links",
        pairs(&[
            ("limit", "10"),
            ("active", "true"),
            ("starting_after", "plink_0"),
        ]),
        list_response(json!([payment_link_api()])),
        json!({"has_more": false, "payment_links": [payment_link_expected()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_coupon_success_cases() {
    run_post(
        "stripe_create_coupon",
        args(&[
            ("percent_off", json!(25.0)),
            ("duration", json!("once")),
            ("name", json!("WELCOME25")),
            ("metadata", json!({"campaign": "fall"})),
        ]),
        "/v1/coupons",
        "duration=once&percent_off=25.0&name=WELCOME25&metadata[campaign]=fall",
        coupon(),
        coupon(),
    )
    .await;

    run_get(
        "stripe_list_coupons",
        args(&[("limit", json!(10)), ("starting_after", json!("coupon_0"))]),
        "/v1/coupons",
        pairs(&[("limit", "10"), ("starting_after", "coupon_0")]),
        list_response(json!([coupon()])),
        json!({"has_more": false, "coupons": [coupon()]}),
    )
    .await;

    run_delete(
        "stripe_delete_coupon",
        args(&[("coupon_id", json!("WELCOME25"))]),
        "/v1/coupons/WELCOME25",
        json!({"id": "WELCOME25", "deleted": true}),
        json!({"id": "WELCOME25", "deleted": true}),
    )
    .await;
}

#[tokio::test]
async fn stripe_balance_success_cases() {
    run_get(
        "stripe_get_balance",
        Map::new(),
        "/v1/balance",
        Vec::new(),
        balance(),
        balance(),
    )
    .await;

    run_get(
        "stripe_list_balance_transactions",
        args(&[
            ("type_filter", json!("charge")),
            ("limit", json!(20)),
            ("starting_after", json!("txn_0")),
        ]),
        "/v1/balance_transactions",
        pairs(&[
            ("limit", "20"),
            ("type", "charge"),
            ("starting_after", "txn_0"),
        ]),
        list_response(json!([balance_transaction()])),
        json!({"has_more": false, "transactions": [balance_transaction()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_webhook_endpoint_success_case() {
    run_get(
        "stripe_list_webhook_endpoints",
        args(&[("limit", json!(10)), ("starting_after", json!("we_0"))]),
        "/v1/webhook_endpoints",
        pairs(&[("limit", "10"), ("starting_after", "we_0")]),
        list_response(json!([webhook_endpoint()])),
        json!({"has_more": false, "webhook_endpoints": [webhook_endpoint()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_payment_method_success_cases() {
    run_get(
        "stripe_list_payment_methods",
        args(&[
            ("customer_id", json!("cus_1")),
            ("type_filter", json!("card")),
            ("limit", json!(10)),
            ("starting_after", json!("pm_0")),
        ]),
        "/v1/payment_methods",
        pairs(&[
            ("customer", "cus_1"),
            ("type", "card"),
            ("limit", "10"),
            ("starting_after", "pm_0"),
        ]),
        list_response(json!([payment_method()])),
        json!({"has_more": false, "payment_methods": [payment_method()]}),
    )
    .await;

    run_get(
        "stripe_get_payment_method",
        args(&[("payment_method_id", json!("pm_1"))]),
        "/v1/payment_methods/pm_1",
        Vec::new(),
        payment_method(),
        payment_method(),
    )
    .await;

    run_post(
        "stripe_detach_payment_method",
        args(&[("payment_method_id", json!("pm_1"))]),
        "/v1/payment_methods/pm_1/detach",
        "",
        payment_method(),
        payment_method(),
    )
    .await;
}

#[tokio::test]
async fn stripe_dispute_and_event_success_cases() {
    run_get(
        "stripe_list_disputes",
        args(&[("limit", json!(10)), ("starting_after", json!("dp_0"))]),
        "/v1/disputes",
        pairs(&[("limit", "10"), ("starting_after", "dp_0")]),
        list_response(json!([dispute_api()])),
        json!({"has_more": false, "disputes": [dispute_expected()]}),
    )
    .await;

    run_get(
        "stripe_list_events",
        args(&[
            ("type_filter", json!("charge.succeeded")),
            ("limit", json!(5)),
            ("starting_after", json!("evt_0")),
        ]),
        "/v1/events",
        pairs(&[
            ("limit", "5"),
            ("type", "charge.succeeded"),
            ("starting_after", "evt_0"),
        ]),
        list_response(json!([event_api()])),
        json!({"has_more": false, "events": [event_expected()]}),
    )
    .await;
}

#[tokio::test]
async fn stripe_checkout_session_success_case() {
    run_post(
        "stripe_create_checkout_session",
        args(&[
            (
                "line_items_json",
                json!(r#"[{"price":"price_1","quantity":2}]"#),
            ),
            ("mode", json!("payment")),
            ("success_url", json!("https://example.com/thanks")),
            ("cancel_url", json!("https://example.com/cancel")),
            ("customer_id", json!("cus_1")),
            ("metadata", json!({"plan": "pro"})),
        ]),
        "/v1/checkout/sessions",
        "line_items[0][price]=price_1&line_items[0][quantity]=2&mode=payment&success_url=https%3A%2F%2Fexample.com%2Fthanks&cancel_url=https%3A%2F%2Fexample.com%2Fcancel&customer=cus_1&metadata[plan]=pro",
        checkout_session(),
        checkout_session(),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Error paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stripe_requires_credentials_without_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_key_context(mock.clone());
    assert_eq!(
        tool("stripe_get_balance").call(Map::new(), &ctx).await,
        json!({
            "error": "Stripe credentials not configured",
            "help": "Set STRIPE_API_KEY environment variable. Get your credentials at https://dashboard.stripe.com/apikeys",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn stripe_http_status_errors_return_the_api_message() {
    for (status, message) in [
        (401, "Invalid API Key provided."),
        (402, "Your card was declined."),
        (404, "No such customer: 'cus_1'"),
        (429, "Too many requests. Please retry later."),
    ] {
        let body = json!({
            "error": {
                "message": message,
                "type": "invalid_request_error",
                "code": null,
            }
        })
        .to_string();
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &target("/v1/customers/cus_1"),
            status,
            body,
        ));
        let ctx = context(mock.clone());
        assert_eq!(
            tool("stripe_get_customer")
                .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
                .await,
            json!({"error": message}),
            "status {status}"
        );
        assert_eq!(mock.requests().len(), 1);
    }
}

#[tokio::test]
async fn stripe_error_message_is_prefixed_by_request_id() {
    let body = json!({"error": {"message": "Invalid API Key provided."}}).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        &target("/v1/customers/cus_1"),
        401,
        vec![("request-id".to_string(), "req_123".to_string())],
        body,
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_get_customer")
            .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
            .await,
        json!({"error": "Request req_123: Invalid API Key provided."})
    );
}

#[tokio::test]
async fn stripe_invalid_json_responses_are_reported() {
    // Success status with a non-JSON body.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target("/v1/customers/cus_1"),
        200,
        "plain text",
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_get_customer")
            .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
            .await,
        json!({
            "error": "Invalid response body from API: plain text (HTTP response code was 200)",
        })
    );

    // Error status whose body is not a JSON object with `error`.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target("/v1/customers/cus_1"),
        500,
        "oops",
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_get_customer")
            .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
            .await,
        json!({
            "error": "Invalid response body from API: oops (HTTP response code was 500)",
        })
    );
}

#[tokio::test]
async fn stripe_timeout_and_network_errors_surface_and_redact_secrets() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &target("/v1/customers/cus_1")),
    );
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_get_customer")
            .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
            .await,
        json!({"error": "Stripe request failed: timeout"})
    );

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &target("/v1/customers/cus_1"),
        &format!("request failed with key {KEY}"),
    ));
    let ctx = context(mock.clone());
    let value = tool("stripe_get_customer")
        .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
        .await;
    let error = value["error"].as_str().expect("error");
    assert!(!error.contains(KEY), "leaked key: {error}");
    assert!(error.contains("[REDACTED]"), "{error}");
}

#[tokio::test]
async fn stripe_empty_collection_results() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target("/v1/customers"),
        200,
        list_response(json!([])).to_string(),
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_get_customer_by_email")
            .call(args(&[("email", json!("alice@example.com"))]), &ctx)
            .await,
        json!({"error": "No customer found with email: alice@example.com"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target("/v1/subscriptions"),
        200,
        list_response(json!([])).to_string(),
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_get_subscription_status")
            .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
            .await,
        json!({
            "customer_id": "cus_1",
            "status": "no_subscription",
            "subscriptions": [],
        })
    );
}

#[tokio::test]
async fn stripe_update_subscription_without_items_errors() {
    let mut subscription = subscription_api();
    subscription["items"]["data"] = json!([]);
    let path = "/v1/subscriptions/sub_1";
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target(path),
        200,
        subscription.to_string(),
    ));
    let ctx = context(mock.clone());
    assert_eq!(
        tool("stripe_update_subscription")
            .call(
                args(&[("subscription_id", json!("sub_1")), ("quantity", json!(2)),]),
                &ctx,
            )
            .await,
        json!({"error": "Subscription has no items to update"})
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "only the retrieve is attempted");
    assert_get(&requests[0], path, Vec::new());
}

#[tokio::test]
async fn stripe_validation_errors_do_not_call_the_api() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let cases: Vec<(&str, Map<String, Value>, &str)> = vec![
        (
            "stripe_get_customer",
            args(&[("customer_id", json!("bad"))]),
            "Invalid customer_id. Must start with: cus_",
        ),
        (
            "stripe_get_customer_by_email",
            args(&[("email", json!("bad"))]),
            "Invalid email address",
        ),
        (
            "stripe_create_payment_intent",
            args(&[("amount", json!(0)), ("currency", json!("usd"))]),
            "Amount must be positive",
        ),
        (
            "stripe_create_payment_intent",
            args(&[("amount", json!(100)), ("currency", json!("us"))]),
            "Currency must be a 3-letter ISO code (e.g., usd, inr)",
        ),
        (
            "stripe_create_subscription",
            args(&[
                ("customer_id", json!("cus_1")),
                ("price_id", json!("price_1")),
                ("quantity", json!(0)),
            ]),
            "Quantity must be at least 1",
        ),
        (
            "stripe_capture_charge",
            args(&[("charge_id", json!("ch_1")), ("amount", json!(0))]),
            "Amount must be positive",
        ),
        (
            "stripe_create_refund",
            args(&[]),
            "Either charge_id or payment_intent_id is required",
        ),
        (
            "stripe_create_refund",
            args(&[("charge_id", json!("ch_1")), ("amount", json!(0))]),
            "Refund amount must be positive",
        ),
        (
            "stripe_create_invoice_item",
            args(&[
                ("customer_id", json!("cus_1")),
                ("amount", json!(0)),
                ("currency", json!("usd")),
            ]),
            "Amount must be non-zero",
        ),
        (
            "stripe_create_invoice_item",
            args(&[
                ("customer_id", json!("cus_1")),
                ("amount", json!(100)),
                ("currency", json!("us")),
            ]),
            "Currency must be a 3-letter ISO code (e.g., usd)",
        ),
        (
            "stripe_create_product",
            args(&[("name", json!(""))]),
            "Product name is required",
        ),
        (
            "stripe_create_price",
            args(&[
                ("unit_amount", json!(0)),
                ("currency", json!("usd")),
                ("product_id", json!("prod_1")),
            ]),
            "unit_amount must be positive",
        ),
        (
            "stripe_create_price",
            args(&[
                ("unit_amount", json!(100)),
                ("currency", json!("us")),
                ("product_id", json!("prod_1")),
            ]),
            "Currency must be a 3-letter ISO code (e.g., usd)",
        ),
        (
            "stripe_create_price",
            args(&[
                ("unit_amount", json!(100)),
                ("currency", json!("usd")),
                ("product_id", json!("bad")),
            ]),
            "Invalid product_id. Must start with: prod_",
        ),
        (
            "stripe_create_payment_link",
            args(&[("price_id", json!("price_1")), ("quantity", json!(0))]),
            "Quantity must be at least 1",
        ),
        (
            "stripe_create_coupon",
            args(&[]),
            "Either percent_off or amount_off is required",
        ),
        (
            "stripe_create_coupon",
            args(&[("percent_off", json!(10.0)), ("amount_off", json!(100))]),
            "Only one of percent_off or amount_off can be specified",
        ),
        (
            "stripe_create_coupon",
            args(&[("amount_off", json!(100))]),
            "currency is required when using amount_off",
        ),
        (
            "stripe_create_coupon",
            args(&[("percent_off", json!(10.0)), ("duration", json!("bogus"))]),
            "duration must be one of: once, repeating, forever",
        ),
        (
            "stripe_create_coupon",
            args(&[
                ("percent_off", json!(10.0)),
                ("duration", json!("repeating")),
            ]),
            "duration_in_months is required when duration is repeating",
        ),
        (
            "stripe_delete_coupon",
            args(&[("coupon_id", json!(""))]),
            "coupon_id is required",
        ),
        (
            "stripe_create_checkout_session",
            args(&[("line_items_json", json!(""))]),
            "line_items_json is required",
        ),
        (
            "stripe_create_checkout_session",
            args(&[("line_items_json", json!("not-json"))]),
            "line_items_json must be valid JSON",
        ),
        (
            "stripe_create_checkout_session",
            args(&[("line_items_json", json!("[]"))]),
            "line_items_json must be a non-empty JSON array",
        ),
        (
            "stripe_create_checkout_session",
            args(&[
                ("line_items_json", json!(r#"[{"price":"price_1"}]"#)),
                ("mode", json!("bogus")),
            ]),
            "mode must be one of: payment, subscription, setup",
        ),
        (
            "stripe_create_checkout_session",
            args(&[
                ("line_items_json", json!(r#"[{"price":"price_1"}]"#)),
                ("mode", json!("payment")),
                ("customer_id", json!("bad")),
            ]),
            "Invalid customer_id. Must start with: cus_",
        ),
        (
            "stripe_update_subscription",
            args(&[("subscription_id", json!("bad"))]),
            "Invalid subscription_id. Must start with: sub_",
        ),
    ];

    for (name, arguments, message) in cases {
        assert_eq!(
            tool(name).call(arguments, &ctx).await,
            json!({"error": message}),
            "{name}"
        );
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn empty_error_message_uses_the_library_placeholder() {
    // Parity: stripe-python renders `<empty message>` and keeps the request id
    // prefix when the error envelope has no message.
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        &target("/v1/customers/cus_1"),
        500,
        vec![("request-id".to_string(), "req_abc".to_string())],
        json!({"error": {}}).to_string(),
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("stripe_get_customer")
            .call(args(&[("customer_id", json!("cus_1"))]), &ctx)
            .await,
        json!({"error": "Request req_abc: <empty message>"})
    );
}
