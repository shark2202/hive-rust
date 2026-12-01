//! Behaviour parity for the Attio module (TOOL-07).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The table covers all 15 actions with their real
//! method, URL, query ordering, headers (Bearer auth), timeout, nested request
//! body and complete returned JSON. Error cases cover missing credentials, the
//! status dictionary, transport failures with key redaction, invalid
//! `filter_json`/`sorts_json`, truthiness-omitted body fields and missing
//! arguments.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::attio;

const API: &str = "https://api.attio.com/v2";
const KEY: &str = "attio-test-key";

fn tool(name: &str) -> RegisteredTool {
    attio::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, key: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("attio", key)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {KEY}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "Attio credentials not configured",
        "help": "Set ATTIO_API_KEY environment variable or configure via credential store. Get an API key at https://attio.com/help/apps/other-apps/generating-an-api-key",
    })
}

fn url(path: &str) -> String {
    format!("{API}{path}")
}

struct Spec {
    method: HttpMethod,
    url: String,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    status: u16,
    response: Value,
}

fn spec(
    method: HttpMethod,
    url: String,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    status: u16,
    response: Value,
) -> Spec {
    Spec {
        method,
        url,
        query,
        body,
        status,
        response,
    }
}

struct Case {
    name: &'static str,
    args: Vec<(&'static str, Value)>,
    requests: Vec<Spec>,
    expected: Value,
}

fn record() -> Value {
    json!({
        "id": {"workspace_id": "ws", "object_id": "people", "record_id": "rec1"},
        "created_at": "2026-01-01T00:00:00Z",
        "values": {"name": [{"first_name": "Ada"}]},
    })
}

fn cases() -> Vec<Case> {
    let record = record();
    let filter = json!({"name": {"first_name": "Ada"}});
    let sorts = json!([{"attribute": "name", "direction": "asc"}]);
    let values = json!({
        "email_addresses": [{"email_address": "ada@example.com"}],
        "name": [{"first_name": "Ada", "last_name": "Lovelace"}],
    });
    let entry_values = json!({"stage": "won"});

    vec![
        Case {
            name: "attio_record_list",
            args: vec![
                ("object_handle", json!("people")),
                ("limit", json!(100)),
                ("offset", json!(5)),
                ("filter_json", json!(filter.to_string())),
                ("sorts_json", json!(sorts.to_string())),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/objects/people/records/query"),
                vec![],
                Some(json!({"limit": 100, "offset": 5, "filter": filter, "sorts": sorts})),
                200,
                json!({"data": [record]}),
            )],
            expected: json!({"records": [record], "total": 1}),
        },
        Case {
            name: "attio_record_get",
            args: vec![
                ("object_handle", json!("people")),
                ("record_id", json!("rec1")),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/objects/people/records/rec1"),
                vec![],
                None,
                200,
                json!({"data": record}),
            )],
            expected: record.clone(),
        },
        Case {
            name: "attio_record_create",
            args: vec![
                ("object_handle", json!("people")),
                ("values", values.clone()),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/objects/people/records"),
                vec![],
                Some(json!({"data": {"values": values}})),
                200,
                json!({"data": record}),
            )],
            expected: record.clone(),
        },
        Case {
            name: "attio_record_update",
            args: vec![
                ("object_handle", json!("people")),
                ("record_id", json!("rec1")),
                ("values", values.clone()),
            ],
            requests: vec![spec(
                HttpMethod::Patch,
                url("/objects/people/records/rec1"),
                vec![],
                Some(json!({"data": {"values": values}})),
                200,
                json!({"data": record}),
            )],
            expected: record.clone(),
        },
        Case {
            name: "attio_record_assert",
            args: vec![
                ("object_handle", json!("people")),
                ("matching_attribute", json!("email_addresses")),
                ("values", values.clone()),
            ],
            requests: vec![spec(
                HttpMethod::Put,
                url("/objects/people/records"),
                vec![("matching_attribute", "email_addresses")],
                Some(json!({"data": {"values": values}})),
                200,
                json!({"data": record}),
            )],
            expected: record.clone(),
        },
        Case {
            name: "attio_list_lists",
            args: vec![],
            requests: vec![spec(
                HttpMethod::Get,
                url("/lists"),
                vec![],
                None,
                200,
                json!({"data": [{"id": {"list_id": "l1"}, "name": "Pipeline"}]}),
            )],
            expected: json!({"lists": [{"id": {"list_id": "l1"}, "name": "Pipeline"}], "total": 1}),
        },
        Case {
            name: "attio_list_entries_get",
            args: vec![
                ("list_id", json!("l1")),
                ("limit", json!(50)),
                ("offset", json!(0)),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/lists/l1/entries/query"),
                vec![],
                Some(json!({"limit": 50, "offset": 0})),
                200,
                json!({"data": [{"id": {"entry_id": "e1"}}]}),
            )],
            expected: json!({"entries": [{"id": {"entry_id": "e1"}}], "total": 1}),
        },
        Case {
            name: "attio_list_entry_create",
            args: vec![
                ("list_id", json!("l1")),
                ("parent_record_id", json!("rec1")),
                ("parent_object", json!("companies")),
                ("entry_values", entry_values.clone()),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/lists/l1/entries"),
                vec![],
                Some(json!({"data": {
                    "parent_record_id": "rec1",
                    "parent_object": "companies",
                    "entry_values": entry_values,
                }})),
                200,
                json!({"data": {"id": {"entry_id": "e1"}}}),
            )],
            expected: json!({"id": {"entry_id": "e1"}}),
        },
        Case {
            name: "attio_list_entry_delete",
            args: vec![("list_id", json!("l1")), ("entry_id", json!("e1"))],
            requests: vec![spec(
                HttpMethod::Delete,
                url("/lists/l1/entries/e1"),
                vec![],
                None,
                204,
                json!(""),
            )],
            expected: json!({"success": true}),
        },
        Case {
            name: "attio_task_create",
            args: vec![
                ("content", json!("Follow up")),
                (
                    "linked_records",
                    json!([{"target_object": "people", "target_record_id": "rec1"}]),
                ),
                (
                    "assignees",
                    json!([{"referenced_actor_type": "workspace-member", "referenced_actor_id": "m1"}]),
                ),
                ("deadline_at", json!("2026-03-15T00:00:00Z")),
                ("is_completed", json!(true)),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/tasks"),
                vec![],
                Some(json!({"data": {
                    "content": "Follow up",
                    "format": "plaintext",
                    "is_completed": true,
                    "linked_records": [{"target_object": "people", "target_record_id": "rec1"}],
                    "assignees": [{"referenced_actor_type": "workspace-member", "referenced_actor_id": "m1"}],
                    "deadline_at": "2026-03-15T00:00:00Z",
                }})),
                200,
                json!({"data": {"id": {"task_id": "t1"}, "content": "Follow up"}}),
            )],
            expected: json!({"id": {"task_id": "t1"}, "content": "Follow up"}),
        },
        Case {
            name: "attio_task_list",
            args: vec![("limit", json!(10)), ("offset", json!(2))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/tasks"),
                vec![("limit", "10"), ("offset", "2")],
                None,
                200,
                json!({"data": [{"id": {"task_id": "t1"}}]}),
            )],
            expected: json!({"tasks": [{"id": {"task_id": "t1"}}], "total": 1}),
        },
        Case {
            name: "attio_task_get",
            args: vec![("task_id", json!("t1"))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/tasks/t1"),
                vec![],
                None,
                200,
                json!({"data": {"id": {"task_id": "t1"}, "content": "Follow up"}}),
            )],
            expected: json!({"id": {"task_id": "t1"}, "content": "Follow up"}),
        },
        Case {
            name: "attio_task_delete",
            args: vec![("task_id", json!("t1"))],
            requests: vec![spec(
                HttpMethod::Delete,
                url("/tasks/t1"),
                vec![],
                None,
                204,
                json!(""),
            )],
            expected: json!({"success": true}),
        },
        Case {
            name: "attio_members_list",
            args: vec![],
            requests: vec![spec(
                HttpMethod::Get,
                url("/workspace_members"),
                vec![],
                None,
                200,
                json!({"data": [{"id": {"workspace_member_id": "m1"}, "first_name": "Ada"}]}),
            )],
            expected: json!({
                "members": [{"id": {"workspace_member_id": "m1"}, "first_name": "Ada"}],
                "total": 1,
            }),
        },
        Case {
            name: "attio_member_get",
            args: vec![("member_id", json!("m1"))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/workspace_members/m1"),
                vec![],
                None,
                200,
                json!({"data": {"id": {"workspace_member_id": "m1"}, "first_name": "Ada"}}),
            )],
            expected: json!({"id": {"workspace_member_id": "m1"}, "first_name": "Ada"}),
        },
    ]
}

fn success_mock(case: &Case) -> Arc<MockHttpClient> {
    let mut mock = MockHttpClient::new();
    for request in &case.requests {
        mock = mock.with_response_for(
            request.method,
            &request.url,
            request.status,
            request.response.to_string(),
        );
    }
    Arc::new(mock)
}

fn first_request_mock(case: &Case, status: u16, body: impl Into<String>) -> Arc<MockHttpClient> {
    let request = &case.requests[0];
    Arc::new(MockHttpClient::new().with_response_for(request.method, &request.url, status, body))
}

fn assert_request(recorded: &hive_integrations::http::RecordedRequest, expected: &Spec) {
    assert_eq!(recorded.method, expected.method);
    assert_eq!(recorded.url, expected.url);
    assert_eq!(recorded.query, q(&expected.query));
    assert_eq!(recorded.headers, expected_headers());
    assert_eq!(recorded.timeout, Duration::from_secs(30));
    assert!(!recorded.follow_redirects);
    match &expected.body {
        Some(body) => {
            let actual: Value = serde_json::from_str(
                recorded
                    .body
                    .as_deref()
                    .unwrap_or_else(|| panic!("missing body for {}", expected.url)),
            )
            .unwrap_or_else(|error| panic!("body JSON for {}: {error}", expected.url));
            assert_eq!(&actual, body, "body for {}", expected.url);
        }
        None => assert!(
            recorded.body.is_none(),
            "unexpected body for {}",
            expected.url
        ),
    }
}

#[test]
fn module_registers_all_15_actions() {
    let tools = attio::tools();
    assert_eq!(tools.len(), 15);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "attio_tool")
    );
}

#[tokio::test]
async fn every_action_returns_the_projected_payload_and_sends_the_upstream_request() {
    let cases = cases();
    assert_eq!(cases.len(), 15);

    for case in cases {
        let mock = success_mock(&case);
        let ctx = context(mock.clone(), KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, case.expected, "returned JSON for {}", case.name);

        let requests = mock.requests();
        assert_eq!(
            requests.len(),
            case.requests.len(),
            "request count for {}",
            case.name
        );
        for (recorded, expected) in requests.iter().zip(&case.requests) {
            assert_request(recorded, expected);
        }
    }
}

#[tokio::test]
async fn every_action_reports_missing_credentials_before_any_request() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone(), "");
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, auth_error(), "auth error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_maps_401_403_and_429_to_the_upstream_dictionary() {
    for case in cases() {
        for (status, message) in [
            (401u16, "Invalid or expired Attio API key"),
            (
                403,
                "Insufficient permissions. Check your Attio API key scopes.",
            ),
            (429, "Attio rate limit exceeded. Try again later."),
        ] {
            let mock = first_request_mock(&case, status, "ignored");
            let ctx = context(mock, KEY);
            let value = tool(case.name).call(args(&case.args), &ctx).await;
            assert_eq!(
                value,
                json!({"error": message}),
                "status {status} for {}",
                case.name
            );
        }
    }
}

#[tokio::test]
async fn every_action_maps_other_statuses_to_the_message_or_body() {
    for case in cases() {
        let mock = first_request_mock(&case, 500, json!({"message": "boom"}).to_string());
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Attio API error (HTTP 500): boom"}),
            "JSON detail for {}",
            case.name
        );

        let mock = first_request_mock(&case, 400, "plain failure");
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Attio API error (HTTP 400): plain failure"}),
            "text detail for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn every_action_maps_transport_failures_with_the_upstream_text() {
    for case in cases() {
        let request = &case.requests[0];
        let mock = Arc::new(MockHttpClient::new().with_timeout_for(request.method, &request.url));
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Request timed out"}),
            "timeout for {}",
            case.name
        );

        let mock = Arc::new(MockHttpClient::new().with_network_error_for(
            request.method,
            &request.url,
            "connection refused",
        ));
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Network error: connection refused"}),
            "network for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn transport_errors_redact_the_api_key() {
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/tasks/t1"),
        &format!("failed with {KEY}"),
    ));
    let ctx = context(mock, KEY);
    let value = tool("attio_task_get")
        .call(args(&[("task_id", json!("t1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: failed with [REDACTED]"})
    );
}

#[tokio::test]
async fn invalid_json_arguments_report_the_upstream_prefix() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), KEY);
    for name in ["attio_record_list", "attio_list_entries_get"] {
        let arguments = if name == "attio_record_list" {
            args(&[
                ("object_handle", json!("people")),
                ("filter_json", json!("{not json")),
            ])
        } else {
            args(&[
                ("list_id", json!("l1")),
                ("filter_json", json!("{not json")),
            ])
        };
        let value = tool(name).call(arguments, &ctx).await;
        let error = value["error"].as_str().unwrap_or_default();
        assert!(
            error.starts_with("Invalid filter_json: "),
            "unexpected payload for {name}: {value}"
        );

        let arguments = if name == "attio_record_list" {
            args(&[
                ("object_handle", json!("people")),
                ("sorts_json", json!("[")),
            ])
        } else {
            args(&[("list_id", json!("l1")), ("sorts_json", json!("["))])
        };
        let value = tool(name).call(arguments, &ctx).await;
        let error = value["error"].as_str().unwrap_or_default();
        assert!(
            error.starts_with("Invalid sorts_json: "),
            "unexpected payload for {name}: {value}"
        );
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn falsy_filter_and_sorts_are_omitted_from_the_query_body() {
    for (filter, sorts) in [("{}", "[]"), ("null", "false")] {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &url("/objects/people/records/query"),
            200,
            json!({"data": []}).to_string(),
        ));
        let ctx = context(mock.clone(), KEY);
        let value = tool("attio_record_list")
            .call(
                args(&[
                    ("object_handle", json!("people")),
                    ("filter_json", json!(filter)),
                    ("sorts_json", json!(sorts)),
                ]),
                &ctx,
            )
            .await;
        assert_eq!(value, json!({"records": [], "total": 0}));
        let body: Value =
            serde_json::from_str(mock.requests()[0].body.as_deref().expect("body")).expect("JSON");
        assert_eq!(body, json!({"limit": 50, "offset": 0}));
    }
}

#[tokio::test]
async fn a_response_without_a_data_key_is_returned_unchanged() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tasks/t1"),
        200,
        json!({"id": "t1", "content": "raw"}).to_string(),
    ));
    let ctx = context(mock, KEY);
    let value = tool("attio_task_get")
        .call(args(&[("task_id", json!("t1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"id": "t1", "content": "raw"}));
}

#[tokio::test]
async fn empty_or_missing_data_projects_empty_lists() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/workspace_members"),
        200,
        json!({}).to_string(),
    ));
    let ctx = context(mock, KEY);
    let value = tool("attio_members_list").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"members": [], "total": 0}));
}

#[tokio::test]
async fn missing_required_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), KEY);
    let checks = [
        ("attio_record_list", Map::new(), "object_handle is required"),
        ("attio_record_get", Map::new(), "object_handle is required"),
        (
            "attio_record_create",
            Map::new(),
            "object_handle is required",
        ),
        (
            "attio_record_update",
            Map::new(),
            "object_handle is required",
        ),
        (
            "attio_record_assert",
            Map::new(),
            "object_handle is required",
        ),
        ("attio_list_entries_get", Map::new(), "list_id is required"),
        ("attio_list_entry_create", Map::new(), "list_id is required"),
        ("attio_list_entry_delete", Map::new(), "list_id is required"),
        ("attio_task_create", Map::new(), "content is required"),
        ("attio_task_get", Map::new(), "task_id is required"),
        ("attio_task_delete", Map::new(), "task_id is required"),
        ("attio_member_get", Map::new(), "member_id is required"),
    ];
    for (name, arguments, message) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": message}), "validation for {name}");
    }

    // Secondary required arguments after a valid first one.
    let value = tool("attio_record_get")
        .call(args(&[("object_handle", json!("people"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "record_id is required"}));
    let value = tool("attio_record_create")
        .call(args(&[("object_handle", json!("people"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "values is required"}));
    let value = tool("attio_record_assert")
        .call(args(&[("object_handle", json!("people"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "matching_attribute is required"}));
    let value = tool("attio_list_entry_create")
        .call(args(&[("list_id", json!("l1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "parent_record_id is required"}));
    let value = tool("attio_list_entry_delete")
        .call(args(&[("list_id", json!("l1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "entry_id is required"}));
    assert!(mock.requests().is_empty());
}
