//! Behaviour parity for the Pipedrive module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order (api_token first), body order and timeout,
//! and an error path (credential guard, argument guards, status table,
//! `success: false`, timeouts and token redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::pipedrive::{self, DEFAULT_API_BASE};

const TOKEN: &str = "pd-token";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    pipedrive::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("pipedrive", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("pipedrive", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn base() -> String {
    pipedrive::base_url()
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut values = vec![("api_token".to_string(), TOKEN.to_string())];
    values.extend(
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
    );
    values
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
    assert!(request.headers.is_empty(), "headers for {target}");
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
    for registered in pipedrive::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "PIPEDRIVE_API_TOKEN not set",
                "help": "Get your API token from Pipedrive Settings > Personal preferences > API",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[test]
fn base_url_normalises_the_domain_like_upstream() {
    assert_eq!(pipedrive::base_url_for(None), DEFAULT_API_BASE);
    assert_eq!(pipedrive::base_url_for(Some("")), DEFAULT_API_BASE);
    assert_eq!(
        pipedrive::base_url_for(Some("acme.pipedrive.com")),
        "https://acme.pipedrive.com/api/v1"
    );
    assert_eq!(
        pipedrive::base_url_for(Some("https://acme.pipedrive.com/")),
        "https://acme.pipedrive.com/api/v1"
    );
    assert_eq!(
        pipedrive::base_url_for(Some("http://acme.pipedrive.com")),
        "http://acme.pipedrive.com/api/v1"
    );
}

#[tokio::test]
async fn list_deals_success_projects_deals() {
    let response = json!({
        "success": true,
        "data": [{
            "id": 1,
            "title": "Big deal",
            "value": 5000,
            "currency": "USD",
            "status": "open",
            "person_id": {"name": "Alice"},
            "org_id": null,
            "stage_id": 3,
            "add_time": "2024-01-01",
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/deals", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_list_deals").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "deals": [{
                "id": 1,
                "title": "Big deal",
                "value": 5000,
                "currency": "USD",
                "status": "open",
                "person_name": "Alice",
                "org_name": "",
                "stage_id": 3,
                "add_time": "2024-01-01",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/deals", base()),
        query(&[("status", "open"), ("limit", "50"), ("start", "0")]),
        None,
    );
}

#[tokio::test]
async fn get_deal_success_projects_details() {
    let response = json!({
        "success": true,
        "data": {
            "id": 7,
            "title": "Renewal",
            "value": 10.5,
            "currency": "EUR",
            "status": "won",
            "person_id": {"name": "Bob"},
            "org_id": {"name": "Acme"},
            "stage_id": 2,
            "pipeline_id": 1,
            "expected_close_date": "2024-02-01",
            "probability": 80,
            "add_time": "2024-01-01",
            "won_time": "2024-01-02",
            "lost_time": "",
            "lost_reason": "",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/deals/7", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_get_deal")
        .call(args(&[("deal_id", json!(7))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 7,
            "title": "Renewal",
            "value": 10.5,
            "currency": "EUR",
            "status": "won",
            "person_name": "Bob",
            "org_name": "Acme",
            "stage_id": 2,
            "pipeline_id": 1,
            "expected_close_date": "2024-02-01",
            "probability": 80,
            "add_time": "2024-01-01",
            "won_time": "2024-01-02",
            "lost_time": "",
            "lost_reason": "",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/deals/7", base()),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_deal_success_orders_the_body() {
    let response = json!({"success": true, "data": {"id": 9, "title": "New"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{}/deals", base()),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_create_deal")
        .call(
            args(&[
                ("title", json!("New")),
                ("value", json!(100.5)),
                ("currency", json!("EUR")),
                ("person_id", json!(3)),
                ("org_id", json!(4)),
                ("stage_id", json!(5)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": 9, "title": "New", "status": "created"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{}/deals", base()),
        query(&[]),
        Some(json!({
            "title": "New",
            "value": 100.5,
            "currency": "EUR",
            "person_id": 3,
            "org_id": 4,
            "stage_id": 5,
        })),
    );
}

#[tokio::test]
async fn list_persons_success_projects_contacts() {
    let response = json!({
        "success": true,
        "data": [{
            "id": 1,
            "name": "Alice",
            "email": [{"value": "a@example.com"}],
            "phone": [],
            "org_id": {"name": "Acme"},
            "open_deals_count": 2,
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/persons", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_list_persons")
        .call(args(&[("limit", json!(10)), ("start", json!(5))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "persons": [{
                "id": 1,
                "name": "Alice",
                "email": "a@example.com",
                "phone": "",
                "org_name": "Acme",
                "open_deals_count": 2,
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/persons", base()),
        query(&[("limit", "10"), ("start", "5")]),
        None,
    );
}

#[tokio::test]
async fn search_persons_success_clamps_limit_and_projects() {
    let response = json!({
        "success": true,
        "data": {"items": [{
            "item": {
                "id": 1,
                "name": "Alice",
                "emails": ["a@example.com"],
                "phones": ["555"],
                "organization": {"name": "Acme"},
            }
        }]},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/persons/search", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_search_persons")
        .call(
            args(&[("query", json!("Alice")), ("limit", json!(500))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "Alice",
            "results": [{
                "id": 1,
                "name": "Alice",
                "email": "a@example.com",
                "phone": "555",
                "org_name": "Acme",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/persons/search", base()),
        query(&[("term", "Alice"), ("limit", "100")]),
        None,
    );
}

#[tokio::test]
async fn list_organizations_success_projects() {
    let response = json!({
        "success": true,
        "data": [{
            "id": 1,
            "name": "Acme",
            "address": "1 Main St",
            "open_deals_count": 3,
            "people_count": 4,
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/organizations", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_list_organizations")
        .call(args(&[]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "organizations": [{
                "id": 1,
                "name": "Acme",
                "address": "1 Main St",
                "open_deals_count": 3,
                "people_count": 4,
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/organizations", base()),
        query(&[("limit", "50"), ("start", "0")]),
        None,
    );
}

#[tokio::test]
async fn list_activities_success_truncates_note_at_200_chars() {
    let note = "é".repeat(250);
    let response = json!({
        "success": true,
        "data": [{
            "id": 1,
            "subject": "Call",
            "type": "call",
            "done": true,
            "due_date": "2024-01-01",
            "due_time": "10:00",
            "deal_title": "Deal",
            "person_name": "Alice",
            "org_name": "Acme",
            "note": note,
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/activities", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_list_activities")
        .call(
            args(&[("done", json!("1")), ("activity_type", json!("call"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "activities": [{
                "id": 1,
                "subject": "Call",
                "type": "call",
                "done": true,
                "due_date": "2024-01-01",
                "due_time": "10:00",
                "deal_title": "Deal",
                "person_name": "Alice",
                "org_name": "Acme",
                "note": "é".repeat(200),
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/activities", base()),
        query(&[
            ("limit", "50"),
            ("start", "0"),
            ("done", "1"),
            ("type", "call"),
        ]),
        None,
    );
}

#[tokio::test]
async fn list_pipelines_success_projects() {
    let response = json!({
        "success": true,
        "data": [{
            "id": 1,
            "name": "Sales",
            "active": true,
            "deal_probability": true,
            "order_nr": 1,
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/pipelines", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_list_pipelines").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "pipelines": [{
                "id": 1,
                "name": "Sales",
                "active": true,
                "deal_probability": true,
                "order_nr": 1,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/pipelines", base()),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_stages_success_filters_by_pipeline() {
    let response = json!({
        "success": true,
        "data": [{
            "id": 1,
            "name": "Lead",
            "pipeline_id": 3,
            "order_nr": 2,
            "active_flag": true,
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{}/stages", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_list_stages")
        .call(args(&[("pipeline_id", json!(3))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "stages": [{
                "id": 1,
                "name": "Lead",
                "pipeline_id": 3,
                "order_nr": 2,
                "active_flag": true,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{}/stages", base()),
        query(&[("pipeline_id", "3")]),
        None,
    );
}

#[tokio::test]
async fn add_note_success_orders_the_body() {
    let response = json!({"success": true, "data": {"id": 11}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{}/notes", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_add_note")
        .call(
            args(&[
                ("content", json!("hello")),
                ("deal_id", json!(1)),
                ("org_id", json!(2)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": 11, "status": "created"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{}/notes", base()),
        query(&[]),
        Some(json!({"content": "hello", "deal_id": 1, "org_id": 2})),
    );
}

#[tokio::test]
async fn update_deal_success_orders_the_body() {
    let response = json!({
        "success": true,
        "data": {"id": 7, "title": "Updated", "status": "won"},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &format!("{}/deals/7", base()),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_update_deal")
        .call(
            args(&[
                ("deal_id", json!(7)),
                ("title", json!("Updated")),
                ("value", json!(12.5)),
                ("currency", json!("USD")),
                ("status", json!("won")),
                ("stage_id", json!(2)),
                ("expected_close_date", json!("2024-03-01")),
                ("lost_reason", json!("")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": 7,
            "title": "Updated",
            "status": "won",
            "result": "updated",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &format!("{}/deals/7", base()),
        query(&[]),
        Some(json!({
            "title": "Updated",
            "value": 12.5,
            "currency": "USD",
            "status": "won",
            "stage_id": 2,
            "expected_close_date": "2024-03-01",
        })),
    );
}

#[tokio::test]
async fn create_person_success_builds_contact_arrays() {
    let response = json!({"success": true, "data": {"id": 2, "name": "Bob"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{}/persons", base()),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_create_person")
        .call(
            args(&[
                ("name", json!("Bob")),
                ("email", json!("b@example.com")),
                ("phone", json!("555")),
                ("org_id", json!(4)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": 2, "name": "Bob", "status": "created"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{}/persons", base()),
        query(&[]),
        Some(json!({
            "name": "Bob",
            "email": [{"value": "b@example.com", "primary": true, "label": "work"}],
            "phone": [{"value": "555", "primary": true, "label": "work"}],
            "org_id": 4,
        })),
    );
}

#[tokio::test]
async fn create_activity_success_orders_the_body() {
    let response = json!({
        "success": true,
        "data": {"id": 5, "subject": "Call", "type": "call"},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{}/activities", base()),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("pipedrive_create_activity")
        .call(
            args(&[
                ("subject", json!("Call")),
                ("activity_type", json!("call")),
                ("due_date", json!("2024-01-01")),
                ("due_time", json!("10:00")),
                ("deal_id", json!(1)),
                ("person_id", json!(2)),
                ("org_id", json!(3)),
                ("note", json!("n")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"id": 5, "subject": "Call", "type": "call", "status": "created"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{}/activities", base()),
        query(&[]),
        Some(json!({
            "subject": "Call",
            "type": "call",
            "due_date": "2024-01-01",
            "due_time": "10:00",
            "deal_id": 1,
            "person_id": 2,
            "org_id": 3,
            "note": "n",
        })),
    );
}

#[tokio::test]
async fn status_table_and_success_false_match_upstream() {
    async fn call(method: HttpMethod, endpoint: &str, status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            method,
            &format!("{}/{endpoint}", base()),
            status,
            body,
        ));
        let ctx = context(mock);
        match endpoint {
            "deals" if method == HttpMethod::Get => {
                tool("pipedrive_list_deals").call(args(&[]), &ctx).await
            }
            "deals" if method == HttpMethod::Post => {
                tool("pipedrive_create_deal")
                    .call(args(&[("title", json!("x"))]), &ctx)
                    .await
            }
            "deals/7" if method == HttpMethod::Get => {
                tool("pipedrive_get_deal")
                    .call(args(&[("deal_id", json!(7))]), &ctx)
                    .await
            }
            "deals/7" => {
                tool("pipedrive_update_deal")
                    .call(args(&[("deal_id", json!(7)), ("title", json!("x"))]), &ctx)
                    .await
            }
            _ => {
                tool("pipedrive_get_deal")
                    .call(args(&[("deal_id", json!(7))]), &ctx)
                    .await
            }
        }
    }

    assert_eq!(
        call(HttpMethod::Get, "deals", 401, "{}").await,
        json!({"error": "Unauthorized. Check your PIPEDRIVE_API_TOKEN."})
    );
    assert_eq!(
        call(HttpMethod::Get, "deals/7", 404, "{}").await,
        json!({"error": "Not found"})
    );
    assert_eq!(
        call(HttpMethod::Get, "deals", 500, "boom").await,
        json!({"error": "Pipedrive API error 500: boom"})
    );
    assert_eq!(
        call(HttpMethod::Get, "deals", 200, r#"{"success": false}"#).await,
        json!({"error": "Unknown Pipedrive error"})
    );
    assert_eq!(
        call(HttpMethod::Post, "deals", 200, r#"{"success": false}"#).await,
        json!({"error": "Failed to create deal"})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("pipedrive_get_deal")
            .call(args(&[("deal_id", json!(0))]), &ctx)
            .await,
        json!({"error": "deal_id is required"})
    );
    assert_eq!(
        tool("pipedrive_create_deal")
            .call(args(&[("title", json!(""))]), &ctx)
            .await,
        json!({"error": "title is required"})
    );
    assert_eq!(
        tool("pipedrive_search_persons")
            .call(args(&[("query", json!(""))]), &ctx)
            .await,
        json!({"error": "query is required"})
    );
    assert_eq!(
        tool("pipedrive_add_note")
            .call(args(&[("content", json!(""))]), &ctx)
            .await,
        json!({"error": "content is required"})
    );
    assert_eq!(
        tool("pipedrive_add_note")
            .call(args(&[("content", json!("hello"))]), &ctx)
            .await,
        json!({"error": "At least one of deal_id, person_id, or org_id is required"})
    );
    assert_eq!(
        tool("pipedrive_update_deal")
            .call(args(&[("deal_id", json!(7))]), &ctx)
            .await,
        json!({"error": "At least one field to update is required"})
    );
    assert_eq!(
        tool("pipedrive_create_person")
            .call(args(&[("name", json!(""))]), &ctx)
            .await,
        json!({"error": "name is required"})
    );
    assert_eq!(
        tool("pipedrive_create_activity")
            .call(args(&[("subject", json!(""))]), &ctx)
            .await,
        json!({"error": "subject is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &format!("{}/deals", base())),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("pipedrive_list_deals").call(args(&[]), &ctx).await,
        json!({"error": "Request to Pipedrive timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{}/deals", base()),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("pipedrive_list_deals").call(args(&[]), &ctx).await,
        json!({"error": "Pipedrive request failed: connection failed for [REDACTED]"})
    );
}
