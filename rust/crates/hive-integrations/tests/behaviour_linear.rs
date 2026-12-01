//! Behaviour parity for the Linear module (TOOL-05).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Success cases assert the complete returned JSON,
//! the GraphQL body (`query` byte-equal to the upstream literal plus the exact
//! `variables`), method, URL, headers, timeout and redirect policy. Error cases
//! cover the credential guard, 401/403/429/other HTTP statuses, GraphQL
//! `errors`, transport failures, invalid JSON and every required argument.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::linear::{
    self, COMMENT_CREATE, CYCLES_LIST, ISSUE_COMMENTS_LIST, ISSUE_CREATE, ISSUE_DELETE, ISSUE_GET,
    ISSUE_RELATION_CREATE, ISSUE_SEARCH, ISSUE_UPDATE, LABEL_CREATE, LABELS_LIST, PROJECT_CREATE,
    PROJECT_GET, PROJECT_LIST, PROJECT_UPDATE, TEAM_GET, TEAMS_LIST, USER_GET, USERS_LIST, VIEWER,
    WORKFLOW_STATES_GET,
};

const API: &str = "https://api.linear.app/graphql";
const KEY: &str = "lin-test-key";

fn tool(name: &str) -> RegisteredTool {
    linear::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, key: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("linear", key)]);
    ToolContext::new(mock, Arc::new(credentials))
}

/// Token-less context. The empty override keeps these tests hermetic even when
/// `LINEAR_API_KEY` is present in the process environment.
fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, "")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), KEY.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "Linear credentials not configured",
        "help": "Set LINEAR_API_KEY environment variable or configure via credential store. Get an API key at https://linear.app/settings/api",
    })
}

/// One success case for one action.
struct Case {
    name: &'static str,
    operation: &'static str,
    args: Vec<(&'static str, Value)>,
    variables: Option<Value>,
    /// The value under the GraphQL `data` key.
    data: Value,
    /// The JSON the tool returns after upstream projection.
    expected: Value,
}

#[allow(clippy::too_many_arguments)]
fn case(
    name: &'static str,
    operation: &'static str,
    args: &[(&'static str, Value)],
    variables: Option<Value>,
    data: Value,
    expected: Value,
) -> Case {
    Case {
        name,
        operation,
        args: args.to_vec(),
        variables,
        data,
        expected,
    }
}

fn cases() -> Vec<Case> {
    let issue = json!({"id": "ENG-1", "title": "Fix bug"});
    let comment = json!({"id": "c1", "body": "hello"});
    let project = json!({"id": "p1", "name": "Launch"});
    let team = json!({"id": "t1", "name": "Engineering"});
    let label = json!({"id": "l1", "name": "bug"});

    vec![
        case(
            "linear_issue_create",
            ISSUE_CREATE,
            &[
                ("title", json!("Fix bug")),
                ("team_id", json!("t1")),
                ("description", json!("Details")),
                ("assignee_id", json!("u1")),
                ("priority", json!(2)),
                ("label_ids", json!(["l1", "l2"])),
                ("project_id", json!("p1")),
                ("state_id", json!("s1")),
            ],
            Some(json!({"input": {
                "title": "Fix bug",
                "teamId": "t1",
                "description": "Details",
                "assigneeId": "u1",
                "priority": 2,
                "labelIds": ["l1", "l2"],
                "projectId": "p1",
                "stateId": "s1",
            }})),
            json!({"issueCreate": {"success": true, "issue": issue}}),
            json!({"success": true, "issue": issue}),
        ),
        case(
            "linear_issue_get",
            ISSUE_GET,
            &[("issue_id", json!("ENG-1"))],
            Some(json!({"id": "ENG-1"})),
            json!({"issue": issue}),
            issue.clone(),
        ),
        case(
            "linear_issue_update",
            ISSUE_UPDATE,
            &[
                ("issue_id", json!("ENG-1")),
                ("title", json!("New title")),
                ("description", json!("")),
                ("state_id", json!("s2")),
                ("assignee_id", json!("u2")),
                ("priority", json!(0)),
                ("label_ids", json!([])),
            ],
            Some(json!({"id": "ENG-1", "input": {
                "title": "New title",
                "description": "",
                "stateId": "s2",
                "assigneeId": "u2",
                "priority": 0,
                "labelIds": [],
            }})),
            json!({"issueUpdate": {"success": true, "issue": issue}}),
            json!({"success": true, "issue": issue}),
        ),
        case(
            "linear_issue_delete",
            ISSUE_DELETE,
            &[("issue_id", json!("ENG-1"))],
            Some(json!({"id": "ENG-1"})),
            json!({"issueDelete": {"success": true}}),
            json!({"success": true}),
        ),
        case(
            "linear_issue_search",
            ISSUE_SEARCH,
            &[
                ("query", json!("bug")),
                ("team_id", json!("t1")),
                ("assignee_id", json!("u1")),
                ("state_id", json!("s1")),
                ("label_ids", json!(["l1"])),
                ("project_id", json!("p1")),
                ("limit", json!(150)),
            ],
            Some(json!({
                "first": 100,
                "filter": {
                    "or": [
                        {"title": {"containsIgnoreCase": "bug"}},
                        {"description": {"containsIgnoreCase": "bug"}},
                    ],
                    "team": {"id": {"eq": "t1"}},
                    "assignee": {"id": {"eq": "u1"}},
                    "state": {"id": {"eq": "s1"}},
                    "labels": {"id": {"in": ["l1"]}},
                    "project": {"id": {"eq": "p1"}},
                },
            })),
            json!({"issues": {"nodes": [issue.clone(), issue.clone()], "pageInfo": {"hasNextPage": true, "endCursor": "c1"}}}),
            json!({"issues": [issue.clone(), issue.clone()], "total": 2, "hasNextPage": true}),
        ),
        case(
            "linear_issue_add_comment",
            COMMENT_CREATE,
            &[("issue_id", json!("ENG-1")), ("body", json!("hello"))],
            Some(json!({"input": {"issueId": "ENG-1", "body": "hello"}})),
            json!({"commentCreate": {"success": true, "comment": comment}}),
            json!({"success": true, "comment": comment}),
        ),
        case(
            "linear_project_create",
            PROJECT_CREATE,
            &[
                ("name", json!("Launch")),
                ("team_ids", json!(["t1", "t2"])),
                ("description", json!("Plan")),
                ("state", json!("started")),
                ("target_date", json!("2026-01-01")),
                ("lead_id", json!("u1")),
            ],
            Some(json!({"input": {
                "name": "Launch",
                "teamIds": ["t1", "t2"],
                "description": "Plan",
                "state": "started",
                "targetDate": "2026-01-01",
                "leadId": "u1",
            }})),
            json!({"projectCreate": {"success": true, "project": project}}),
            json!({"success": true, "project": project}),
        ),
        case(
            "linear_project_get",
            PROJECT_GET,
            &[("project_id", json!("p1"))],
            Some(json!({"id": "p1"})),
            json!({"project": project}),
            project.clone(),
        ),
        case(
            "linear_project_update",
            PROJECT_UPDATE,
            &[
                ("project_id", json!("p1")),
                ("name", json!("Launch v2")),
                ("description", json!("")),
                ("state", json!("completed")),
                ("target_date", json!("2026-02-02")),
            ],
            Some(json!({"id": "p1", "input": {
                "name": "Launch v2",
                "description": "",
                "state": "completed",
                "targetDate": "2026-02-02",
            }})),
            json!({"projectUpdate": {"success": true, "project": project}}),
            json!({"success": true, "project": project}),
        ),
        case(
            "linear_project_list",
            PROJECT_LIST,
            &[
                ("team_id", json!("t1")),
                ("state", json!("started")),
                ("limit", json!(5)),
            ],
            Some(json!({"first": 5, "filter": {
                "accessibleTeams": {"id": {"eq": "t1"}},
                "state": {"eq": "started"},
            }})),
            json!({"projects": {"nodes": [project.clone()], "pageInfo": {"hasNextPage": false, "endCursor": null}}}),
            json!({"projects": [project.clone()], "total": 1, "hasNextPage": false}),
        ),
        case(
            "linear_teams_list",
            TEAMS_LIST,
            &[],
            None,
            json!({"teams": {"nodes": [team.clone()]}}),
            json!({"teams": [team.clone()], "total": 1}),
        ),
        case(
            "linear_team_get",
            TEAM_GET,
            &[("team_id", json!("t1"))],
            Some(json!({"id": "t1"})),
            json!({"team": team}),
            team,
        ),
        case(
            "linear_workflow_states_get",
            WORKFLOW_STATES_GET,
            &[("team_id", json!("t1"))],
            Some(json!({"teamId": "t1"})),
            json!({"workflowStates": {"nodes": [{"id": "s1", "name": "Todo"}]}}),
            json!({"states": [{"id": "s1", "name": "Todo"}], "total": 1}),
        ),
        case(
            "linear_label_create",
            LABEL_CREATE,
            &[
                ("name", json!("bug")),
                ("team_id", json!("t1")),
                ("color", json!("#FF0000")),
                ("description", json!("bugs")),
            ],
            Some(json!({"input": {
                "name": "bug",
                "teamId": "t1",
                "color": "#FF0000",
                "description": "bugs",
            }})),
            json!({"issueLabelCreate": {"success": true, "issueLabel": label}}),
            json!({"success": true, "issueLabel": label}),
        ),
        case(
            "linear_labels_list",
            LABELS_LIST,
            &[("team_id", json!("t1"))],
            Some(json!({"filter": {"team": {"id": {"eq": "t1"}}}})),
            json!({"issueLabels": {"nodes": [label.clone()]}}),
            json!({"labels": [label.clone()], "total": 1}),
        ),
        case(
            "linear_users_list",
            USERS_LIST,
            &[],
            None,
            json!({"users": {"nodes": [{"id": "u1", "name": "Ada"}]}}),
            json!({"users": [{"id": "u1", "name": "Ada"}], "total": 1}),
        ),
        case(
            "linear_user_get",
            USER_GET,
            &[("user_id", json!("u1"))],
            Some(json!({"id": "u1"})),
            json!({"user": {"id": "u1", "assignedIssues": {"nodes": []}}}),
            json!({"id": "u1", "assignedIssues": {"nodes": []}}),
        ),
        case(
            "linear_viewer",
            VIEWER,
            &[],
            None,
            json!({"viewer": {"id": "u1", "name": "Ada"}}),
            json!({"id": "u1", "name": "Ada"}),
        ),
        case(
            "linear_cycles_list",
            CYCLES_LIST,
            &[("team_id", json!("t1")), ("limit", json!(200))],
            Some(json!({"first": 100, "filter": {"team": {"id": {"eq": "t1"}}}})),
            json!({"cycles": {"nodes": [{"id": "cy1", "number": 1}], "pageInfo": {"hasNextPage": true, "endCursor": "c1"}}}),
            json!({"cycles": [{"id": "cy1", "number": 1}], "total": 1, "hasNextPage": true}),
        ),
        case(
            "linear_issue_comments_list",
            ISSUE_COMMENTS_LIST,
            &[("issue_id", json!("ENG-1"))],
            Some(json!({"id": "ENG-1"})),
            json!({"issue": {"comments": {"nodes": [comment.clone()]}}}),
            json!({"comments": [comment.clone()], "total": 1}),
        ),
        case(
            "linear_issue_relation_create",
            ISSUE_RELATION_CREATE,
            &[
                ("issue_id", json!("ENG-1")),
                ("related_issue_id", json!("ENG-2")),
            ],
            Some(json!({"input": {
                "issueId": "ENG-1",
                "relatedIssueId": "ENG-2",
                "type": "related",
            }})),
            json!({"issueRelationCreate": {"success": true, "issueRelation": {"id": "rel1"}}}),
            json!({"success": true, "issueRelation": {"id": "rel1"}}),
        ),
    ]
}

#[test]
fn module_registers_all_21_actions() {
    let tools = linear::tools();
    assert_eq!(tools.len(), 21);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "linear_tool")
    );
}

#[tokio::test]
async fn every_action_returns_the_projected_payload_and_sends_the_upstream_graphql_request() {
    let cases = cases();
    assert_eq!(cases.len(), 21);

    for case in cases {
        let response = json!({"data": case.data});
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            API,
            200,
            response.to_string(),
        ));
        let ctx = context(mock.clone(), KEY);

        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, case.expected, "returned JSON for {}", case.name);

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "request count for {}", case.name);
        assert_eq!(
            requests[0].method,
            HttpMethod::Post,
            "method for {}",
            case.name
        );
        assert_eq!(requests[0].url, API, "url for {}", case.name);
        assert_eq!(
            requests[0].headers,
            expected_headers(),
            "headers for {}",
            case.name
        );
        assert_eq!(
            requests[0].timeout,
            Duration::from_secs(30),
            "timeout for {}",
            case.name
        );
        assert!(
            !requests[0].follow_redirects,
            "redirect policy for {}",
            case.name
        );

        let body: Value = serde_json::from_str(
            requests[0]
                .body
                .as_deref()
                .unwrap_or_else(|| panic!("body for {}", case.name)),
        )
        .unwrap_or_else(|error| panic!("body JSON for {}: {error}", case.name));
        assert_eq!(
            body["query"],
            json!(case.operation),
            "GraphQL query for {}",
            case.name
        );
        match &case.variables {
            Some(variables) => {
                assert_eq!(
                    body["variables"], *variables,
                    "GraphQL variables for {}",
                    case.name
                );
                assert_eq!(
                    body.as_object().map(Map::len),
                    Some(2),
                    "payload keys for {}",
                    case.name
                );
            }
            None => {
                assert!(
                    body.get("variables").is_none(),
                    "variables must be omitted for {}",
                    case.name
                );
                assert_eq!(
                    body.as_object().map(Map::len),
                    Some(1),
                    "payload keys for {}",
                    case.name
                );
            }
        }
    }
}

#[tokio::test]
async fn every_action_reports_missing_credentials_before_validating_arguments() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock.clone());
        let value = tool(case.name).call(Map::new(), &ctx).await;
        assert_eq!(value, auth_error(), "auth error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_maps_401_403_and_429_to_the_upstream_dictionary() {
    for case in cases() {
        for (status, message) in [
            (401u16, "Invalid or expired Linear API key"),
            (
                403,
                "Insufficient permissions. Check your Linear API key scopes.",
            ),
            (429, "Linear rate limit exceeded. Try again later."),
        ] {
            let mock = Arc::new(MockHttpClient::new().with_response_for(
                HttpMethod::Post,
                API,
                status,
                "ignored",
            ));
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
async fn other_http_errors_keep_the_message_or_raw_body_detail() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            API,
            500,
            json!({"message": "boom"}).to_string(),
        ));
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Linear API error (HTTP 500): boom"}),
            "JSON detail for {}",
            case.name
        );

        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            API,
            400,
            "plain failure",
        ));
        let ctx = context(mock, KEY);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Linear API error (HTTP 400): plain failure"}),
            "text detail for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn graphql_errors_are_joined_with_the_upstream_prefix() {
    let body = json!({"errors": [{"message": "first"}, {"message": "second"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        body.to_string(),
    ));
    let ctx = context(mock, KEY);
    let value = tool("linear_issue_get")
        .call(args(&[("issue_id", json!("ENG-1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "GraphQL error: first; second"}));

    // An error item without a string `message` falls back to its JSON text.
    let body = json!({"errors": [{"code": "X"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        body.to_string(),
    ));
    let ctx = context(mock, KEY);
    let value = tool("linear_issue_get")
        .call(args(&[("issue_id", json!("ENG-1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "GraphQL error: {\"code\":\"X\"}"}));
}

#[tokio::test]
async fn a_body_without_a_data_key_is_returned_unchanged() {
    let body = json!({"foo": 1});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        body.to_string(),
    ));
    let ctx = context(mock, KEY);
    let value = tool("linear_issue_get")
        .call(args(&[("issue_id", json!("ENG-1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"foo": 1}));
}

#[tokio::test]
async fn transport_failures_keep_the_upstream_dictionaries() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, API));
    let ctx = context(mock, KEY);
    let value = tool("linear_teams_list").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"error": "Request timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        API,
        "connection refused",
    ));
    let ctx = context(mock, KEY);
    let value = tool("linear_teams_list").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"error": "Network error: connection refused"}));
}

#[tokio::test]
async fn invalid_json_is_reported_without_panicking() {
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, API, 200, "not json"));
    let ctx = context(mock, KEY);
    let value = tool("linear_teams_list").call(Map::new(), &ctx).await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("Invalid JSON response: "),
        "unexpected payload: {value}"
    );
}

#[tokio::test]
async fn missing_required_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), KEY);
    let checks = [
        ("linear_issue_create", Map::new(), "title is required"),
        ("linear_issue_get", Map::new(), "issue_id is required"),
        ("linear_issue_update", Map::new(), "issue_id is required"),
        ("linear_issue_delete", Map::new(), "issue_id is required"),
        (
            "linear_issue_add_comment",
            args(&[("issue_id", json!("ENG-1"))]),
            "body is required",
        ),
        (
            "linear_project_create",
            args(&[("name", json!("Launch"))]),
            "team_ids is required",
        ),
        ("linear_project_get", Map::new(), "project_id is required"),
        (
            "linear_project_update",
            Map::new(),
            "project_id is required",
        ),
        ("linear_team_get", Map::new(), "team_id is required"),
        (
            "linear_workflow_states_get",
            Map::new(),
            "team_id is required",
        ),
        ("linear_label_create", Map::new(), "name is required"),
        ("linear_user_get", Map::new(), "user_id is required"),
        ("linear_cycles_list", Map::new(), "team_id is required"),
        (
            "linear_issue_comments_list",
            Map::new(),
            "issue_id is required",
        ),
        (
            "linear_issue_relation_create",
            Map::new(),
            "issue_id is required",
        ),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "missing args for {name}");
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn search_omits_an_empty_filter_and_reports_empty_pages() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        json!({"data": {"issues": {}}}).to_string(),
    ));
    let ctx = context(mock.clone(), KEY);
    let value = tool("linear_issue_search").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"issues": [], "total": 0, "hasNextPage": false})
    );
    let body: Value =
        serde_json::from_str(mock.requests()[0].body.as_deref().expect("body")).expect("JSON");
    assert_eq!(body["query"], json!(ISSUE_SEARCH));
    assert_eq!(body["variables"], json!({"first": 50}));
}

#[tokio::test]
async fn labels_list_without_a_team_omits_the_variables_key() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        json!({"data": {"issueLabels": {"nodes": []}}}).to_string(),
    ));
    let ctx = context(mock.clone(), KEY);
    let value = tool("linear_labels_list").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"labels": [], "total": 0}));
    let body: Value =
        serde_json::from_str(mock.requests()[0].body.as_deref().expect("body")).expect("JSON");
    assert_eq!(body["query"], json!(LABELS_LIST));
    assert!(body.get("variables").is_none());
}

#[tokio::test]
async fn create_issue_drops_empty_optional_values_but_update_keeps_them() {
    // create: `if description:` / `if label_ids:` drop empty values.
    let response = json!({"data": {"issueCreate": {"success": true}}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone(), KEY);
    let value = tool("linear_issue_create")
        .call(
            args(&[
                ("title", json!("T")),
                ("team_id", json!("t1")),
                ("description", json!("")),
                ("assignee_id", json!("")),
                ("label_ids", json!([])),
                ("project_id", json!("")),
                ("state_id", json!("")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    let body: Value =
        serde_json::from_str(mock.requests()[0].body.as_deref().expect("body")).expect("JSON");
    assert_eq!(
        body["variables"],
        json!({"input": {"title": "T", "teamId": "t1"}})
    );

    // update: `is not None` keeps empty strings and empty lists.
    let response = json!({"data": {"issueUpdate": {"success": true}}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        API,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone(), KEY);
    let value = tool("linear_issue_update")
        .call(
            args(&[
                ("issue_id", json!("ENG-1")),
                ("title", json!("")),
                ("description", json!("")),
                ("state_id", json!("")),
                ("assignee_id", json!("")),
                ("priority", json!(0)),
                ("label_ids", json!([])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    let body: Value =
        serde_json::from_str(mock.requests()[0].body.as_deref().expect("body")).expect("JSON");
    assert_eq!(
        body["variables"],
        json!({"id": "ENG-1", "input": {
            "title": "",
            "description": "",
            "stateId": "",
            "assigneeId": "",
            "priority": 0,
            "labelIds": [],
        }})
    );
}
