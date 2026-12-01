//! Behaviour parity for the Jira module (TOOL-06).
//!
//! All requests go through `MockHttpClient` (R-020). Success cases assert the
//! complete returned JSON plus method, URL, query, Basic-auth headers, timeout
//! and JSON body (including the ADF conversion). Error cases cover credentials,
//! required arguments, every status branch and transport failures.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::jira;

const DOMAIN: &str = "example.atlassian.net";
const EMAIL: &str = "me@example.com";
const TOKEN: &str = "jira-secret";

fn tool(name: &str) -> RegisteredTool {
    jira::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("jira_domain", DOMAIN),
        ("jira_email", EMAIL),
        ("jira_token", TOKEN),
    ]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials =
        EnvCredentials::for_testing(&[("jira_domain", ""), ("jira_email", ""), ("jira_token", "")]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn api(path: &str) -> String {
    format!("https://{DOMAIN}/rest/api/3{path}")
}

fn expected_headers() -> Vec<(String, String)> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{EMAIL}:{TOKEN}"));
    vec![
        ("Authorization".to_string(), format!("Basic {encoded}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn body_of(request: &hive_integrations::http::RecordedRequest) -> Value {
    serde_json::from_str(request.body.as_deref().expect("body")).expect("json body")
}

#[tokio::test]
async fn jira_search_issues_projects_and_sends_query() {
    let body = json!({
        "issues": [
            {
                "key": "PROJ-1",
                "fields": {
                    "summary": "Fix bug",
                    "status": {"name": "In Progress"},
                    "assignee": {"displayName": "Ada"},
                    "priority": {"name": "High"},
                    "issuetype": {"name": "Bug"}
                }
            },
            {"key": "PROJ-2", "fields": {}}
        ]
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &api("/search/jql"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("jira_search_issues")
        .call(
            args(&[
                ("jql", json!("project = PROJ")),
                ("max_results", json!(500)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "issues": [
                {
                    "key": "PROJ-1",
                    "summary": "Fix bug",
                    "status": "In Progress",
                    "assignee": "Ada",
                    "priority": "High",
                    "issuetype": "Bug",
                },
                {
                    "key": "PROJ-2",
                    "summary": "",
                    "status": "",
                    "assignee": "",
                    "priority": "",
                    "issuetype": "",
                }
            ],
            "count": 2,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, HttpMethod::Get);
    assert_eq!(request.url, api("/search/jql"));
    assert_eq!(
        request.query,
        vec![
            ("jql".to_string(), "project = PROJ".to_string()),
            ("maxResults".to_string(), "100".to_string()),
            (
                "fields".to_string(),
                "summary,status,assignee,priority,issuetype".to_string()
            ),
        ]
    );
    assert_eq!(request.headers, expected_headers());
    assert_eq!(request.timeout, Duration::from_secs(30));
    assert!(request.body.is_none());
}

#[tokio::test]
async fn jira_get_issue_converts_adf_and_projects_fields() {
    let body = json!({
        "key": "PROJ-1",
        "fields": {
            "summary": "Fix bug",
            "description": {
                "type": "doc",
                "version": 1,
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Hello"}, {"type": "text", "text": " world"}]},
                    {"type": "paragraph", "content": []},
                    {"type": "bulletList"}
                ]
            },
            "status": {"name": "Done"},
            "assignee": {"displayName": "Ada"},
            "reporter": {"displayName": "Bob"},
            "priority": {"name": "Low"},
            "issuetype": {"name": "Task"},
            "project": {"name": "Project"},
            "labels": ["bug", "urgent"],
            "created": "2026-01-01",
            "updated": "2026-01-02"
        }
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &api("/issue/PROJ-1"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("jira_get_issue")
        .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "key": "PROJ-1",
            "summary": "Fix bug",
            "description": "Hello world",
            "status": "Done",
            "assignee": "Ada",
            "reporter": "Bob",
            "priority": "Low",
            "issuetype": "Task",
            "project": "Project",
            "labels": ["bug", "urgent"],
            "created": "2026-01-01",
            "updated": "2026-01-02",
        })
    );
    assert_eq!(mock.requests()[0].headers, expected_headers());
}

#[tokio::test]
async fn jira_create_issue_builds_fields_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &api("/issue"),
        201,
        json!({"id": "10001", "key": "PROJ-7"}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("jira_create_issue")
        .call(
            args(&[
                ("project_key", json!("PROJ")),
                ("summary", json!("New issue")),
                ("issue_type", json!("Bug")),
                ("description", json!("details")),
                ("priority", json!("High")),
                ("labels", json!("bug, urgent ,,backend")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "key": "PROJ-7",
            "id": "10001",
            "url": format!("https://{DOMAIN}/browse/PROJ-7"),
            "status": "created",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, api("/issue"));
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, expected_headers());
    assert_eq!(
        body_of(&requests[0]),
        json!({
            "fields": {
                "project": {"key": "PROJ"},
                "summary": "New issue",
                "issuetype": {"name": "Bug"},
                "description": {
                    "type": "doc",
                    "version": 1,
                    "content": [{
                        "type": "paragraph",
                        "content": [{"type": "text", "text": "details"}],
                    }],
                },
                "priority": {"name": "High"},
                "labels": ["bug", "urgent", "backend"],
            }
        })
    );
}

#[tokio::test]
async fn jira_list_projects_and_get_project() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &api("/project/search"),
                200,
                json!({
                    "values": [
                        {"key": "PROJ", "name": "Project", "id": "1", "projectTypeKey": "software"}
                    ]
                })
                .to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &api("/project/PROJ"),
                200,
                json!({
                    "key": "PROJ",
                    "name": "Project",
                    "id": "1",
                    "description": "desc",
                    "projectTypeKey": "software",
                    "lead": {"displayName": "Ada"},
                    "issueTypes": [{"name": "Task"}, {"name": "Sub-task", "subtask": true}]
                })
                .to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let projects = tool("jira_list_projects")
        .call(
            args(&[("max_results", json!(0)), ("query", json!("proj"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        projects,
        json!({
            "projects": [{
                "key": "PROJ",
                "name": "Project",
                "id": "1",
                "project_type": "software",
            }],
            "count": 1,
        })
    );

    let project = tool("jira_get_project")
        .call(args(&[("project_key", json!("PROJ"))]), &ctx)
        .await;
    assert_eq!(
        project,
        json!({
            "key": "PROJ",
            "name": "Project",
            "id": "1",
            "description": "desc",
            "lead": "Ada",
            "project_type": "software",
            "issue_types": [
                {"name": "Task", "subtask": false},
                {"name": "Sub-task", "subtask": true},
            ],
        })
    );

    let requests = mock.requests();
    assert_eq!(
        requests[0].query,
        vec![
            ("maxResults".to_string(), "1".to_string()),
            ("query".to_string(), "proj".to_string()),
        ]
    );
    assert_eq!(
        requests[1].query,
        vec![(
            "expand".to_string(),
            "description,lead,issueTypes".to_string()
        )]
    );
}

#[tokio::test]
async fn jira_add_comment_and_update_issue() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Post,
                &api("/issue/PROJ-1/comment"),
                201,
                json!({"id": "c1", "author": {"displayName": "Ada"}, "created": "now"}).to_string(),
            )
            .with_response_for(HttpMethod::Put, &api("/issue/PROJ-1"), 204, ""),
    );
    let ctx = context(mock.clone());

    let comment = tool("jira_add_comment")
        .call(
            args(&[("issue_key", json!("PROJ-1")), ("body", json!("hello"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        comment,
        json!({"id": "c1", "author": "Ada", "created": "now", "status": "created"})
    );

    let updated = tool("jira_update_issue")
        .call(
            args(&[
                ("issue_key", json!("PROJ-1")),
                ("summary", json!("New summary")),
                ("description", json!("new body")),
                ("priority", json!("Low")),
                ("labels", json!("a,b")),
                ("assignee_account_id", json!("acc-1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        updated,
        json!({
            "key": "PROJ-1",
            "status": "updated",
            "url": format!("https://{DOMAIN}/browse/PROJ-1"),
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(
        body_of(&requests[0]),
        json!({"body": {
            "type": "doc",
            "version": 1,
            "content": [{"type": "paragraph", "content": [{"type": "text", "text": "hello"}]}],
        }})
    );
    assert_eq!(requests[1].method, HttpMethod::Put);
    assert_eq!(requests[1].url, api("/issue/PROJ-1"));
    assert_eq!(
        body_of(&requests[1]),
        json!({"fields": {
            "summary": "New summary",
            "description": {
                "type": "doc",
                "version": 1,
                "content": [{"type": "paragraph", "content": [{"type": "text", "text": "new body"}]}],
            },
            "priority": {"name": "Low"},
            "labels": ["a", "b"],
            "assignee": {"accountId": "acc-1"},
        }})
    );
}

#[tokio::test]
async fn jira_transitions_list_and_apply() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &api("/issue/PROJ-1/transitions"),
                200,
                json!({
                    "transitions": [
                        {"id": "11", "name": "Start", "to": {"name": "In Progress"}},
                        {"id": "21", "name": "Done"}
                    ]
                })
                .to_string(),
            )
            .with_response_for(HttpMethod::Post, &api("/issue/PROJ-1/transitions"), 204, ""),
    );
    let ctx = context(mock.clone());

    let listed = tool("jira_list_transitions")
        .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
        .await;
    assert_eq!(
        listed,
        json!({
            "transitions": [
                {"id": "11", "name": "Start", "to_status": "In Progress"},
                {"id": "21", "name": "Done", "to_status": ""},
            ],
            "count": 2,
        })
    );

    let applied = tool("jira_transition_issue")
        .call(
            args(&[
                ("issue_key", json!("PROJ-1")),
                ("transition_id", json!("11")),
                ("comment", json!("moving")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        applied,
        json!({
            "key": "PROJ-1",
            "status": "transitioned",
            "url": format!("https://{DOMAIN}/browse/PROJ-1"),
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(
        body_of(&requests[1]),
        json!({
            "transition": {"id": "11"},
            "update": {"comment": [{"add": {"body": {
                "type": "doc",
                "version": 1,
                "content": [{"type": "paragraph", "content": [{"type": "text", "text": "moving"}]}],
            }}}]},
        })
    );
}

#[tokio::test]
async fn jira_requires_all_credentials_without_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_key_context(mock.clone());
    assert_eq!(
        tool("jira_get_issue")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({
            "error": "JIRA_DOMAIN, JIRA_EMAIL, and JIRA_API_TOKEN not set",
            "help": "Create an API token at https://id.atlassian.com/manage/api-tokens",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn jira_validates_required_arguments() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("jira_search_issues").call(Map::new(), &ctx).await,
        json!({"error": "jql is required"})
    );
    assert_eq!(
        tool("jira_get_issue").call(Map::new(), &ctx).await,
        json!({"error": "issue_key is required"})
    );
    assert_eq!(
        tool("jira_create_issue")
            .call(args(&[("project_key", json!("PROJ"))]), &ctx)
            .await,
        json!({"error": "project_key and summary are required"})
    );
    assert_eq!(
        tool("jira_get_project").call(Map::new(), &ctx).await,
        json!({"error": "project_key is required"})
    );
    assert_eq!(
        tool("jira_add_comment")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({"error": "issue_key and body are required"})
    );
    assert_eq!(
        tool("jira_update_issue")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({"error": "At least one field to update is required"})
    );
    assert_eq!(
        tool("jira_list_transitions").call(Map::new(), &ctx).await,
        json!({"error": "issue_key is required"})
    );
    assert_eq!(
        tool("jira_transition_issue")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({"error": "issue_key and transition_id are required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn jira_status_and_transport_errors() {
    let url = api("/issue/PROJ-1");
    for (status, message) in [
        (401, "Unauthorized. Check your Jira credentials."),
        (403, "Forbidden. Check your Jira permissions."),
        (404, "Not found."),
        (429, "Rate limited. Try again shortly."),
    ] {
        let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url,
            status,
            "ignored",
        )));
        assert_eq!(
            tool("jira_get_issue")
                .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
                .await,
            json!({"error": message})
        );
    }

    let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url,
        500,
        "boom",
    )));
    assert_eq!(
        tool("jira_get_issue")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({"error": "Jira API error 500: boom"})
    );

    let ctx = context(Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url),
    ));
    assert_eq!(
        tool("jira_get_issue")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({"error": "Request to Jira timed out"})
    );

    let ctx = context(Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url,
        "dns",
    )));
    assert_eq!(
        tool("jira_get_issue")
            .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
            .await,
        json!({"error": "Jira request failed: dns"})
    );
}

#[tokio::test]
async fn jira_invalid_success_body_reports_request_failed() {
    let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &api("/issue/PROJ-1"),
        200,
        "not json",
    )));
    let value = tool("jira_get_issue")
        .call(args(&[("issue_key", json!("PROJ-1"))]), &ctx)
        .await;
    assert!(
        value["error"]
            .as_str()
            .expect("error")
            .starts_with("Jira request failed: "),
        "unexpected: {value}"
    );
}
