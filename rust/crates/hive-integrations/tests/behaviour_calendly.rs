//! Behaviour parity for the Calendly module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers, body and timeout, and an error path
//! (credential guard, argument guards, HTTP status table, timeouts and PAT
//! redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::calendly::{self, API_BASE};

const TOKEN: &str = "calendly-pat";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    calendly::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("calendly_pat", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("calendly_pat", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(path: &str) -> String {
    format!("{API_BASE}{path}")
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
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
    for registered in calendly::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "CALENDLY_PAT is required",
                "help": "Set CALENDLY_PAT environment variable",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn get_current_user_success_projects() {
    let response = json!({
        "resource": {
            "uri": "https://api.calendly.com/users/u1",
            "name": "Ada",
            "email": "ada@example.com",
            "scheduling_url": "https://calendly.com/ada",
            "timezone": "UTC",
            "current_organization": "https://api.calendly.com/organizations/o1",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/users/me"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_get_current_user")
        .call(args(&[]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "uri": "https://api.calendly.com/users/u1",
            "name": "Ada",
            "email": "ada@example.com",
            "scheduling_url": "https://calendly.com/ada",
            "timezone": "UTC",
            "organization": "https://api.calendly.com/organizations/o1",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/users/me"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_event_types_success_projects() {
    let response = json!({
        "collection": [{
            "uri": "https://api.calendly.com/event_types/e1",
            "name": "Intro",
            "slug": "intro",
            "active": true,
            "duration": 30,
            "kind": "solo",
            "scheduling_url": "https://calendly.com/ada/intro",
            "description_plain": "D",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/event_types"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_list_event_types")
        .call(
            args(&[
                ("user_uri", json!("https://api.calendly.com/users/u1")),
                ("count", json!(500)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "event_types": [{
                "uri": "https://api.calendly.com/event_types/e1",
                "name": "Intro",
                "slug": "intro",
                "active": true,
                "duration": 30,
                "kind": "solo",
                "scheduling_url": "https://calendly.com/ada/intro",
                "description": "D",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/event_types"),
        query(&[
            ("user", "https://api.calendly.com/users/u1"),
            ("count", "100"),
            ("active", "true"),
        ]),
        None,
    );
}

#[tokio::test]
async fn list_scheduled_events_success_projects() {
    let response = json!({
        "collection": [{
            "uri": "https://api.calendly.com/scheduled_events/e1",
            "name": "Intro",
            "status": "active",
            "start_time": "2024-01-15T09:00:00Z",
            "end_time": "2024-01-15T09:30:00Z",
            "event_type": "https://api.calendly.com/event_types/t1",
            "location": {"location": "Zoom"},
            "invitees_counter": {"total": 2},
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/scheduled_events"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_list_scheduled_events")
        .call(
            args(&[
                ("user_uri", json!("https://api.calendly.com/users/u1")),
                ("min_start_time", json!("2024-01-01T00:00:00Z")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "events": [{
                "uri": "https://api.calendly.com/scheduled_events/e1",
                "name": "Intro",
                "status": "active",
                "start_time": "2024-01-15T09:00:00Z",
                "end_time": "2024-01-15T09:30:00Z",
                "event_type": "https://api.calendly.com/event_types/t1",
                "location": "Zoom",
                "invitees_count": 2,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/scheduled_events"),
        query(&[
            ("user", "https://api.calendly.com/users/u1"),
            ("count", "20"),
            ("status", "active"),
            ("min_start_time", "2024-01-01T00:00:00Z"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_scheduled_event_success_extracts_the_uuid() {
    let response = json!({
        "resource": {
            "uri": "https://api.calendly.com/scheduled_events/e1",
            "name": "Intro",
            "status": "active",
            "start_time": "s",
            "end_time": "e",
            "event_type": "t",
            "location": {"location": "Zoom"},
            "invitees_counter": {"total": 2},
            "event_memberships": [{"user": "u"}],
            "created_at": "c",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/scheduled_events/e1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_get_scheduled_event")
        .call(
            args(&[(
                "event_uri",
                json!("https://api.calendly.com/scheduled_events/e1/"),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "uri": "https://api.calendly.com/scheduled_events/e1",
            "name": "Intro",
            "status": "active",
            "start_time": "s",
            "end_time": "e",
            "event_type": "t",
            "location": {"location": "Zoom"},
            "invitees_counter": {"total": 2},
            "event_memberships": [{"user": "u"}],
            "created_at": "c",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/scheduled_events/e1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_invitees_success_projects() {
    let response = json!({
        "collection": [{
            "uri": "https://api.calendly.com/scheduled_events/e1/invitees/i1",
            "name": "Bob",
            "email": "bob@example.com",
            "status": "active",
            "timezone": "UTC",
            "questions_and_answers": [{"question": "Q", "answer": "A"}],
            "created_at": "c",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/scheduled_events/e1/invitees"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_list_invitees")
        .call(
            args(&[(
                "event_uri",
                json!("https://api.calendly.com/scheduled_events/e1"),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "invitees": [{
                "uri": "https://api.calendly.com/scheduled_events/e1/invitees/i1",
                "name": "Bob",
                "email": "bob@example.com",
                "status": "active",
                "timezone": "UTC",
                "questions_and_answers": [{"question": "Q", "answer": "A"}],
                "created_at": "c",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/scheduled_events/e1/invitees"),
        query(&[("count", "25")]),
        None,
    );
}

#[tokio::test]
async fn cancel_event_success_orders_the_body() {
    let response = json!({
        "resource": {
            "canceled_by": "Ada",
            "reason": "rescheduled",
            "created_at": "c",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/scheduled_events/e1/cancellation"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_cancel_event")
        .call(
            args(&[
                (
                    "event_uri",
                    json!("https://api.calendly.com/scheduled_events/e1"),
                ),
                ("reason", json!("rescheduled")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "canceled_by": "Ada",
            "reason": "rescheduled",
            "created_at": "c",
            "status": "canceled",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/scheduled_events/e1/cancellation"),
        query(&[]),
        Some(json!({"reason": "rescheduled"})),
    );
}

#[tokio::test]
async fn cancel_event_empty_response_maps_to_ok() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/scheduled_events/e1/cancellation"),
        200,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_cancel_event")
        .call(
            args(&[(
                "event_uri",
                json!("https://api.calendly.com/scheduled_events/e1"),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "canceled_by": "",
            "reason": "",
            "created_at": "",
            "status": "canceled",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/scheduled_events/e1/cancellation"),
        query(&[]),
        Some(json!({})),
    );
}

#[tokio::test]
async fn list_webhooks_success_projects() {
    let response = json!({
        "collection": [{
            "uri": "https://api.calendly.com/webhook_subscriptions/w1",
            "callback_url": "https://example.com/hook",
            "state": "active",
            "events": ["invitee.created"],
            "scope": "organization",
            "created_at": "c",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/webhook_subscriptions"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_list_webhooks")
        .call(
            args(&[(
                "organization_uri",
                json!("https://api.calendly.com/organizations/o1"),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "webhooks": [{
                "uri": "https://api.calendly.com/webhook_subscriptions/w1",
                "callback_url": "https://example.com/hook",
                "state": "active",
                "events": ["invitee.created"],
                "scope": "organization",
                "created_at": "c",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/webhook_subscriptions"),
        query(&[
            ("organization", "https://api.calendly.com/organizations/o1"),
            ("scope", "organization"),
            ("count", "20"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_event_type_success_projects_defaults() {
    let response = json!({
        "resource": {
            "uri": "https://api.calendly.com/event_types/e1",
            "name": "Intro",
            "slug": "intro",
            "active": true,
            "duration": 30,
            "kind": "solo",
            "type": "StandardEventType",
            "color": "#fff",
            "scheduling_url": "https://calendly.com/ada/intro",
            "description_plain": "D",
            "custom_questions": [{"name": "Q"}],
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/event_types/e1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendly_get_event_type")
        .call(
            args(&[(
                "event_type_uri",
                json!("https://api.calendly.com/event_types/e1"),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "uri": "https://api.calendly.com/event_types/e1",
            "name": "Intro",
            "slug": "intro",
            "active": true,
            "duration": 30,
            "kind": "solo",
            "type": "StandardEventType",
            "color": "#fff",
            "scheduling_url": "https://calendly.com/ada/intro",
            "description": "D",
            "custom_questions": [{"name": "Q"}],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/event_types/e1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("calendly_list_event_types")
            .call(args(&[("user_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "user_uri is required"})
    );
    assert_eq!(
        tool("calendly_list_scheduled_events")
            .call(args(&[("user_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "user_uri is required"})
    );
    assert_eq!(
        tool("calendly_get_scheduled_event")
            .call(args(&[("event_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "event_uri is required"})
    );
    assert_eq!(
        tool("calendly_list_invitees")
            .call(args(&[("event_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "event_uri is required"})
    );
    assert_eq!(
        tool("calendly_cancel_event")
            .call(args(&[("event_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "event_uri is required"})
    );
    assert_eq!(
        tool("calendly_list_webhooks")
            .call(args(&[("organization_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "organization_uri is required"})
    );
    assert_eq!(
        tool("calendly_get_event_type")
            .call(args(&[("event_type_uri", json!(""))]), &ctx)
            .await,
        json!({"error": "event_type_uri is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_table_matches_upstream() {
    let target = url("/users/me");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        404,
        "not found",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("calendly_get_current_user")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "HTTP 404: not found"})
    );

    let body = "x".repeat(600);
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Get, &target, 500, body));
    let ctx = context(mock);
    assert_eq!(
        tool("calendly_get_current_user")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": format!("HTTP 500: {}", "x".repeat(500))})
    );
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let target = url("/users/me");
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &target));
    let ctx = context(mock);
    assert_eq!(
        tool("calendly_get_current_user")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock =
        Arc::new(MockHttpClient::new().with_network_error_for(HttpMethod::Get, &target, &message));
    let ctx = context(mock);
    assert_eq!(
        tool("calendly_get_current_user")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
