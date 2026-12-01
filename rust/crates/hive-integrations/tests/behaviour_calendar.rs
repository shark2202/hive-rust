//! Behaviour parity for the Google Calendar module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers, body order and timeout, and an error
//! path (credential guard, argument guards, status table, timeouts and token
//! redaction, R-018). Availability merging and Python `isoformat()` rendering
//! are asserted directly.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::calendar::API_BASE;

const TOKEN: &str = "google-token";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    hive_integrations::tools::calendar::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google", "")])),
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
    for registered in hive_integrations::tools::calendar::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Calendar credentials not configured",
                "help": "Set GOOGLE_ACCESS_TOKEN environment variable",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_events_success_projects_events() {
    let response = json!({
        "items": [
            {
                "id": "e1",
                "summary": "A",
                "start": {"dateTime": "2024-01-15T09:00:00Z"},
                "end": {"dateTime": "2024-01-15T10:00:00Z"},
                "location": "L",
                "status": "confirmed",
                "htmlLink": "H",
                "description": "D",
                "hangoutLink": "G",
                "attendees": [{"email": "a@example.com"}, {"email": "b@example.com"}],
            },
            {
                "id": "e2",
                "start": {"date": "2024-01-16"},
                "end": {"date": "2024-01-17"},
            },
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("calendars/primary/events"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_list_events")
        .call(
            args(&[
                ("time_min", json!("2024-01-15T00:00:00Z")),
                ("time_max", json!("2024-01-17T00:00:00Z")),
                ("max_results", json!(10)),
                ("query", json!("standup")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "calendar_id": "primary",
            "events": [
                {
                    "id": "e1",
                    "summary": "A",
                    "start": "2024-01-15T09:00:00Z",
                    "end": "2024-01-15T10:00:00Z",
                    "location": "L",
                    "status": "confirmed",
                    "html_link": "H",
                    "description": "D",
                    "hangoutLink": "G",
                    "attendees": ["a@example.com", "b@example.com"],
                },
                {
                    "id": "e2",
                    "summary": "(No title)",
                    "start": "2024-01-16",
                    "end": "2024-01-17",
                    "location": null,
                    "status": null,
                    "html_link": null,
                    "description": null,
                    "hangoutLink": null,
                },
            ],
            "total": 2,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("calendars/primary/events"),
        query(&[
            ("maxResults", "10"),
            ("singleEvents", "true"),
            ("orderBy", "startTime"),
            ("timeMin", "2024-01-15T00:00:00Z"),
            ("timeMax", "2024-01-17T00:00:00Z"),
            ("q", "standup"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_event_success_returns_raw_resource() {
    let response = json!({"id": "abc 123", "summary": "A"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("calendars/primary/events/abc%20123"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_get_event")
        .call(
            args(&[
                ("event_id", json!("abc 123")),
                ("calendar_id", json!("primary")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("calendars/primary/events/abc%20123"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_event_success_orders_the_body() {
    let response = json!({"id": "e1", "summary": "S"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("calendars/primary/events"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_create_event")
        .call(
            args(&[
                ("summary", json!("S")),
                ("start_time", json!("2024-01-15T09:00:00")),
                ("end_time", json!("2024-01-15T10:00:00")),
                ("description", json!("D")),
                ("location", json!("L")),
                ("timezone", json!("America/New_York")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("calendars/primary/events"),
        query(&[("sendUpdates", "all")]),
        Some(json!({
            "summary": "S",
            "start": {
                "dateTime": "2024-01-15T09:00:00",
                "timeZone": "America/New_York",
            },
            "end": {
                "dateTime": "2024-01-15T10:00:00",
                "timeZone": "America/New_York",
            },
            "description": "D",
            "location": "L",
        })),
    );
}

#[tokio::test]
async fn create_event_all_day_success_uses_dates() {
    let response = json!({"id": "e1"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("calendars/primary/events"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_create_event")
        .call(
            args(&[
                ("summary", json!("S")),
                ("start_time", json!("2024-01-15")),
                ("end_time", json!("2024-01-16")),
                ("all_day", json!(true)),
                ("send_notifications", json!(false)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("calendars/primary/events"),
        query(&[("sendUpdates", "none")]),
        Some(json!({
            "summary": "S",
            "start": {"date": "2024-01-15"},
            "end": {"date": "2024-01-16"},
        })),
    );
}

#[tokio::test]
async fn create_event_with_attendees_adds_conference_data() {
    let response = json!({"id": "e1"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("calendars/primary/events"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_create_event")
        .call(
            args(&[
                ("summary", json!("S")),
                ("start_time", json!("2024-01-15T09:00:00Z")),
                ("end_time", json!("2024-01-15T10:00:00Z")),
                ("attendees", json!(["a@example.com"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let request = &mock.requests()[0];
    assert_eq!(
        request.query,
        query(&[("sendUpdates", "all"), ("conferenceDataVersion", "1")])
    );
    let body: Value = serde_json::from_str(request.body.as_deref().unwrap_or_default())
        .expect("request body is JSON");
    assert_eq!(body["attendees"], json!([{"email": "a@example.com"}]));
    assert_eq!(
        body["conferenceData"]["createRequest"]["conferenceSolutionKey"],
        json!({"type": "hangoutsMeet"})
    );
    let request_id = body["conferenceData"]["createRequest"]["requestId"]
        .as_str()
        .unwrap_or_default();
    assert!(request_id.starts_with("meet-"), "{request_id}");
    assert_eq!(request_id.len(), 17);
}

#[tokio::test]
async fn update_event_success_sends_a_patch_body() {
    let response = json!({"id": "e1", "summary": "S2"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Patch,
        &url("calendars/primary/events/e1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_update_event")
        .call(
            args(&[
                ("event_id", json!("e1")),
                ("summary", json!("S2")),
                ("start_time", json!("2024-01-15T09:00:00")),
                ("timezone", json!("UTC")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Patch,
        &url("calendars/primary/events/e1"),
        query(&[("sendUpdates", "all")]),
        Some(json!({
            "summary": "S2",
            "start": {"dateTime": "2024-01-15T09:00:00", "timeZone": "UTC"},
        })),
    );
}

#[tokio::test]
async fn update_event_remove_attendees_fetches_then_patches() {
    let current = json!({
        "id": "e1",
        "attendees": [
            {"email": "a@example.com"},
            {"email": "b@example.com", "displayName": "B"},
            {"email": "c@example.com"},
        ],
    });
    let updated = json!({"id": "e1"});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("calendars/primary/events/e1"),
                200,
                current.to_string(),
            )
            .with_response_for(
                HttpMethod::Patch,
                &url("calendars/primary/events/e1"),
                200,
                updated.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("calendar_update_event")
        .call(
            args(&[
                ("event_id", json!("e1")),
                ("remove_attendees", json!(["B@example.com"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, updated);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &url("calendars/primary/events/e1"),
        query(&[]),
        None,
    );
    assert_request(
        &requests[1],
        HttpMethod::Patch,
        &url("calendars/primary/events/e1"),
        query(&[("sendUpdates", "all"), ("conferenceDataVersion", "1")]),
        Some(json!({
            "attendees": [
                {"email": "a@example.com"},
                {"email": "c@example.com"},
            ],
        })),
    );
}

#[tokio::test]
async fn delete_event_success_maps_204() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &url("calendars/primary/events/e1"),
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_delete_event")
        .call(args(&[("event_id", json!("e1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"success": true, "message": "Event e1 deleted"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &url("calendars/primary/events/e1"),
        query(&[("sendUpdates", "all")]),
        None,
    );
}

#[tokio::test]
async fn list_calendars_success_projects() {
    let response = json!({
        "items": [{
            "id": "primary",
            "summary": "Me",
            "description": "D",
            "primary": true,
            "accessRole": "owner",
            "backgroundColor": "#fff",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("users/me/calendarList"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_list_calendars").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "calendars": [{
                "id": "primary",
                "summary": "Me",
                "description": "D",
                "primary": true,
                "access_role": "owner",
                "background_color": "#fff",
            }],
            "total": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("users/me/calendarList"),
        query(&[("maxResults", "100")]),
        None,
    );
}

#[tokio::test]
async fn get_calendar_success_returns_raw_resource() {
    let response = json!({"id": "team@group.calendar.google.com", "summary": "Team"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("calendars/team%40group.calendar.google.com"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_get_calendar")
        .call(
            args(&[("calendar_id", json!("team@group.calendar.google.com"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("calendars/team%40group.calendar.google.com"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn check_availability_merges_busy_free_and_conflicts() {
    let response = json!({
        "items": [
            {
                "summary": "A",
                "start": {"dateTime": "2024-01-15T00:00:00Z"},
                "end": {"dateTime": "2024-01-15T01:00:00Z"},
            },
            {
                "summary": "B",
                "start": {"dateTime": "2024-01-15T00:30:00Z"},
                "end": {"dateTime": "2024-01-15T01:30:00Z"},
            },
            {
                "summary": "C",
                "start": {"dateTime": "2024-01-15T01:30:00Z"},
                "end": {"dateTime": "2024-01-15T02:00:00Z"},
            },
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("calendars/primary/events"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("calendar_check_availability")
        .call(
            args(&[
                ("time_min", json!("2024-01-15T00:00:00Z")),
                ("time_max", json!("2024-01-15T02:00:00Z")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "time_min": "2024-01-15T00:00:00Z",
            "time_max": "2024-01-15T02:00:00Z",
            "timezone": "UTC",
            "calendars": {
                "primary": {
                    "events": [
                        {
                            "summary": "A",
                            "start": "2024-01-15T00:00:00Z",
                            "end": "2024-01-15T01:00:00Z",
                            "status": "confirmed",
                            "transparency": "opaque",
                        },
                        {
                            "summary": "B",
                            "start": "2024-01-15T00:30:00Z",
                            "end": "2024-01-15T01:30:00Z",
                            "status": "confirmed",
                            "transparency": "opaque",
                        },
                        {
                            "summary": "C",
                            "start": "2024-01-15T01:30:00Z",
                            "end": "2024-01-15T02:00:00Z",
                            "status": "confirmed",
                            "transparency": "opaque",
                        },
                    ],
                    "busy": [
                        {"start": "2024-01-15T00:00:00+00:00", "end": "2024-01-15T01:30:00+00:00"},
                        {"start": "2024-01-15T01:30:00+00:00", "end": "2024-01-15T02:00:00+00:00"},
                    ],
                    "free_slots": [],
                    "conflicts": [{
                        "events": ["A", "B"],
                        "overlap_start": "2024-01-15T00:00:00+00:00",
                        "overlap_end": "2024-01-15T01:30:00+00:00",
                    }],
                },
            },
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("calendars/primary/events"),
        query(&[
            ("timeMin", "2024-01-15T00:00:00Z"),
            ("timeMax", "2024-01-15T02:00:00Z"),
            ("singleEvents", "true"),
            ("orderBy", "startTime"),
            ("maxResults", "250"),
        ]),
        None,
    );
}

#[tokio::test]
async fn check_availability_keeps_per_calendar_errors() {
    let response = json!({"items": []});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("calendars/primary/events"),
                200,
                response.to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &url("calendars/work/events"),
                500,
                json!({"error": {"message": "boom"}}).to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("calendar_check_availability")
        .call(
            args(&[
                ("time_min", json!("2024-01-15T00:00:00Z")),
                ("time_max", json!("2024-01-15T01:00:00Z")),
                ("calendars", json!(["primary", "work"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value["calendars"]["work"],
        json!({"error": "API error: boom"})
    );
    assert_eq!(
        value["calendars"]["primary"],
        json!({
            "events": [],
            "busy": [],
            "free_slots": [{
                "start": "2024-01-15T00:00:00+00:00",
                "end": "2024-01-15T01:00:00+00:00",
            }],
            "conflicts": [],
        })
    );
    assert_eq!(mock.requests().len(), 2);
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("calendar_list_events")
            .call(args(&[("max_results", json!(0))]), &ctx)
            .await,
        json!({"error": "max_results must be between 1 and 2500"})
    );
    assert_eq!(
        tool("calendar_get_event")
            .call(args(&[("event_id", json!(""))]), &ctx)
            .await,
        json!({"error": "event_id is required"})
    );
    assert_eq!(
        tool("calendar_create_event")
            .call(
                args(&[
                    ("summary", json!("")),
                    ("start_time", json!("s")),
                    ("end_time", json!("e")),
                ]),
                &ctx
            )
            .await,
        json!({"error": "summary is required"})
    );
    assert_eq!(
        tool("calendar_create_event")
            .call(
                args(&[
                    ("summary", json!("S")),
                    ("start_time", json!("2024-01-15T09:00:00")),
                    ("end_time", json!("2024-01-15T10:00:00")),
                    ("timezone", json!("Not/AZone")),
                ]),
                &ctx
            )
            .await,
        json!({"error": "Invalid timezone 'Not/AZone'. Use IANA format (e.g., 'America/New_York')"})
    );
    assert_eq!(
        tool("calendar_create_event")
            .call(
                args(&[
                    ("summary", json!("S")),
                    ("start_time", json!("2024-01-15T09:00:00")),
                    ("end_time", json!("2024-01-15T10:00:00")),
                    ("all_day", json!(true)),
                ]),
                &ctx
            )
            .await,
        json!({"error": "all-day events require date-only format for start_time (YYYY-MM-DD)"})
    );
    assert_eq!(
        tool("calendar_update_event")
            .call(args(&[("event_id", json!("e1"))]), &ctx)
            .await,
        json!({"error": "No fields to update. Provide at least one field to change."})
    );
    assert_eq!(
        tool("calendar_delete_event")
            .call(args(&[("event_id", json!(""))]), &ctx)
            .await,
        json!({"error": "event_id is required"})
    );
    assert_eq!(
        tool("calendar_list_calendars")
            .call(args(&[("max_results", json!(0))]), &ctx)
            .await,
        json!({"error": "max_results must be between 1 and 250"})
    );
    assert_eq!(
        tool("calendar_get_calendar")
            .call(args(&[("calendar_id", json!(""))]), &ctx)
            .await,
        json!({"error": "calendar_id is required"})
    );
    assert_eq!(
        tool("calendar_check_availability")
            .call(args(&[("time_min", json!(""))]), &ctx)
            .await,
        json!({"error": "time_min is required"})
    );
    assert_eq!(
        tool("calendar_check_availability")
            .call(
                args(&[
                    ("time_min", json!("2024-01-15T00:00:00Z")),
                    ("time_max", json!("")),
                ]),
                &ctx
            )
            .await,
        json!({"error": "time_max is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_table_matches_upstream() {
    let target = url("calendars/primary/events/e1");
    for (status, expected) in [
        (
            401,
            json!({
                "error": "Invalid or expired OAuth token",
                "help": "Get a new token from https://developers.google.com/oauthplayground/",
            }),
        ),
        (
            403,
            json!({
                "error": "Access denied. Check calendar permissions.",
                "help": "Ensure the OAuth token has calendar.events scope",
            }),
        ),
        (404, json!({"error": "Resource not found"})),
        (
            429,
            json!({"error": "Rate limit exceeded. Try again later."}),
        ),
    ] {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &target,
            status,
            "{}",
        ));
        let ctx = context(mock);
        assert_eq!(
            tool("calendar_get_event")
                .call(args(&[("event_id", json!("e1"))]), &ctx)
                .await,
            expected,
            "status {status}"
        );
    }

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        json!({"error": {"message": "boom"}}).to_string(),
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("calendar_get_event")
            .call(args(&[("event_id", json!("e1"))]), &ctx)
            .await,
        json!({"error": "API error: boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        "raw failure",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("calendar_get_event")
            .call(args(&[("event_id", json!("e1"))]), &ctx)
            .await,
        json!({"error": "API request failed: HTTP 500"})
    );
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let target = url("calendars/primary/events");
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &target));
    let ctx = context(mock);
    assert_eq!(
        tool("calendar_list_events")
            .call(args(&[("time_min", json!("2024-01-15T00:00:00Z"))]), &ctx)
            .await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock =
        Arc::new(MockHttpClient::new().with_network_error_for(HttpMethod::Get, &target, &message));
    let ctx = context(mock);
    assert_eq!(
        tool("calendar_list_events")
            .call(args(&[("time_min", json!("2024-01-15T00:00:00Z"))]), &ctx)
            .await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
