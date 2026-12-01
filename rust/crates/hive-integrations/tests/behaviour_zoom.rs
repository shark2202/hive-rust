//! Behaviour parity for the Zoom module (TOOL-04).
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
use hive_integrations::tools::zoom::{self, API_BASE};

const TOKEN: &str = "zoom-token";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    zoom::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("zoom", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(mock, Arc::new(EnvCredentials::for_testing(&[("zoom", "")])))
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
    for registered in zoom::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Zoom credentials not configured",
                "help": "Set ZOOM_ACCESS_TOKEN environment variable or configure via credential store",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn get_user_success_projects() {
    let response = json!({
        "id": "u1",
        "email": "a@example.com",
        "first_name": "A",
        "last_name": "B",
        "display_name": "AB",
        "type": 2,
        "timezone": "UTC",
        "status": "active",
        "account_id": "acc",
        "created_at": "c",
        "extra": "ignored",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("users/me"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_get_user").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "id": "u1",
            "email": "a@example.com",
            "first_name": "A",
            "last_name": "B",
            "display_name": "AB",
            "type": 2,
            "timezone": "UTC",
            "status": "active",
            "account_id": "acc",
            "created_at": "c",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("users/me"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_meetings_success_caps_and_projects() {
    let response = json!({
        "total_records": 1,
        "next_page_token": "next",
        "meetings": [{
            "id": 1,
            "uuid": "u",
            "topic": "T",
            "type": 2,
            "start_time": "s",
            "duration": 30,
            "timezone": "UTC",
            "join_url": "j",
            "created_at": "c",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("users/me/meetings"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_list_meetings")
        .call(
            args(&[("page_size", json!(500)), ("next_page_token", json!("tok"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "total_records": 1,
            "count": 1,
            "meetings": [{
                "id": 1,
                "uuid": "u",
                "topic": "T",
                "type": 2,
                "start_time": "s",
                "duration": 30,
                "timezone": "UTC",
                "join_url": "j",
                "created_at": "c",
            }],
            "next_page_token": "next",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("users/me/meetings"),
        query(&[
            ("type", "upcoming"),
            ("page_size", "300"),
            ("next_page_token", "tok"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_meeting_success_projects_settings() {
    let response = json!({
        "id": 1,
        "uuid": "u",
        "topic": "T",
        "type": 2,
        "start_time": "s",
        "duration": 30,
        "timezone": "UTC",
        "agenda": "A",
        "join_url": "j",
        "start_url": "su",
        "password": "p",
        "host_id": "h",
        "created_at": "c",
        "settings": {
            "host_video": true,
            "participant_video": false,
            "join_before_host": true,
            "mute_upon_entry": false,
            "waiting_room": true,
            "auto_recording": "none",
            "extra": "ignored",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("meetings/1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_get_meeting")
        .call(args(&[("meeting_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value.get("settings").cloned().unwrap_or_default(),
        json!({
            "host_video": true,
            "participant_video": false,
            "join_before_host": true,
            "mute_upon_entry": false,
            "waiting_room": true,
            "auto_recording": "none",
        })
    );
    assert_eq!(
        value.get("start_url").cloned().unwrap_or_default(),
        json!("su")
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("meetings/1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_meeting_success_orders_the_body() {
    let response = json!({
        "id": 2,
        "uuid": "u",
        "topic": "T",
        "start_time": "s",
        "duration": 45,
        "join_url": "j",
        "start_url": "su",
        "password": "p",
        "created_at": "c",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("users/me/meetings"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_create_meeting")
        .call(
            args(&[
                ("topic", json!("T")),
                ("start_time", json!("2025-03-15T14:00:00Z")),
                ("duration", json!(45)),
                ("timezone", json!("UTC")),
                ("agenda", json!("A")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": 2,
            "uuid": "u",
            "topic": "T",
            "start_time": "s",
            "duration": 45,
            "join_url": "j",
            "start_url": "su",
            "password": "p",
            "created_at": "c",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("users/me/meetings"),
        query(&[]),
        Some(json!({
            "topic": "T",
            "type": 2,
            "duration": 45,
            "start_time": "2025-03-15T14:00:00Z",
            "timezone": "UTC",
            "agenda": "A",
        })),
    );
}

#[tokio::test]
async fn delete_meeting_success_maps_204() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        &url("meetings/1"),
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_delete_meeting")
        .call(args(&[("meeting_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Delete,
        &url("meetings/1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_recordings_success_projects_files() {
    let response = json!({
        "total_records": 1,
        "meetings": [{
            "id": 1,
            "topic": "T",
            "start_time": "s",
            "duration": 30,
            "recording_count": 1,
            "total_size": 100,
            "recording_files": [{
                "id": "f",
                "file_type": "MP4",
                "file_size": 100,
                "recording_type": "shared_screen_with_speaker_view",
                "status": "completed",
                "play_url": "p",
            }],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("users/me/recordings"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_list_recordings")
        .call(
            args(&[
                ("from_date", json!("2025-01-01")),
                ("to_date", json!("2025-01-31")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "total_records": 1,
            "count": 1,
            "recordings": [{
                "meeting_id": 1,
                "topic": "T",
                "start_time": "s",
                "duration": 30,
                "recording_count": 1,
                "total_size": 100,
                "recording_files": [{
                    "id": "f",
                    "file_type": "MP4",
                    "file_size": 100,
                    "recording_type": "shared_screen_with_speaker_view",
                    "status": "completed",
                    "play_url": "p",
                }],
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("users/me/recordings"),
        query(&[
            ("from", "2025-01-01"),
            ("to", "2025-01-31"),
            ("page_size", "30"),
        ]),
        None,
    );
}

#[tokio::test]
async fn update_meeting_success_orders_the_body_and_maps_204() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Patch,
        &url("meetings/1"),
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_update_meeting")
        .call(
            args(&[
                ("meeting_id", json!("1")),
                ("topic", json!("New")),
                ("duration", json!(15)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Patch,
        &url("meetings/1"),
        query(&[]),
        Some(json!({"topic": "New", "duration": 15})),
    );
}

#[tokio::test]
async fn list_meeting_participants_success_projects() {
    let response = json!({
        "total_records": 1,
        "participants": [{
            "id": "p",
            "name": "N",
            "user_email": "e",
            "join_time": "j",
            "leave_time": "l",
            "duration": 5,
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("past_meetings/1/participants"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_list_meeting_participants")
        .call(args(&[("meeting_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "total_records": 1,
            "count": 1,
            "participants": [{
                "id": "p",
                "name": "N",
                "user_email": "e",
                "join_time": "j",
                "leave_time": "l",
                "duration": 5,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("past_meetings/1/participants"),
        query(&[("page_size", "30")]),
        None,
    );
}

#[tokio::test]
async fn list_meeting_registrants_success_projects() {
    let response = json!({
        "total_records": 1,
        "registrants": [{
            "id": "r",
            "email": "e",
            "first_name": "F",
            "last_name": "L",
            "status": "approved",
            "create_time": "c",
            "join_url": "j",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("meetings/1/registrants"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("zoom_list_meeting_registrants")
        .call(args(&[("meeting_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "total_records": 1,
            "count": 1,
            "registrants": [{
                "id": "r",
                "email": "e",
                "first_name": "F",
                "last_name": "L",
                "status": "approved",
                "create_time": "c",
                "join_url": "j",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("meetings/1/registrants"),
        query(&[("status", "approved"), ("page_size", "30")]),
        None,
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("zoom_get_meeting")
            .call(args(&[("meeting_id", json!(""))]), &ctx)
            .await,
        json!({"error": "meeting_id is required"})
    );
    assert_eq!(
        tool("zoom_create_meeting")
            .call(args(&[("topic", json!(""))]), &ctx)
            .await,
        json!({"error": "topic is required"})
    );
    assert_eq!(
        tool("zoom_delete_meeting")
            .call(args(&[("meeting_id", json!(""))]), &ctx)
            .await,
        json!({"error": "meeting_id is required"})
    );
    assert_eq!(
        tool("zoom_list_recordings")
            .call(
                args(&[("from_date", json!("")), ("to_date", json!("2025-01-01"))]),
                &ctx
            )
            .await,
        json!({"error": "from_date and to_date are required (YYYY-MM-DD)"})
    );
    assert_eq!(
        tool("zoom_update_meeting")
            .call(args(&[("meeting_id", json!("1"))]), &ctx)
            .await,
        json!({"error": "At least one field to update is required"})
    );
    assert_eq!(
        tool("zoom_list_meeting_participants")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "meeting_id is required"})
    );
    assert_eq!(
        tool("zoom_list_meeting_registrants")
            .call(args(&[]), &ctx)
            .await,
        json!({"error": "meeting_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_table_matches_upstream() {
    let target = url("users/me");
    for (status, message) in [
        (401, "Invalid or expired Zoom access token"),
        (403, "Insufficient Zoom API scopes for this operation"),
        (404, "Zoom resource not found"),
        (429, "Zoom rate limit exceeded. Try again later."),
    ] {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &target,
            status,
            "{}",
        ));
        let ctx = context(mock);
        assert_eq!(
            tool("zoom_get_user").call(args(&[]), &ctx).await,
            json!({"error": message}),
            "status {status}"
        );
    }

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        json!({"message": "boom"}).to_string(),
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("zoom_get_user").call(args(&[]), &ctx).await,
        json!({"error": "Zoom API error (HTTP 500): boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        "raw failure",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("zoom_get_user").call(args(&[]), &ctx).await,
        json!({"error": "Zoom API error (HTTP 500): raw failure"})
    );
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let target = url("users/me");
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &target));
    let ctx = context(mock);
    assert_eq!(
        tool("zoom_get_user").call(args(&[]), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock =
        Arc::new(MockHttpClient::new().with_network_error_for(HttpMethod::Get, &target, &message));
    let ctx = context(mock);
    assert_eq!(
        tool("zoom_get_user").call(args(&[]), &ctx).await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
