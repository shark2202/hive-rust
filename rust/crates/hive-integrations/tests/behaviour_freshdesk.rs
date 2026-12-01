//! Behaviour parity for the Freshdesk module (TOOL-07).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The table covers all 17 actions with their real
//! method, URL, query ordering, headers (Basic auth), timeout, request body and
//! complete returned JSON, including the multi-request `update_ticket` flow.
//! Error cases cover missing credentials/domain, the status dictionary,
//! truncated API error text, transport failures with key redaction, argument
//! validation, the note-only update path and the note-error propagation.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::freshdesk;

const DOMAIN: &str = "acme.freshdesk.com";
const API: &str = "https://acme.freshdesk.com/api/v2";
const KEY: &str = "fs-test-key";
const BASIC: &str = "Basic ZnMtdGVzdC1rZXk6WA==";

fn tool(name: &str) -> RegisteredTool {
    freshdesk::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, key: &str, domain: &str) -> ToolContext {
    let credentials =
        EnvCredentials::for_testing(&[("freshdesk", key), ("freshdesk_domain", domain)]);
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
        ("Authorization".to_string(), BASIC.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "FRESHDESK_API_KEY environment variable not set",
        "help": "Get your API key from Freshdesk profile settings and set FRESHDESK_API_KEY, or configure it via the credential store.",
    })
}

fn domain_error() -> Value {
    json!({
        "error": "FRESHDESK_DOMAIN is required",
        "help": "Set FRESHDESK_DOMAIN (e.g. acme.freshdesk.com) or configure freshdesk_domain.",
    })
}

fn url(path: &str) -> String {
    format!("{API}{path}")
}

/// One HTTP exchange in a case (success responses in the table; error tests
/// reuse the first request's method/URL).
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

fn ticket() -> Value {
    json!({
        "id": 1,
        "subject": "Help",
        "description": "Problem",
        "status": 2,
        "priority": 2,
        "type": "Question",
        "tags": ["vip"],
        "requester_id": 9,
        "responder_id": 10,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "stats": {"agent_responded_at": null},
    })
}

fn ticket_projection(ticket: &Value) -> Value {
    json!({
        "id": ticket["id"],
        "subject": ticket["subject"],
        "description": ticket["description"],
        "status": ticket["status"],
        "priority": ticket["priority"],
        "type": ticket["type"],
        "tags": ticket["tags"],
        "requester_id": ticket["requester_id"],
        "responder_id": ticket["responder_id"],
        "created_at": ticket["created_at"],
        "updated_at": ticket["updated_at"],
    })
}

fn contact() -> Value {
    json!({
        "id": 7,
        "name": "Ana",
        "email": "ana@example.com",
        "phone": "+1",
        "mobile": "+2",
        "company_id": 3,
        "active": true,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "avatar": {"url": "ignored"},
    })
}

fn contact_projection(contact: &Value) -> Value {
    json!({
        "id": contact["id"],
        "name": contact["name"],
        "email": contact["email"],
        "phone": contact["phone"],
        "mobile": contact["mobile"],
        "company_id": contact["company_id"],
        "active": contact["active"],
        "created_at": contact["created_at"],
        "updated_at": contact["updated_at"],
    })
}

fn agent() -> Value {
    json!({
        "id": 3,
        "contact_id": 33,
        "email": "agent@acme.com",
        "occasional": false,
        "available": true,
        "contact": {"name": "Agent Smith", "email": "agent@acme.com"},
        "signature": "ignored",
    })
}

fn group() -> Value {
    json!({
        "id": 4,
        "name": "Support",
        "description": "First line",
        "unassigned_for": "1h",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "business_hour_id": 8,
    })
}

fn company() -> Value {
    json!({
        "id": 5,
        "name": "Acme",
        "description": "Customer",
        "domains": ["acme.com", "acme.test"],
        "note": "VIP",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z",
        "health_score": "happy",
    })
}

fn cases() -> Vec<Case> {
    let ticket = ticket();
    let contact = contact();
    let agent = agent();
    let group = group();
    let company = company();
    let updated = json!({
        "id": 12,
        "subject": "Help",
        "description": "Problem",
        "status": 3,
        "priority": 2,
        "type": "Question",
        "tags": ["vip"],
        "requester_id": 9,
        "responder_id": 10,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-03T00:00:00Z",
    });

    vec![
        Case {
            name: "freshdesk_list_tickets",
            args: vec![
                ("page", json!(2)),
                ("per_page", json!(500)),
                ("filter", json!("new_and_my_open")),
                ("updated_since", json!("2026-01-01T00:00:00Z")),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/tickets"),
                vec![
                    ("page", "2"),
                    ("per_page", "100"),
                    ("filter", "new_and_my_open"),
                    ("updated_since", "2026-01-01T00:00:00Z"),
                ],
                None,
                200,
                json!([ticket]),
            )],
            expected: json!({"tickets": [ticket_projection(&ticket)], "count": 1}),
        },
        Case {
            name: "freshdesk_filter_tickets",
            args: vec![("query", json!("priority:3")), ("page", json!(50))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/search/tickets"),
                vec![("query", "\"priority:3\""), ("page", "10")],
                None,
                200,
                json!({"results": [ticket], "total": 7}),
            )],
            expected: json!({
                "tickets": [ticket_projection(&ticket)],
                "count": 1,
                "total": 7,
            }),
        },
        Case {
            name: "freshdesk_list_ticket_conversations",
            args: vec![
                ("ticket_id", json!(12)),
                ("page", json!(2)),
                ("per_page", json!(200)),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/tickets/12/conversations"),
                vec![("page", "2"), ("per_page", "100")],
                None,
                200,
                json!([{
                    "id": 3,
                    "body_text": "hello",
                    "private": false,
                    "user_id": 9,
                    "created_at": "2026-01-01T00:00:00Z",
                    "attachments": [],
                }]),
            )],
            expected: json!({
                "conversations": [{
                    "id": 3,
                    "body_text": "hello",
                    "private": false,
                    "user_id": 9,
                    "created_at": "2026-01-01T00:00:00Z",
                }],
                "count": 1,
            }),
        },
        Case {
            name: "freshdesk_get_ticket",
            args: vec![("ticket_id", json!(12))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/tickets/12"),
                vec![],
                None,
                200,
                ticket.clone(),
            )],
            expected: ticket_projection(&ticket),
        },
        Case {
            name: "freshdesk_create_ticket",
            args: vec![
                ("email", json!("ana@example.com")),
                ("subject", json!("Help")),
                ("description", json!("Problem")),
                ("priority", json!(3)),
                ("status", json!(2)),
                ("tags", json!(" vip, urgent ,, ")),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/tickets"),
                vec![],
                Some(json!({
                    "email": "ana@example.com",
                    "subject": "Help",
                    "description": "Problem",
                    "priority": 3,
                    "status": 2,
                    "tags": ["vip", "urgent"],
                })),
                201,
                json!({"id": 55, "subject": "Help", "status": 2}),
            )],
            expected: json!({
                "id": 55,
                "subject": "Help",
                "status": 2,
                "url": "https://acme.freshdesk.com/a/tickets/55",
                "result": "created",
            }),
        },
        Case {
            name: "freshdesk_update_ticket",
            args: vec![
                ("ticket_id", json!(12)),
                ("status", json!(3)),
                ("priority", json!(2)),
                ("tags", json!("a,b")),
                ("note", json!("Working on it")),
                ("note_private", json!(false)),
            ],
            requests: vec![
                spec(
                    HttpMethod::Put,
                    url("/tickets/12"),
                    vec![],
                    Some(json!({"status": 3, "priority": 2, "tags": ["a", "b"]})),
                    200,
                    updated.clone(),
                ),
                spec(
                    HttpMethod::Post,
                    url("/tickets/12/notes"),
                    vec![],
                    Some(json!({"body": "Working on it", "private": false})),
                    201,
                    json!({"id": 77, "body": "Working on it"}),
                ),
            ],
            expected: ticket_projection(&updated),
        },
        Case {
            name: "freshdesk_add_ticket_reply",
            args: vec![
                ("ticket_id", json!(12)),
                ("body", json!("Thanks")),
                ("public", json!(true)),
                ("from_email", json!("agent@acme.com")),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/tickets/12/reply"),
                vec![],
                Some(json!({"body": "Thanks", "from_email": "agent@acme.com"})),
                201,
                json!({"id": 88, "body": "Thanks", "created_at": "2026-01-01T00:00:00Z"}),
            )],
            expected: json!({
                "id": 88,
                "body": "Thanks",
                "public": true,
                "created_at": "2026-01-01T00:00:00Z",
            }),
        },
        Case {
            name: "freshdesk_list_contacts",
            args: vec![
                ("page", json!(-2)),
                ("per_page", json!(500)),
                ("email", json!("ana@example.com")),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/contacts"),
                vec![
                    ("page", "1"),
                    ("per_page", "100"),
                    ("email", "ana@example.com"),
                ],
                None,
                200,
                json!([contact]),
            )],
            expected: json!({"contacts": [contact_projection(&contact)], "count": 1}),
        },
        Case {
            name: "freshdesk_get_contact",
            args: vec![("contact_id", json!(7))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/contacts/7"),
                vec![],
                None,
                200,
                contact.clone(),
            )],
            expected: contact_projection(&contact),
        },
        Case {
            name: "freshdesk_create_contact",
            args: vec![
                ("email", json!("ana@example.com")),
                ("name", json!("Ana")),
                ("phone", json!("+1")),
                ("company_id", json!(3)),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/contacts"),
                vec![],
                Some(json!({
                    "email": "ana@example.com",
                    "name": "Ana",
                    "phone": "+1",
                    "company_id": 3,
                })),
                201,
                contact.clone(),
            )],
            expected: contact_projection(&contact),
        },
        Case {
            name: "freshdesk_update_contact",
            args: vec![
                ("contact_id", json!(7)),
                ("name", json!("Ana Maria")),
                ("email", json!("")),
                ("phone", json!("+123")),
                ("company_id", json!(-1)),
            ],
            requests: vec![spec(
                HttpMethod::Put,
                url("/contacts/7"),
                vec![],
                Some(json!({
                    "name": "Ana Maria",
                    "email": "",
                    "phone": "+123",
                    "company_id": -1,
                })),
                200,
                contact.clone(),
            )],
            expected: contact_projection(&contact),
        },
        Case {
            name: "freshdesk_list_agents",
            args: vec![("page", json!(1)), ("per_page", json!(30))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/agents"),
                vec![("page", "1"), ("per_page", "30")],
                None,
                200,
                json!([agent]),
            )],
            expected: json!({
                "agents": [{
                    "id": 3,
                    "contact_id": 33,
                    "email": "agent@acme.com",
                    "occasional": false,
                    "available": true,
                    "name": "Agent Smith",
                }],
                "count": 1,
            }),
        },
        Case {
            name: "freshdesk_get_agent",
            args: vec![("agent_id", json!(3))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/agents/3"),
                vec![],
                None,
                200,
                agent.clone(),
            )],
            expected: json!({
                "id": 3,
                "contact_id": 33,
                "email": "agent@acme.com",
                "occasional": false,
                "available": true,
                "name": "Agent Smith",
            }),
        },
        Case {
            name: "freshdesk_list_groups",
            args: vec![("page", json!(1)), ("per_page", json!(30))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/groups"),
                vec![("page", "1"), ("per_page", "30")],
                None,
                200,
                json!([group]),
            )],
            expected: json!({
                "groups": [{
                    "id": 4,
                    "name": "Support",
                    "description": "First line",
                    "unassigned_for": "1h",
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-02T00:00:00Z",
                }],
                "count": 1,
            }),
        },
        Case {
            name: "freshdesk_get_group",
            args: vec![("group_id", json!(4))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/groups/4"),
                vec![],
                None,
                200,
                group.clone(),
            )],
            expected: json!({
                "id": 4,
                "name": "Support",
                "description": "First line",
                "unassigned_for": "1h",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-02T00:00:00Z",
            }),
        },
        Case {
            name: "freshdesk_list_companies",
            args: vec![
                ("page", json!(3)),
                ("per_page", json!(10)),
                ("updated_since", json!("2026-02-01T00:00:00Z")),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/companies"),
                vec![
                    ("page", "3"),
                    ("per_page", "10"),
                    ("updated_since", "2026-02-01T00:00:00Z"),
                ],
                None,
                200,
                json!([company]),
            )],
            expected: json!({
                "companies": [{
                    "id": 5,
                    "name": "Acme",
                    "description": "Customer",
                    "domains": ["acme.com", "acme.test"],
                    "note": "VIP",
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-02T00:00:00Z",
                }],
                "count": 1,
            }),
        },
        Case {
            name: "freshdesk_get_company",
            args: vec![("company_id", json!(5))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/companies/5"),
                vec![],
                None,
                200,
                company.clone(),
            )],
            expected: json!({
                "id": 5,
                "name": "Acme",
                "description": "Customer",
                "domains": ["acme.com", "acme.test"],
                "note": "VIP",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-02T00:00:00Z",
            }),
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

/// A mock that answers only the case's first request with `status`/`body`.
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
fn module_registers_all_17_actions() {
    let tools = freshdesk::tools();
    assert_eq!(tools.len(), 17);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "freshdesk_tool")
    );
}

#[tokio::test]
async fn every_action_returns_the_projected_payload_and_sends_the_upstream_request() {
    let cases = cases();
    assert_eq!(cases.len(), 17);

    for case in cases {
        let mock = success_mock(&case);
        let ctx = context(mock.clone(), KEY, DOMAIN);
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
async fn every_action_reports_missing_api_key_before_any_request() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone(), "", DOMAIN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, auth_error(), "auth error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_reports_missing_domain_before_any_request() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone(), KEY, "");
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, domain_error(), "domain error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_maps_401_403_404_and_429_to_the_upstream_dictionary() {
    for case in cases() {
        for (status, message) in [
            (401u16, "Unauthorized. Check your Freshdesk API key."),
            (403, "Forbidden. Check your Freshdesk permissions."),
            (404, "Not found."),
            (429, "Rate limited. Try again shortly."),
        ] {
            let mock = first_request_mock(&case, status, "ignored");
            let ctx = context(mock, KEY, DOMAIN);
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
async fn every_action_maps_other_statuses_to_the_truncated_api_error() {
    for case in cases() {
        let mock = first_request_mock(&case, 500, "boom");
        let ctx = context(mock, KEY, DOMAIN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Freshdesk API error 500: boom"}),
            "500 for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn api_error_text_is_truncated_to_500_characters() {
    let body = "é".repeat(600);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tickets/12"),
        500,
        body,
    ));
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_get_ticket")
        .call(args(&[("ticket_id", json!(12))]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    let prefix = "Freshdesk API error 500: ";
    assert!(error.starts_with(prefix), "unexpected payload: {value}");
    assert_eq!(error[prefix.len()..].chars().count(), 500);
}

#[tokio::test]
async fn every_action_maps_transport_failures_with_the_upstream_text() {
    for case in cases() {
        let request = &case.requests[0];
        let mock = Arc::new(MockHttpClient::new().with_timeout_for(request.method, &request.url));
        let ctx = context(mock, KEY, DOMAIN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Request to Freshdesk timed out"}),
            "timeout for {}",
            case.name
        );

        let mock = Arc::new(MockHttpClient::new().with_network_error_for(
            request.method,
            &request.url,
            "connection refused",
        ));
        let ctx = context(mock, KEY, DOMAIN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Freshdesk request failed: connection refused"}),
            "network for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn transport_errors_redact_the_api_key() {
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/tickets/12"),
        &format!("failed with {KEY} and {BASIC}"),
    ));
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_get_ticket")
        .call(args(&[("ticket_id", json!(12))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Freshdesk request failed: failed with [REDACTED] and [REDACTED]"})
    );
}

#[tokio::test]
async fn an_undecodable_success_body_reports_the_upstream_parse_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tickets/12"),
        200,
        "not json",
    ));
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_get_ticket")
        .call(args(&[("ticket_id", json!(12))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Failed to parse Freshdesk response"})
    );
}

#[tokio::test]
async fn update_ticket_without_updates_reads_then_posts_the_note() {
    let ticket = ticket();
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("/tickets/12"),
                200,
                ticket.to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &url("/tickets/12/notes"),
                201,
                json!({"id": 77}).to_string(),
            ),
    );
    let ctx = context(mock.clone(), KEY, DOMAIN);
    let value = tool("freshdesk_update_ticket")
        .call(
            args(&[("ticket_id", json!(12)), ("note", json!("on it"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, ticket_projection(&ticket));

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, url("/tickets/12"));
    assert_eq!(requests[1].method, HttpMethod::Post);
    assert_eq!(requests[1].url, url("/tickets/12/notes"));
    let body: Value =
        serde_json::from_str(requests[1].body.as_deref().expect("note body")).expect("JSON");
    assert_eq!(body, json!({"body": "on it", "private": true}));
}

#[tokio::test]
async fn update_ticket_attaches_a_note_error_without_failing_the_update() {
    let ticket = ticket();
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Put,
                &url("/tickets/12"),
                200,
                ticket.to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &url("/tickets/12/notes"),
                404,
                "Not found.",
            ),
    );
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_update_ticket")
        .call(
            args(&[
                ("ticket_id", json!(12)),
                ("status", json!(3)),
                ("note", json!("on it")),
            ]),
            &ctx,
        )
        .await;
    let mut expected = ticket_projection(&ticket);
    expected["note_error"] = json!("Not found.");
    assert_eq!(value, expected);
}

#[tokio::test]
async fn get_contact_can_resolve_by_email() {
    let contact = contact();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/contacts"),
        200,
        json!([contact]).to_string(),
    ));
    let ctx = context(mock.clone(), KEY, DOMAIN);
    let value = tool("freshdesk_get_contact")
        .call(args(&[("email", json!("ana@example.com"))]), &ctx)
        .await;
    assert_eq!(value, contact_projection(&contact));
    assert_eq!(mock.requests()[0].query, q(&[("email", "ana@example.com")]));

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/contacts"),
        200,
        "[]",
    ));
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_get_contact")
        .call(args(&[("email", json!("missing@example.com"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Contact not found"}));
}

#[tokio::test]
async fn long_descriptions_and_conversation_bodies_are_truncated_by_character() {
    let long = format!("start-{}", "é".repeat(600));
    let expected = long.chars().take(500).collect::<String>();
    let mut ticket = ticket();
    ticket["description"] = json!(long);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tickets"),
        200,
        json!([ticket]).to_string(),
    ));
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_list_tickets").call(Map::new(), &ctx).await;
    assert_eq!(value["tickets"][0]["description"], json!(expected));

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tickets/12/conversations"),
        200,
        json!([{"id": 2, "body_text": long}]).to_string(),
    ));
    let ctx = context(mock, KEY, DOMAIN);
    let value = tool("freshdesk_list_ticket_conversations")
        .call(args(&[("ticket_id", json!(12))]), &ctx)
        .await;
    assert_eq!(value["conversations"][0]["body_text"], json!(expected));
}

#[tokio::test]
async fn missing_or_empty_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), KEY, DOMAIN);
    let checks = [
        (
            "freshdesk_filter_tickets",
            args(&[("query", json!(""))]),
            "query is required",
        ),
        (
            "freshdesk_list_ticket_conversations",
            args(&[("ticket_id", json!(0))]),
            "ticket_id is required",
        ),
        ("freshdesk_get_ticket", Map::new(), "ticket_id is required"),
        (
            "freshdesk_create_ticket",
            args(&[
                ("email", json!("a@b.c")),
                ("subject", json!("")),
                ("description", json!("d")),
            ]),
            "email, subject, and description are required",
        ),
        (
            "freshdesk_update_ticket",
            args(&[("ticket_id", json!(12))]),
            "At least one field (status, priority, tags, note) is required",
        ),
        (
            "freshdesk_add_ticket_reply",
            args(&[("ticket_id", json!(12)), ("body", json!(""))]),
            "body is required",
        ),
        (
            "freshdesk_get_contact",
            Map::new(),
            "contact_id or email is required",
        ),
        (
            "freshdesk_create_contact",
            args(&[("email", json!(""))]),
            "email is required",
        ),
        (
            "freshdesk_update_contact",
            args(&[("contact_id", json!(7))]),
            "At least one field (name, email, phone, company_id) is required",
        ),
        (
            "freshdesk_get_agent",
            args(&[("agent_id", json!(0))]),
            "agent_id is required",
        ),
        ("freshdesk_get_group", Map::new(), "group_id is required"),
        (
            "freshdesk_get_company",
            args(&[("company_id", json!(0))]),
            "company_id is required",
        ),
    ];
    for (name, arguments, message) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": message}), "validation for {name}");
    }
    assert!(mock.requests().is_empty());
}
