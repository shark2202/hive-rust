//! Behaviour parity for the Cal.com module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order (`apiKey` first), headers, body order and
//! timeout, and an error path (credential guard, argument guards, status table,
//! timeouts and API-key redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::calcom::{self, API_BASE};

const TOKEN: &str = "calcom-key";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    calcom::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("calcom", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("calcom", "")])),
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
    let mut values = vec![("apiKey".to_string(), TOKEN.to_string())];
    values.extend(
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
    );
    values
}

fn headers() -> Vec<(String, String)> {
    vec![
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
    for registered in calcom::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Cal.com API key not configured",
                "help": "Set CALCOM_API_KEY environment variable or configure via credential store",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_bookings_success_orders_filters() {
    let response = json!({"bookings": [{"id": 1}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("bookings"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_list_bookings")
        .call(
            args(&[
                ("status", json!("upcoming")),
                ("event_type_id", json!(5)),
                ("start_date", json!("2024-01-01")),
                ("end_date", json!("2024-02-01")),
                ("limit", json!(10)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("bookings"),
        query(&[
            ("limit", "10"),
            ("status", "upcoming"),
            ("eventTypeId", "5"),
            ("afterStart", "2024-01-01"),
            ("beforeEnd", "2024-02-01"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_booking_success_sends_only_the_api_key() {
    let response = json!({"booking": {"id": 7}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("bookings/7"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_get_booking")
        .call(args(&[("booking_id", json!(7))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("bookings/7"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_booking_success_orders_the_body() {
    let response = json!({"id": 11});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("bookings"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_create_booking")
        .call(
            args(&[
                ("event_type_id", json!(3)),
                ("start", json!("2024-01-20T14:00:00Z")),
                ("name", json!("Ada")),
                ("email", json!("a@example.com")),
                ("notes", json!("see you")),
                ("guests", json!(["g@example.com"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("bookings"),
        query(&[]),
        Some(json!({
            "eventTypeId": 3,
            "start": "2024-01-20T14:00:00Z",
            "responses": {
                "name": "Ada",
                "email": "a@example.com",
                "notes": "see you",
                "guests": ["g@example.com"],
            },
            "timeZone": "UTC",
            "language": "en",
            "metadata": {},
        })),
    );
}

#[tokio::test]
async fn cancel_booking_success_sends_the_reason() {
    let response = json!({"ok": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &url("bookings/7"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_cancel_booking")
        .call(
            args(&[("booking_id", json!(7)), ("reason", json!("conflict"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &url("bookings/7"),
        query(&[]),
        Some(json!({"cancellationReason": "conflict"})),
    );
}

#[tokio::test]
async fn cancel_booking_without_reason_sends_no_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &url("bookings/7"),
        200,
        "{}",
    ));
    let ctx = context(mock.clone());

    let _ = tool("calcom_cancel_booking")
        .call(args(&[("booking_id", json!(7))]), &ctx)
        .await;
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &url("bookings/7"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn get_availability_success_orders_params() {
    let response = json!({"slots": {}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("slots"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_get_availability")
        .call(
            args(&[
                ("event_type_id", json!(3)),
                ("start_time", json!("2024-01-01T00:00:00Z")),
                ("end_time", json!("2024-01-02T00:00:00Z")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("slots"),
        query(&[
            ("eventTypeId", "3"),
            ("startTime", "2024-01-01T00:00:00Z"),
            ("endTime", "2024-01-02T00:00:00Z"),
            ("timeZone", "UTC"),
        ]),
        None,
    );
}

#[tokio::test]
async fn update_schedule_success_orders_the_body() {
    let response = json!({"schedule": {"id": 9}});
    let availability = json!([{"days": [1, 2], "startTime": "09:00", "endTime": "17:00"}]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Patch,
        &url("schedules/9"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_update_schedule")
        .call(
            args(&[
                ("schedule_id", json!(9)),
                ("name", json!("Work")),
                ("timezone", json!("America/New_York")),
                ("availability", availability.clone()),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Patch,
        &url("schedules/9"),
        query(&[]),
        Some(json!({
            "name": "Work",
            "timeZone": "America/New_York",
            "availability": availability,
        })),
    );
}

#[tokio::test]
async fn list_schedules_success_sends_only_the_api_key() {
    let response = json!({"schedules": []});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("schedules"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_list_schedules").call(args(&[]), &ctx).await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("schedules"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_event_types_success_sends_only_the_api_key() {
    let response = json!({"event_types": [{"id": 1}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("event-types"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_list_event_types").call(args(&[]), &ctx).await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("event-types"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn get_event_type_success_sends_only_the_api_key() {
    let response = json!({"event_type": {"id": 4}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("event-types/4"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calcom_get_event_type")
        .call(args(&[("event_type_id", json!(4))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("event-types/4"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("schedules"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("calcom_list_schedules").call(args(&[]), &ctx).await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({"error": "Invalid or expired Cal.com API key"})
    );
    assert_eq!(
        call(403, "{}").await,
        json!({"error": "Access forbidden. Check API key permissions."})
    );
    assert_eq!(
        call(404, "{}").await,
        json!({"error": "Resource not found"})
    );
    assert_eq!(
        call(429, "{}").await,
        json!({"error": "Rate limit exceeded. Try again later."})
    );
    assert_eq!(
        call(400, r#"{"message": "bad request"}"#).await,
        json!({"error": "Cal.com API error (HTTP 400): bad request"})
    );
    assert_eq!(
        call(500, "boom").await,
        json!({"error": "Cal.com API error (HTTP 500): boom"})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("calcom_get_booking")
            .call(args(&[("booking_id", json!(0))]), &ctx)
            .await,
        json!({"error": "booking_id is required"})
    );
    assert_eq!(
        tool("calcom_create_booking")
            .call(
                args(&[
                    ("event_type_id", json!(0)),
                    ("start", json!("s")),
                    ("name", json!("n")),
                    ("email", json!("e")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "event_type_id is required"})
    );
    assert_eq!(
        tool("calcom_create_booking")
            .call(
                args(&[
                    ("event_type_id", json!(1)),
                    ("start", json!("")),
                    ("name", json!("n")),
                    ("email", json!("e")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "start time is required"})
    );
    assert_eq!(
        tool("calcom_create_booking")
            .call(
                args(&[
                    ("event_type_id", json!(1)),
                    ("start", json!("s")),
                    ("name", json!("")),
                    ("email", json!("e")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "name is required"})
    );
    assert_eq!(
        tool("calcom_create_booking")
            .call(
                args(&[
                    ("event_type_id", json!(1)),
                    ("start", json!("s")),
                    ("name", json!("n")),
                    ("email", json!("")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "email is required"})
    );
    assert_eq!(
        tool("calcom_cancel_booking")
            .call(args(&[("booking_id", json!(0))]), &ctx)
            .await,
        json!({"error": "booking_id is required"})
    );
    assert_eq!(
        tool("calcom_get_availability")
            .call(
                args(&[
                    ("event_type_id", json!(0)),
                    ("start_time", json!("s")),
                    ("end_time", json!("e")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "event_type_id is required"})
    );
    assert_eq!(
        tool("calcom_get_availability")
            .call(
                args(&[
                    ("event_type_id", json!(1)),
                    ("start_time", json!("")),
                    ("end_time", json!("e")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "start_time and end_time are required"})
    );
    assert_eq!(
        tool("calcom_update_schedule")
            .call(args(&[("schedule_id", json!(0))]), &ctx)
            .await,
        json!({"error": "schedule_id is required"})
    );
    assert_eq!(
        tool("calcom_get_event_type")
            .call(args(&[("event_type_id", json!(0))]), &ctx)
            .await,
        json!({"error": "event_type_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_key() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("schedules")));
    let ctx = context(mock);
    assert_eq!(
        tool("calcom_list_schedules").call(args(&[]), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("schedules"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("calcom_list_schedules").call(args(&[]), &ctx).await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
