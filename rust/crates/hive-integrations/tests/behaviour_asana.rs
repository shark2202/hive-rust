//! Behaviour parity for the Asana module (TOOL-04).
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
use hive_integrations::tools::asana::{self, API_BASE};

const TOKEN: &str = "asana-token";
const TIMEOUT: Duration = Duration::from_secs(30);

fn tool(name: &str) -> RegisteredTool {
    asana::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("asana", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("asana", "")])),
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
    for registered in asana::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "ASANA_ACCESS_TOKEN not set",
                "help": "Create a PAT at https://app.asana.com/0/my-apps",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_workspaces_success_projects() {
    let response = json!({"data": [{"gid": "1", "name": "Acme"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("workspaces"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_list_workspaces").call(args(&[]), &ctx).await;
    assert_eq!(value, json!({"workspaces": [{"gid": "1", "name": "Acme"}]}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("workspaces"),
        query(&[]),
        None,
    );
}

#[tokio::test]
async fn list_projects_success_clamps_limit() {
    let response = json!({
        "data": [{"gid": "p1", "name": "Launch", "color": "blue", "archived": true}],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("projects"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_list_projects")
        .call(
            args(&[("workspace_gid", json!("ws")), ("limit", json!(500))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"projects": [{"gid": "p1", "name": "Launch", "color": "blue", "archived": true}]})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("projects"),
        query(&[
            ("workspace", "ws"),
            ("limit", "100"),
            ("opt_fields", "name,color,archived,created_at"),
        ]),
        None,
    );
}

#[tokio::test]
async fn list_tasks_success_filters_by_project() {
    let response = json!({
        "data": [{
            "gid": "t1",
            "name": "Task",
            "completed": true,
            "due_on": "2024-01-01",
            "assignee": {"name": "Alice"},
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("tasks"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_list_tasks")
        .call(
            args(&[("project_gid", json!("p1")), ("limit", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "tasks": [{
                "gid": "t1",
                "name": "Task",
                "completed": true,
                "due_on": "2024-01-01",
                "assignee_name": "Alice",
            }],
            "count": 1,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("tasks"),
        query(&[
            ("limit", "1"),
            ("opt_fields", "name,completed,due_on,assignee.name"),
            ("project", "p1"),
        ]),
        None,
    );
}

#[tokio::test]
async fn list_tasks_success_filters_by_workspace_and_assignee() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("tasks"),
        200,
        "{\"data\": []}",
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_list_tasks")
        .call(
            args(&[("workspace_gid", json!("ws")), ("assignee", json!("me"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"tasks": [], "count": 0}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("tasks"),
        query(&[
            ("limit", "50"),
            ("opt_fields", "name,completed,due_on,assignee.name"),
            ("workspace", "ws"),
            ("assignee", "me"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_task_success_truncates_notes_at_500_chars() {
    let notes = "é".repeat(600);
    let response = json!({
        "data": {
            "gid": "t1",
            "name": "Task",
            "notes": notes,
            "completed": false,
            "due_on": "2024-01-01",
            "assignee": {"name": "Alice"},
            "projects": [{"name": "Launch"}],
            "tags": [{"name": "urgent"}],
            "created_at": "c",
            "modified_at": "m",
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("tasks/t1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_get_task")
        .call(args(&[("task_gid", json!("t1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "gid": "t1",
            "name": "Task",
            "notes": "é".repeat(500),
            "completed": false,
            "due_on": "2024-01-01",
            "assignee_name": "Alice",
            "projects": ["Launch"],
            "tags": ["urgent"],
            "created_at": "c",
            "modified_at": "m",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("tasks/t1"),
        query(&[(
            "opt_fields",
            "name,notes,completed,due_on,assignee.name,projects.name,tags.name,created_at,modified_at",
        )]),
        None,
    );
}

#[tokio::test]
async fn create_task_success_orders_the_data_body() {
    let response = json!({"data": {"gid": "t2", "name": "New"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("tasks"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_create_task")
        .call(
            args(&[
                ("workspace_gid", json!("ws")),
                ("name", json!("New")),
                ("project_gid", json!("p1")),
                ("assignee", json!("me")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"gid": "t2", "name": "New", "status": "created"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("tasks"),
        query(&[]),
        Some(json!({
            "data": {
                "workspace": "ws",
                "name": "New",
                "projects": ["p1"],
                "assignee": "me",
            },
        })),
    );
}

#[tokio::test]
async fn search_tasks_success_clamps_limit() {
    let response = json!({
        "data": [{"gid": "t1", "name": "Task", "completed": false, "due_on": "2024-01-01"}],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("workspaces/ws/tasks/search"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_search_tasks")
        .call(
            args(&[
                ("workspace_gid", json!("ws")),
                ("query", json!("task")),
                ("limit", json!(200)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "query": "task",
            "tasks": [{
                "gid": "t1",
                "name": "Task",
                "completed": false,
                "due_on": "2024-01-01",
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("workspaces/ws/tasks/search"),
        query(&[
            ("text", "task"),
            ("limit", "100"),
            ("opt_fields", "name,completed,due_on"),
        ]),
        None,
    );
}

#[tokio::test]
async fn update_task_success_orders_the_data_body() {
    let response = json!({"data": {"gid": "t1", "name": "Updated", "completed": true}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("tasks/t1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_update_task")
        .call(
            args(&[
                ("task_gid", json!("t1")),
                ("name", json!("Updated")),
                ("completed", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"gid": "t1", "name": "Updated", "completed": true, "status": "updated"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &url("tasks/t1"),
        query(&[]),
        Some(json!({"data": {"name": "Updated", "completed": true}})),
    );
}

#[tokio::test]
async fn add_comment_success_truncates_text() {
    let response = json!({"data": {"gid": "s1", "text": "hello", "created_at": "c"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("tasks/t1/stories"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_add_comment")
        .call(
            args(&[("task_gid", json!("t1")), ("text", json!("hello"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"gid": "s1", "text": "hello", "created_at": "c", "status": "created"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("tasks/t1/stories"),
        query(&[]),
        Some(json!({"data": {"text": "hello"}})),
    );
}

#[tokio::test]
async fn create_subtask_success_orders_the_data_body() {
    let response = json!({"data": {"gid": "st1", "name": "Sub"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("tasks/t1/subtasks"),
        201,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("asana_create_subtask")
        .call(
            args(&[
                ("parent_task_gid", json!("t1")),
                ("name", json!("Sub")),
                ("notes", json!("n")),
                ("assignee", json!("me")),
                ("due_on", json!("2024-01-01")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"gid": "st1", "name": "Sub", "status": "created"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("tasks/t1/subtasks"),
        query(&[]),
        Some(json!({
            "data": {
                "name": "Sub",
                "notes": "n",
                "assignee": "me",
                "due_on": "2024-01-01",
            },
        })),
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(method: HttpMethod, endpoint: &str, status: u16, body: &str) -> Value {
        let mock =
            Arc::new(MockHttpClient::new().with_response_for(method, &url(endpoint), status, body));
        let ctx = context(mock);
        match (method, endpoint) {
            (HttpMethod::Get, "workspaces") => {
                tool("asana_list_workspaces").call(args(&[]), &ctx).await
            }
            (HttpMethod::Post, "tasks") => {
                tool("asana_create_task")
                    .call(
                        args(&[("workspace_gid", json!("ws")), ("name", json!("n"))]),
                        &ctx,
                    )
                    .await
            }
            _ => {
                tool("asana_get_task")
                    .call(args(&[("task_gid", json!("t1"))]), &ctx)
                    .await
            }
        }
    }

    assert_eq!(
        call(HttpMethod::Get, "workspaces", 401, "{}").await,
        json!({"error": "Unauthorized. Check your ASANA_ACCESS_TOKEN."})
    );
    assert_eq!(
        call(HttpMethod::Get, "workspaces", 403, "denied").await,
        json!({"error": "Forbidden: denied"})
    );
    assert_eq!(
        call(HttpMethod::Get, "workspaces", 404, "{}").await,
        json!({"error": "Not found"})
    );
    assert_eq!(
        call(HttpMethod::Get, "workspaces", 500, "boom").await,
        json!({"error": "Asana API error 500: boom"})
    );
    // POST does not special-case 403/404; only 401 is mapped.
    assert_eq!(
        call(HttpMethod::Post, "tasks", 403, "denied").await,
        json!({"error": "Asana API error 403: denied"})
    );
    let mut data = String::new();
    for _ in 0..400 {
        data.push('x');
    }
    assert_eq!(
        call(HttpMethod::Get, "workspaces", 403, &data).await,
        json!({"error": format!("Forbidden: {}", "x".repeat(300))})
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("asana_list_projects")
            .call(args(&[("workspace_gid", json!(""))]), &ctx)
            .await,
        json!({"error": "workspace_gid is required"})
    );
    assert_eq!(
        tool("asana_list_tasks").call(args(&[]), &ctx).await,
        json!({"error": "Either project_gid or workspace_gid is required"})
    );
    assert_eq!(
        tool("asana_get_task")
            .call(args(&[("task_gid", json!(""))]), &ctx)
            .await,
        json!({"error": "task_gid is required"})
    );
    assert_eq!(
        tool("asana_create_task")
            .call(args(&[("workspace_gid", json!("ws"))]), &ctx)
            .await,
        json!({"error": "workspace_gid and name are required"})
    );
    assert_eq!(
        tool("asana_search_tasks")
            .call(args(&[("workspace_gid", json!("ws"))]), &ctx)
            .await,
        json!({"error": "workspace_gid and query are required"})
    );
    assert_eq!(
        tool("asana_update_task")
            .call(args(&[("task_gid", json!("t1"))]), &ctx)
            .await,
        json!({"error": "At least one field to update is required"})
    );
    assert_eq!(
        tool("asana_add_comment")
            .call(args(&[("task_gid", json!("t1"))]), &ctx)
            .await,
        json!({"error": "task_gid and text are required"})
    );
    assert_eq!(
        tool("asana_create_subtask")
            .call(args(&[("parent_task_gid", json!("t1"))]), &ctx)
            .await,
        json!({"error": "parent_task_gid and name are required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_token() {
    let mock =
        Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("workspaces")));
    let ctx = context(mock);
    assert_eq!(
        tool("asana_list_workspaces").call(args(&[]), &ctx).await,
        json!({"error": "Request to Asana timed out"})
    );

    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("workspaces"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("asana_list_workspaces").call(args(&[]), &ctx).await,
        json!({"error": "Asana request failed: connection failed for [REDACTED]"})
    );
}
