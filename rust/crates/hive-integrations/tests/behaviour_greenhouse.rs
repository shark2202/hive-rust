//! Behaviour parity for the Greenhouse module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, headers (Basic auth and `On-Behalf-Of`),
//! body order and timeout, and an error path (credential guard, argument
//! guards, status table, timeouts and token redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::greenhouse::{self, API_BASE};

const TOKEN: &str = "tok";
const BASIC: &str = "Basic dG9rOg==";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    greenhouse::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("greenhouse_token", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("greenhouse_token", "")])),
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

fn get_headers() -> Vec<(String, String)> {
    vec![("Authorization".to_string(), BASIC.to_string())]
}

fn post_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), BASIC.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("On-Behalf-Of".to_string(), String::new()),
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
    let headers = match method {
        HttpMethod::Get => get_headers(),
        _ => post_headers(),
    };
    assert_eq!(request.headers, headers, "headers for {target}");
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
    for registered in greenhouse::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "GREENHOUSE_API_TOKEN not set",
                "help": "Get your API key from Greenhouse: Configure > Dev Center > API Credential Management",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_jobs_success_clamps_and_projects() {
    let response = json!([{
        "id": 1,
        "name": "Engineer",
        "status": "open",
        "departments": [{"name": "Eng"}],
        "offices": [{"name": "SF"}],
        "created_at": "c",
        "updated_at": "u",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/jobs"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_list_jobs")
        .call(
            args(&[
                ("status", json!("open")),
                ("per_page", json!(1000)),
                ("page", json!(0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "jobs": [{
                "id": 1,
                "name": "Engineer",
                "status": "open",
                "departments": ["Eng"],
                "offices": ["SF"],
                "created_at": "c",
                "updated_at": "u",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/jobs"),
        query(&[("per_page", "500"), ("page", "1"), ("status", "open")]),
        None,
    );
}

#[tokio::test]
async fn get_job_success_projects_openings() {
    let response = json!({
        "id": 1,
        "name": "Engineer",
        "status": "open",
        "confidential": true,
        "departments": [{"name": "Eng"}],
        "offices": [{"name": "SF"}],
        "openings": [{"id": 2, "status": "open"}],
        "created_at": "c",
        "updated_at": "u",
        "notes": "n",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/jobs/1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_get_job")
        .call(args(&[("job_id", json!(1))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 1,
            "name": "Engineer",
            "status": "open",
            "confidential": true,
            "departments": ["Eng"],
            "offices": ["SF"],
            "openings": [{"id": 2, "status": "open"}],
            "created_at": "c",
            "updated_at": "u",
            "notes": "n",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/jobs/1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_candidates_success_orders_filters() {
    let response = json!([{
        "id": 1,
        "first_name": "Ada",
        "last_name": "Lovelace",
        "company": "Acme",
        "title": "Engineer",
        "tags": ["senior"],
        "application_ids": [2],
        "created_at": "c",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/candidates"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_list_candidates")
        .call(
            args(&[("job_id", json!(1)), ("email", json!("a@example.com"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "candidates": [{
                "id": 1,
                "first_name": "Ada",
                "last_name": "Lovelace",
                "company": "Acme",
                "title": "Engineer",
                "tags": ["senior"],
                "application_ids": [2],
                "created_at": "c",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/candidates"),
        query(&[
            ("per_page", "50"),
            ("page", "1"),
            ("job_id", "1"),
            ("email", "a@example.com"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_candidate_success_projects_contacts() {
    let response = json!({
        "id": 1,
        "first_name": "Ada",
        "last_name": "Lovelace",
        "company": "Acme",
        "title": "Engineer",
        "email_addresses": [{"value": "a@example.com"}],
        "phone_numbers": [{"value": "+1555"}],
        "tags": ["senior"],
        "application_ids": [2],
        "created_at": "c",
        "updated_at": "u",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/candidates/1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_get_candidate")
        .call(args(&[("candidate_id", json!(1))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 1,
            "first_name": "Ada",
            "last_name": "Lovelace",
            "company": "Acme",
            "title": "Engineer",
            "emails": ["a@example.com"],
            "phones": ["+1555"],
            "tags": ["senior"],
            "application_ids": [2],
            "created_at": "c",
            "updated_at": "u",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/candidates/1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_applications_success_projects() {
    let response = json!([{
        "id": 1,
        "candidate_id": 2,
        "status": "active",
        "current_stage": {"name": "Screen"},
        "jobs": [{"name": "Engineer"}],
        "applied_at": "a",
        "last_activity_at": "l",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/applications"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_list_applications")
        .call(
            args(&[("job_id", json!(1)), ("status", json!("active"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "applications": [{
                "id": 1,
                "candidate_id": 2,
                "status": "active",
                "current_stage": "Screen",
                "jobs": ["Engineer"],
                "applied_at": "a",
                "last_activity_at": "l",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/applications"),
        query(&[
            ("per_page", "50"),
            ("page", "1"),
            ("job_id", "1"),
            ("status", "active"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_application_success_projects_answers() {
    let response = json!({
        "id": 1,
        "candidate_id": 2,
        "status": "active",
        "current_stage": {"name": "Screen"},
        "source": {"public_name": "Referral"},
        "jobs": [{"name": "Engineer"}],
        "answers": [{"question": "Why?", "answer": "Because"}],
        "applied_at": "a",
        "rejected_at": null,
        "last_activity_at": "l",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/applications/1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_get_application")
        .call(args(&[("application_id", json!(1))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 1,
            "candidate_id": 2,
            "status": "active",
            "current_stage": "Screen",
            "source": "Referral",
            "jobs": ["Engineer"],
            "answers": [{"question": "Why?", "answer": "Because"}],
            "applied_at": "a",
            "rejected_at": null,
            "last_activity_at": "l",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/applications/1"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_offers_success_uses_the_application_path() {
    let response = json!([{
        "id": 1,
        "application_id": 5,
        "version": 2,
        "status": "sent",
        "starts_at": "s",
        "created_at": "c",
        "updated_at": "u",
        "sent_at": "sent",
        "resolved_at": null,
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/applications/5/offers"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_list_offers")
        .call(args(&[("application_id", json!(5))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "offers": [{
                "id": 1,
                "application_id": 5,
                "version": 2,
                "status": "sent",
                "starts_at": "s",
                "created_at": "c",
                "updated_at": "u",
                "sent_at": "sent",
                "resolved_at": null,
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/applications/5/offers"),
        query(&[("per_page", "50"), ("page", "1")]),
        None,
    );
}

#[tokio::test]
async fn list_offers_without_application_uses_the_global_path() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/offers"),
        200,
        "[]",
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_list_offers").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"offers": [], "count": 0}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/offers"),
        query(&[("per_page", "50"), ("page", "1")]),
        None,
    );
}

#[tokio::test]
async fn add_candidate_note_success_orders_the_body() {
    let response = json!({
        "id": 9,
        "body": "hi",
        "visibility": "public",
        "created_at": "c",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/candidates/1/activity_feed/notes"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_add_candidate_note")
        .call(
            args(&[("candidate_id", json!(1)), ("body", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": 9,
            "body": "hi",
            "visibility": "public",
            "created_at": "c",
            "status": "created",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/candidates/1/activity_feed/notes"),
        query(&[]),
        Some(json!({"body": "hi", "visibility": "public"})),
    );
}

#[tokio::test]
async fn list_scorecards_success_projects() {
    let response = json!([{
        "id": 1,
        "interviewer": {"name": "Ada", "id": 2},
        "overall_recommendation": "yes",
        "submitted_at": "s",
        "interview": {"name": "Onsite"},
        "created_at": "c",
        "updated_at": "u",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/applications/5/scorecards"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("greenhouse_list_scorecards")
        .call(args(&[("application_id", json!(5))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "scorecards": [{
                "id": 1,
                "interviewer_name": "Ada",
                "interviewer_id": 2,
                "overall_recommendation": "yes",
                "submitted_at": "s",
                "interview": "Onsite",
                "created_at": "c",
                "updated_at": "u",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/applications/5/scorecards"),
        query(&[("per_page", "50"), ("page", "1")]),
        None,
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn get_call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("/jobs"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("greenhouse_list_jobs").call(args(&[]), &ctx).await
    }

    assert_eq!(
        get_call(401, "{}").await,
        json!({"error": "Unauthorized. Check your Greenhouse API token."})
    );
    assert_eq!(
        get_call(403, "{}").await,
        json!({"error": "Forbidden. Your API key may lack the required permissions."})
    );
    assert_eq!(
        get_call(404, "{}").await,
        json!({"error": "Resource not found."})
    );
    assert_eq!(
        get_call(429, "{}").await,
        json!({"error": "Rate limited. Try again shortly."})
    );
    assert_eq!(
        get_call(500, "boom").await,
        json!({"error": "Greenhouse API error 500: boom"})
    );

    // POST does not special-case 404.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/candidates/1/activity_feed/notes"),
        404,
        "{}",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("greenhouse_add_candidate_note")
            .call(
                args(&[("candidate_id", json!(1)), ("body", json!("hi"))]),
                &ctx,
            )
            .await,
        json!({"error": "Greenhouse API error 404: {}"})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("greenhouse_get_job")
            .call(args(&[("job_id", json!(0))]), &ctx)
            .await,
        json!({"error": "job_id is required"})
    );
    assert_eq!(
        tool("greenhouse_get_candidate")
            .call(args(&[("candidate_id", json!(0))]), &ctx)
            .await,
        json!({"error": "candidate_id is required"})
    );
    assert_eq!(
        tool("greenhouse_get_application")
            .call(args(&[("application_id", json!(0))]), &ctx)
            .await,
        json!({"error": "application_id is required"})
    );
    assert_eq!(
        tool("greenhouse_add_candidate_note")
            .call(
                args(&[("candidate_id", json!(1)), ("body", json!(""))]),
                &ctx,
            )
            .await,
        json!({"error": "candidate_id and body are required"})
    );
    assert_eq!(
        tool("greenhouse_list_scorecards")
            .call(args(&[("application_id", json!(0))]), &ctx)
            .await,
        json!({"error": "application_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("/jobs")));
    let ctx = context(mock);
    assert_eq!(
        tool("greenhouse_list_jobs").call(args(&[]), &ctx).await,
        json!({"error": "Request to Greenhouse timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/jobs"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("greenhouse_list_jobs").call(args(&[]), &ctx).await,
        json!({"error": "Greenhouse request failed: connection failed for [REDACTED]"})
    );
}
