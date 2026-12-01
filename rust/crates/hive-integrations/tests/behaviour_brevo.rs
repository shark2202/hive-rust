//! Behaviour parity for the Brevo module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers, body order and timeout, and an error
//! path (credential guard, argument guards, status table, timeouts and API-key
//! redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::brevo::{self, API_BASE};

const TOKEN: &str = "brevo-key";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    brevo::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("brevo", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("brevo", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(path: &str) -> String {
    format!("{API_BASE}/{path}")
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("api-key".to_string(), TOKEN.to_string()),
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
                "array" => json!([]),
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[test]
fn every_action_requires_credentials() {
    for registered in brevo::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Brevo credentials not configured",
                "help": "Set BREVO_API_KEY environment variable or configure via credential store. Get your API key at https://app.brevo.com/settings/keys/api",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn send_email_success_orders_the_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("smtp/email"),
        201,
        json!({"messageId": "m1"}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("brevo_send_email")
        .call(
            args(&[
                ("to_email", json!("to@example.com")),
                ("to_name", json!("To")),
                ("subject", json!("Hi")),
                ("html_content", json!("<p>Hi</p>")),
                ("from_email", json!("from@example.com")),
                ("from_name", json!("From")),
                ("text_content", json!("Hi")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "message_id": "m1"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("smtp/email"),
        query(&[]),
        Some(json!({
            "sender": {"email": "from@example.com", "name": "From"},
            "to": [{"email": "to@example.com", "name": "To"}],
            "subject": "Hi",
            "htmlContent": "<p>Hi</p>",
            "textContent": "Hi",
        })),
    );
}

#[tokio::test]
async fn send_sms_success_orders_the_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("transactionalSMS/sms"),
        201,
        json!({"reference": "r1", "remainingCredits": 5}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("brevo_send_sms")
        .call(
            args(&[
                ("to", json!("+15551234")),
                ("content", json!("hi")),
                ("sender", json!("Hive")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "reference": "r1", "remaining_credits": 5})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("transactionalSMS/sms"),
        query(&[]),
        Some(json!({"sender": "Hive", "recipient": "+15551234", "content": "hi"})),
    );
}

#[tokio::test]
async fn create_contact_success_parses_list_ids() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("contacts"),
        201,
        json!({"id": 7}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("brevo_create_contact")
        .call(
            args(&[
                ("email", json!("a@example.com")),
                ("first_name", json!("Ada")),
                ("last_name", json!("Lovelace")),
                ("phone", json!("+1555")),
                ("list_ids", json!("2, 5,8")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "id": 7, "email": "a@example.com"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("contacts"),
        query(&[]),
        Some(json!({
            "email": "a@example.com",
            "attributes": {"FIRSTNAME": "Ada", "LASTNAME": "Lovelace", "SMS": "+1555"},
            "listIds": [2, 5, 8],
        })),
    );
}

#[tokio::test]
async fn get_contact_success_projects_attributes() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("contacts/a@example.com"),
            200,
            json!({
                "id": 1,
                "email": "a@example.com",
                "attributes": {"FIRSTNAME": "Ada", "LASTNAME": "Lovelace", "SMS": "+1555"},
                "listIds": [2],
                "emailBlacklisted": false,
                "smsBlacklisted": true,
                "createdAt": "c",
                "modifiedAt": "m",
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("brevo_get_contact")
        .call(args(&[("email", json!("a@example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "id": 1,
            "email": "a@example.com",
            "first_name": "Ada",
            "last_name": "Lovelace",
            "phone": "+1555",
            "list_ids": [2],
            "email_blacklisted": false,
            "sms_blacklisted": true,
            "created_at": "c",
            "modified_at": "m",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("contacts/a@example.com"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn update_contact_success_handles_204() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("contacts/a@example.com"),
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("brevo_update_contact")
        .call(
            args(&[
                ("email", json!("a@example.com")),
                ("first_name", json!("Ada")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "email": "a@example.com"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &url("contacts/a@example.com"),
        query(&[]),
        Some(json!({"attributes": {"FIRSTNAME": "Ada"}})),
    );
}

#[tokio::test]
async fn list_contacts_success_clamps_and_projects() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("contacts"),
            200,
            json!({
                "count": 10,
                "contacts": [{
                    "id": 1,
                    "email": "a@example.com",
                    "attributes": {"FIRSTNAME": "Ada", "LASTNAME": "Lovelace"},
                    "listIds": [2],
                    "emailBlacklisted": false,
                    "modifiedAt": "m",
                }],
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("brevo_list_contacts")
        .call(
            args(&[
                ("limit", json!(5000)),
                ("offset", json!(5)),
                ("modified_since", json!("2024-01-01")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "total": 10,
            "contacts": [{
                "id": 1,
                "email": "a@example.com",
                "first_name": "Ada",
                "last_name": "Lovelace",
                "list_ids": [2],
                "email_blacklisted": false,
                "modified_at": "m",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("contacts"),
        query(&[
            ("limit", "1000"),
            ("offset", "5"),
            ("modifiedSince", "2024-01-01"),
        ]),
        None,
    );
}

#[tokio::test]
async fn delete_contact_success_handles_204() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &url("contacts/a@example.com"),
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("brevo_delete_contact")
        .call(args(&[("email", json!("a@example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"success": true, "email": "a@example.com", "status": "deleted"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &url("contacts/a@example.com"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_email_campaigns_success_projects() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("emailCampaigns"),
            200,
            json!({
                "count": 1,
                "campaigns": [{
                    "id": 3,
                    "name": "Launch",
                    "subject": "Hello",
                    "status": "sent",
                    "type": "classic",
                    "createdAt": "c",
                    "scheduledAt": "s",
                    "statistics": {"globalStats": {"sent": 5}},
                }],
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("brevo_list_email_campaigns")
        .call(
            args(&[("status", json!("sent")), ("limit", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "total": 1,
            "campaigns": [{
                "id": 3,
                "name": "Launch",
                "subject": "Hello",
                "status": "sent",
                "type": "classic",
                "created_at": "c",
                "scheduled_at": "s",
                "statistics": {"sent": 5},
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("emailCampaigns"),
        query(&[("limit", "1"), ("offset", "0"), ("status", "sent")]),
        None,
    );
}

#[tokio::test]
async fn get_email_stats_success_projects() {
    let mock = Arc::new(
        MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("smtp/emails/m1"),
            200,
            json!({
                "messageId": "m1",
                "email": "a@example.com",
                "subject": "Hi",
                "date": "2024-01-01",
                "events": [{"event": "delivered"}],
            })
            .to_string(),
        ),
    );
    let ctx = context(mock.clone());

    let value = tool("brevo_get_email_stats")
        .call(args(&[("message_id", json!("m1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "message_id": "m1",
            "email": "a@example.com",
            "subject": "Hi",
            "date": "2024-01-01",
            "events": [{"event": "delivered"}],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("smtp/emails/m1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(method: HttpMethod, endpoint: &str, status: u16, body: &str) -> Value {
        let mock =
            Arc::new(MockHttpClient::new().with_response_for(method, &url(endpoint), status, body));
        let ctx = context(mock);
        match (method, endpoint) {
            (HttpMethod::Get, "contacts") => {
                tool("brevo_list_contacts").call(args(&[]), &ctx).await
            }
            (HttpMethod::Post, "contacts") => {
                tool("brevo_create_contact")
                    .call(args(&[("email", json!("a@example.com"))]), &ctx)
                    .await
            }
            _ => {
                tool("brevo_get_contact")
                    .call(args(&[("email", json!("a@example.com"))]), &ctx)
                    .await
            }
        }
    }

    assert_eq!(
        call(HttpMethod::Get, "contacts", 401, "{}").await,
        json!({"error": "Invalid Brevo API key"})
    );
    assert_eq!(
        call(HttpMethod::Get, "contacts", 403, "{}").await,
        json!({"error": "Access forbidden - check API key permissions"})
    );
    assert_eq!(
        call(HttpMethod::Get, "contacts", 404, "{}").await,
        json!({"error": "Resource not found"})
    );
    assert_eq!(
        call(HttpMethod::Get, "contacts", 429, "{}").await,
        json!({"error": "Rate limit exceeded. Try again later."})
    );
    assert_eq!(
        call(HttpMethod::Get, "contacts", 500, "boom").await,
        json!({"error": "HTTP error 500: boom"})
    );
    // An empty 200 body is reported as success.
    assert_eq!(
        call(HttpMethod::Get, "contacts", 200, "").await,
        json!({"count": 0, "total": 0, "contacts": []})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let email_args = [
        ("to_email", json!("bad")),
        ("to_name", json!("To")),
        ("subject", json!("Hi")),
        ("html_content", json!("<p>Hi</p>")),
        ("from_email", json!("from@example.com")),
        ("from_name", json!("From")),
    ];
    assert_eq!(
        tool("brevo_send_email").call(args(&email_args), &ctx).await,
        json!({"error": "Invalid recipient email address"})
    );
    let mut subject_args = email_args.to_vec();
    subject_args[0] = ("to_email", json!("to@example.com"));
    subject_args[2] = ("subject", json!(""));
    assert_eq!(
        tool("brevo_send_email")
            .call(args(&subject_args), &ctx)
            .await,
        json!({"error": "Email subject cannot be empty"})
    );
    let mut content_args = subject_args.clone();
    content_args[2] = ("subject", json!("Hi"));
    content_args[3] = ("html_content", json!(""));
    assert_eq!(
        tool("brevo_send_email")
            .call(args(&content_args), &ctx)
            .await,
        json!({"error": "Email content cannot be empty"})
    );
    assert_eq!(
        tool("brevo_send_sms")
            .call(
                args(&[
                    ("to", json!("1555")),
                    ("content", json!("hi")),
                    ("sender", json!("Hive")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "Phone number must be in international format starting with '+'"})
    );
    assert_eq!(
        tool("brevo_send_sms")
            .call(
                args(&[
                    ("to", json!("+1555")),
                    ("content", json!("")),
                    ("sender", json!("Hive")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "SMS content cannot be empty"})
    );
    assert_eq!(
        tool("brevo_send_sms")
            .call(
                args(&[
                    ("to", json!("+1555")),
                    ("content", json!("x".repeat(641))),
                    ("sender", json!("Hive")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "SMS content too long (max 640 characters)"})
    );
    for name in [
        "brevo_create_contact",
        "brevo_get_contact",
        "brevo_update_contact",
        "brevo_delete_contact",
    ] {
        assert_eq!(
            tool(name)
                .call(args(&[("email", json!("bad"))]), &ctx)
                .await,
            json!({"error": "Invalid email address"}),
            "email guard for {name}"
        );
    }
    assert_eq!(
        tool("brevo_create_contact")
            .call(
                args(&[
                    ("email", json!("a@example.com")),
                    ("list_ids", json!("2,x")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "list_ids must be comma-separated integers (e.g. '2,5,8')"})
    );
    assert_eq!(
        tool("brevo_get_email_stats")
            .call(args(&[("message_id", json!(""))]), &ctx)
            .await,
        json!({"error": "message_id cannot be empty"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_key() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("contacts")));
    let ctx = context(mock);
    assert_eq!(
        tool("brevo_list_contacts").call(args(&[]), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("contacts"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("brevo_list_contacts").call(args(&[]), &ctx).await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
