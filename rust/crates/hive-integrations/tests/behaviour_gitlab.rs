//! Behaviour parity for the GitLab module (TOOL-04).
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
use hive_integrations::tools::gitlab::{self, DEFAULT_URL};

const TOKEN: &str = "gitlab-token";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    gitlab::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("gitlab_token", TOKEN),
            ("gitlab_url", ""),
        ])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("gitlab_token", ""),
            ("gitlab_url", ""),
        ])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(path: &str) -> String {
    format!("{DEFAULT_URL}/api/v4{path}")
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn get_headers() -> Vec<(String, String)> {
    vec![("PRIVATE-TOKEN".to_string(), TOKEN.to_string())]
}

fn write_headers() -> Vec<(String, String)> {
    vec![
        ("PRIVATE-TOKEN".to_string(), TOKEN.to_string()),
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
    let headers = match method {
        HttpMethod::Get => get_headers(),
        _ => write_headers(),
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
    for registered in gitlab::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "GITLAB_TOKEN not set",
                "help": "Create a personal access token at https://gitlab.com/-/user_settings/personal_access_tokens",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_projects_success_clamps_and_projects() {
    let response = json!([{
        "id": 1,
        "name": "Launch",
        "path_with_namespace": "acme/launch",
        "description": "x".repeat(250),
        "visibility": "private",
        "default_branch": "main",
        "web_url": "https://gitlab.com/acme/launch",
        "star_count": 3,
        "last_activity_at": "2024-01-01",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_list_projects")
        .call(
            args(&[
                ("search", json!("launch")),
                ("owned", json!(true)),
                ("per_page", json!(500)),
                ("page", json!(0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "projects": [{
                "id": 1,
                "name": "Launch",
                "path_with_namespace": "acme/launch",
                "description": "x".repeat(200),
                "visibility": "private",
                "default_branch": "main",
                "web_url": "https://gitlab.com/acme/launch",
                "star_count": 3,
                "last_activity_at": "2024-01-01",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/projects"),
        query(&[
            ("per_page", "100"),
            ("page", "1"),
            ("membership", "true"),
            ("search", "launch"),
            ("owned", "true"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_project_success_projects_statistics() {
    let response = json!({
        "id": 1,
        "name": "Launch",
        "path_with_namespace": "acme/launch",
        "description": "desc",
        "visibility": "public",
        "default_branch": "main",
        "web_url": "u",
        "star_count": 2,
        "forks_count": 4,
        "open_issues_count": 5,
        "statistics": {"commit_count": 9},
        "created_at": "c",
        "last_activity_at": "l",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects/1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_get_project")
        .call(args(&[("project_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": 1,
            "name": "Launch",
            "path_with_namespace": "acme/launch",
            "description": "desc",
            "visibility": "public",
            "default_branch": "main",
            "web_url": "u",
            "star_count": 2,
            "forks_count": 4,
            "open_issues_count": 5,
            "commit_count": 9,
            "created_at": "c",
            "last_activity_at": "l",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/projects/1"),
        query(&[("statistics", "true")]),
        None,
    );
}

#[tokio::test]
async fn list_issues_success_projects() {
    let response = json!([{
        "iid": 2,
        "title": "Crash",
        "state": "opened",
        "labels": ["bug"],
        "assignees": [{"username": "alice"}],
        "author": {"username": "bob"},
        "created_at": "c",
        "updated_at": "u",
        "web_url": "w",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects/1/issues"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_list_issues")
        .call(
            args(&[
                ("project_id", json!("1")),
                ("labels", json!("bug")),
                ("search", json!("crash")),
                ("page", json!(2)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "issues": [{
                "iid": 2,
                "title": "Crash",
                "state": "opened",
                "labels": ["bug"],
                "assignees": ["alice"],
                "author": "bob",
                "created_at": "c",
                "updated_at": "u",
                "web_url": "w",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/projects/1/issues"),
        query(&[
            ("state", "opened"),
            ("per_page", "20"),
            ("page", "2"),
            ("labels", "bug"),
            ("search", "crash"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_issue_success_truncates_description() {
    let response = json!({
        "iid": 2,
        "title": "Crash",
        "description": "é".repeat(1100),
        "state": "opened",
        "labels": ["bug"],
        "assignees": [{"username": "alice"}],
        "author": {"username": "bob"},
        "milestone": {"title": "v1"},
        "due_date": "2024-01-01",
        "web_url": "w",
        "created_at": "c",
        "updated_at": "u",
        "closed_at": null,
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects/1/issues/2"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_get_issue")
        .call(
            args(&[("project_id", json!("1")), ("issue_iid", json!(2))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "iid": 2,
            "title": "Crash",
            "description": "é".repeat(1000),
            "state": "opened",
            "labels": ["bug"],
            "assignees": ["alice"],
            "author": "bob",
            "milestone": "v1",
            "due_date": "2024-01-01",
            "web_url": "w",
            "created_at": "c",
            "updated_at": "u",
            "closed_at": null,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/projects/1/issues/2"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_issue_success_parses_assignee_ids() {
    let response = json!({"iid": 2, "title": "New", "web_url": "w"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/projects/1/issues"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_create_issue")
        .call(
            args(&[
                ("project_id", json!("1")),
                ("title", json!("New")),
                ("description", json!("body")),
                ("labels", json!("bug")),
                ("assignee_ids", json!("3, 4")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"iid": 2, "title": "New", "web_url": "w", "status": "created"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/projects/1/issues"),
        query(&[]),
        Some(json!({
            "title": "New",
            "description": "body",
            "labels": "bug",
            "assignee_ids": [3, 4],
        })),
    );
}

#[tokio::test]
async fn list_merge_requests_success_projects() {
    let response = json!([{
        "iid": 3,
        "title": "Feature",
        "state": "opened",
        "source_branch": "feat",
        "target_branch": "main",
        "author": {"username": "alice"},
        "web_url": "w",
        "created_at": "c",
        "updated_at": "u",
    }]);
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects/1/merge_requests"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_list_merge_requests")
        .call(args(&[("project_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "merge_requests": [{
                "iid": 3,
                "title": "Feature",
                "state": "opened",
                "source_branch": "feat",
                "target_branch": "main",
                "author": "alice",
                "web_url": "w",
                "created_at": "c",
                "updated_at": "u",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/projects/1/merge_requests"),
        query(&[("state", "opened"), ("per_page", "20"), ("page", "1")]),
        None,
    );
}

#[tokio::test]
async fn update_issue_success_orders_the_body() {
    let response = json!({"iid": 2, "title": "Updated", "state": "closed", "web_url": "w"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("/projects/1/issues/2"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_update_issue")
        .call(
            args(&[
                ("project_id", json!("1")),
                ("issue_iid", json!(2)),
                ("title", json!("Updated")),
                ("state_event", json!("close")),
                ("labels", json!("bug")),
                ("assignee_ids", json!("5")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "iid": 2,
            "title": "Updated",
            "state": "closed",
            "web_url": "w",
            "status": "updated",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &url("/projects/1/issues/2"),
        query(&[]),
        Some(json!({
            "title": "Updated",
            "state_event": "close",
            "labels": "bug",
            "assignee_ids": [5],
        })),
    );
}

#[tokio::test]
async fn get_merge_request_success_projects() {
    let response = json!({
        "iid": 3,
        "title": "Feature",
        "description": "body",
        "state": "opened",
        "source_branch": "feat",
        "target_branch": "main",
        "author": {"username": "alice"},
        "reviewers": [{"username": "bob"}],
        "merge_status": "can_be_merged",
        "has_conflicts": false,
        "changes_count": "2",
        "web_url": "w",
        "created_at": "c",
        "updated_at": "u",
        "merged_at": null,
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects/1/merge_requests/3"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_get_merge_request")
        .call(
            args(&[("project_id", json!("1")), ("merge_request_iid", json!(3))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "iid": 3,
            "title": "Feature",
            "description": "body",
            "state": "opened",
            "source_branch": "feat",
            "target_branch": "main",
            "author": "alice",
            "reviewers": ["bob"],
            "merge_status": "can_be_merged",
            "has_conflicts": false,
            "changes_count": "2",
            "web_url": "w",
            "created_at": "c",
            "updated_at": "u",
            "merged_at": null,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/projects/1/merge_requests/3"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn create_merge_request_note_success_truncates_body() {
    let response = json!({
        "id": 9,
        "body": "é".repeat(600),
        "author": {"username": "alice"},
        "created_at": "c",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/projects/1/merge_requests/3/notes"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gitlab_create_merge_request_note")
        .call(
            args(&[
                ("project_id", json!("1")),
                ("merge_request_iid", json!(3)),
                ("body", json!("hello")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": 9,
            "body": "é".repeat(500),
            "author": "alice",
            "created_at": "c",
            "status": "created",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/projects/1/merge_requests/3/notes"),
        query(&[]),
        Some(json!({"body": "hello"})),
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn get_call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("/projects"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("gitlab_list_projects").call(args(&[]), &ctx).await
    }

    assert_eq!(
        get_call(401, "{}").await,
        json!({"error": "Unauthorized. Check your GitLab token."})
    );
    assert_eq!(
        get_call(403, "{}").await,
        json!({"error": "Forbidden. Insufficient permissions."})
    );
    assert_eq!(get_call(404, "{}").await, json!({"error": "Not found."}));
    assert_eq!(
        get_call(429, "{}").await,
        json!({"error": "Rate limited. Try again shortly."})
    );
    assert_eq!(
        get_call(500, "boom").await,
        json!({"error": "GitLab API error 500: boom"})
    );

    // POST does not special-case 404; PUT does.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/projects/1/issues"),
        404,
        "{}",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("gitlab_create_issue")
            .call(
                args(&[("project_id", json!("1")), ("title", json!("t"))]),
                &ctx,
            )
            .await,
        json!({"error": "GitLab API error 404: {}"})
    );
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("/projects/1/issues/2"),
        404,
        "{}",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("gitlab_update_issue")
            .call(
                args(&[
                    ("project_id", json!("1")),
                    ("issue_iid", json!(2)),
                    ("title", json!("t")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "Not found."})
    );
}

#[tokio::test]
async fn malformed_responses_return_unexpected_format() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/projects/1"),
        200,
        "[]",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("gitlab_get_project")
            .call(args(&[("project_id", json!("1"))]), &ctx)
            .await,
        json!({"error": "Unexpected response format"})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    for name in [
        "gitlab_get_project",
        "gitlab_list_issues",
        "gitlab_create_issue",
        "gitlab_list_merge_requests",
    ] {
        let value = tool(name)
            .call(args(&[("project_id", json!(""))]), &ctx)
            .await;
        assert!(value.get("error").is_some(), "project_id guard for {name}");
    }
    assert_eq!(
        tool("gitlab_get_issue")
            .call(
                args(&[("project_id", json!("1")), ("issue_iid", json!(0))]),
                &ctx,
            )
            .await,
        json!({"error": "project_id and issue_iid are required"})
    );
    assert_eq!(
        tool("gitlab_create_issue")
            .call(
                args(&[("project_id", json!("1")), ("title", json!(""))]),
                &ctx,
            )
            .await,
        json!({"error": "project_id and title are required"})
    );
    assert_eq!(
        tool("gitlab_update_issue")
            .call(
                args(&[("project_id", json!("1")), ("issue_iid", json!(2))]),
                &ctx,
            )
            .await,
        json!({"error": "At least one field to update is required"})
    );
    assert_eq!(
        tool("gitlab_get_merge_request")
            .call(
                args(&[("project_id", json!("1")), ("merge_request_iid", json!(0))]),
                &ctx,
            )
            .await,
        json!({"error": "project_id and merge_request_iid are required"})
    );
    assert_eq!(
        tool("gitlab_create_merge_request_note")
            .call(
                args(&[
                    ("project_id", json!("1")),
                    ("merge_request_iid", json!(3)),
                    ("body", json!("")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "project_id, merge_request_iid, and body are required"})
    );
    assert_eq!(
        tool("gitlab_create_issue")
            .call(
                args(&[
                    ("project_id", json!("1")),
                    ("title", json!("t")),
                    ("assignee_ids", json!("1,x")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "GitLab request failed: invalid assignee id 'x'"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("/projects")));
    let ctx = context(mock);
    assert_eq!(
        tool("gitlab_list_projects").call(args(&[]), &ctx).await,
        json!({"error": "Request to GitLab timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/projects"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("gitlab_list_projects").call(args(&[]), &ctx).await,
        json!({"error": "GitLab request failed: connection failed for [REDACTED]"})
    );
}
