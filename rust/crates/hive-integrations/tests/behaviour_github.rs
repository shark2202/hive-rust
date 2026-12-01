//! Behaviour parity for the GitHub module (TOOL-05).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The table covers all 19 actions with their real
//! method, URL, query ordering, headers, timeout, request body and the complete
//! `{"success": true, "data": ...}` object; `github_get_user_emails` gets its
//! own two-request test. Error cases cover the credential guard, the upstream
//! status dictionary (401/403/404/422/other), transport failures including the
//! token-leak sanitiser, path-traversal rejection and every required argument.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::github;

const API: &str = "https://api.github.com";
const TOKEN: &str = "ghp_fake_test_token";

fn tool(name: &str) -> RegisteredTool {
    github::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("github", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

/// Token-less context. The empty override keeps these tests hermetic even when
/// `GITHUB_TOKEN` is present in the process environment.
fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    context(mock, "")
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn expected_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        (
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
        ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
    ]
}

fn expected_query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn url(path: &str) -> String {
    format!("{API}{path}")
}

fn auth_error() -> Value {
    json!({
        "error": "GitHub credentials not configured",
        "help": "Set GITHUB_TOKEN environment variable or configure via credential store. Get a token at https://github.com/settings/tokens",
    })
}

/// One success case for one action.
struct Case {
    name: &'static str,
    method: HttpMethod,
    url: String,
    args: Vec<(&'static str, Value)>,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    data: Value,
}

fn case(
    name: &'static str,
    method: HttpMethod,
    path: &str,
    args: &[(&'static str, Value)],
    query: &[(&'static str, &'static str)],
    body: Option<Value>,
    data: Value,
) -> Case {
    Case {
        name,
        method,
        url: url(path),
        args: args.to_vec(),
        query: query.to_vec(),
        body,
        data,
    }
}

fn repo_args() -> Vec<(&'static str, Value)> {
    vec![("owner", json!("octo")), ("repo", json!("hello"))]
}

fn repo_body() -> Value {
    json!({"id": 1296269, "full_name": "octo/hello"})
}

fn cases() -> Vec<Case> {
    vec![
        case(
            "github_list_repos",
            HttpMethod::Get,
            "/users/octocat/repos",
            &[
                ("username", json!("octocat")),
                ("visibility", json!("private")),
                ("sort", json!("created")),
                ("limit", json!(150)),
            ],
            &[
                ("visibility", "private"),
                ("sort", "created"),
                ("per_page", "100"),
            ],
            None,
            json!({"id": 1, "name": "hello"}),
        ),
        case(
            "github_get_repo",
            HttpMethod::Get,
            "/repos/octo/hello",
            &repo_args(),
            &[],
            None,
            repo_body(),
        ),
        case(
            "github_search_repos",
            HttpMethod::Get,
            "/search/repositories",
            &[
                ("query", json!("rust language:rust")),
                ("sort", json!("stars")),
                ("limit", json!(5)),
            ],
            &[
                ("q", "rust language:rust"),
                ("per_page", "5"),
                ("sort", "stars"),
            ],
            None,
            json!({"total_count": 2, "items": []}),
        ),
        case(
            "github_list_issues",
            HttpMethod::Get,
            "/repos/octo/hello/issues",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("state", json!("closed")),
                ("page", json!(0)),
                ("limit", json!(200)),
            ],
            &[("state", "closed"), ("per_page", "100"), ("page", "1")],
            None,
            json!([{"number": 1, "title": "bug"}]),
        ),
        case(
            "github_get_issue",
            HttpMethod::Get,
            "/repos/octo/hello/issues/7",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("issue_number", json!(7)),
            ],
            &[],
            None,
            json!({"number": 7, "title": "bug"}),
        ),
        case(
            "github_create_issue",
            HttpMethod::Post,
            "/repos/octo/hello/issues",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("title", json!("Bug")),
                ("body", json!("Details")),
                ("labels", json!(["bug"])),
                ("assignees", json!(["alice"])),
            ],
            &[],
            Some(json!({
                "title": "Bug",
                "body": "Details",
                "labels": ["bug"],
                "assignees": ["alice"],
            })),
            json!({"number": 8, "title": "Bug"}),
        ),
        case(
            "github_update_issue",
            HttpMethod::Patch,
            "/repos/octo/hello/issues/7",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("issue_number", json!(7)),
                ("title", json!("New title")),
                ("body", json!("")),
                ("state", json!("closed")),
                ("labels", json!([])),
            ],
            &[],
            Some(json!({
                "title": "New title",
                "body": "",
                "state": "closed",
                "labels": [],
            })),
            json!({"number": 7, "state": "closed"}),
        ),
        case(
            "github_list_pull_requests",
            HttpMethod::Get,
            "/repos/octo/hello/pulls",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("state", json!("all")),
                ("page", json!(2)),
                ("limit", json!(3)),
            ],
            &[("state", "all"), ("per_page", "3"), ("page", "2")],
            None,
            json!([{"number": 3, "title": "PR"}]),
        ),
        case(
            "github_get_pull_request",
            HttpMethod::Get,
            "/repos/octo/hello/pulls/9",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("pull_number", json!(9)),
            ],
            &[],
            None,
            json!({"number": 9, "title": "PR"}),
        ),
        case(
            "github_create_pull_request",
            HttpMethod::Post,
            "/repos/octo/hello/pulls",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("title", json!("Add feature")),
                ("head", json!("feature")),
                ("base", json!("main")),
                ("body", json!("")),
                ("draft", json!(true)),
            ],
            &[],
            Some(json!({
                "title": "Add feature",
                "head": "feature",
                "base": "main",
                "draft": true,
            })),
            json!({"number": 10, "draft": true}),
        ),
        case(
            "github_search_code",
            HttpMethod::Get,
            "/search/code",
            &[
                ("query", json!("addClass repo:jquery/jquery")),
                ("limit", json!(100)),
            ],
            &[("q", "addClass repo:jquery/jquery"), ("per_page", "100")],
            None,
            json!({"total_count": 1, "items": []}),
        ),
        case(
            "github_list_branches",
            HttpMethod::Get,
            "/repos/octo/hello/branches",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("limit", json!(10)),
            ],
            &[("per_page", "10")],
            None,
            json!([{"name": "main"}]),
        ),
        case(
            "github_get_branch",
            HttpMethod::Get,
            "/repos/octo/hello/branches/main",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("branch", json!("main")),
            ],
            &[],
            None,
            json!({"name": "main"}),
        ),
        case(
            "github_list_stargazers",
            HttpMethod::Get,
            "/repos/octo/hello/stargazers",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("page", json!(2)),
                ("limit", json!(4)),
            ],
            &[("per_page", "4"), ("page", "2")],
            None,
            json!([{"login": "alice"}]),
        ),
        case(
            "github_get_user_profile",
            HttpMethod::Get,
            "/users/octocat",
            &[("username", json!("octocat"))],
            &[],
            None,
            json!({"login": "octocat", "name": "The Octocat"}),
        ),
        case(
            "github_list_commits",
            HttpMethod::Get,
            "/repos/octo/hello/commits",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("sha", json!("main")),
                ("author", json!("alice")),
                ("since", json!("2026-01-01T00:00:00Z")),
                ("until", json!("2026-02-01T00:00:00Z")),
                ("limit", json!(2)),
            ],
            &[
                ("per_page", "2"),
                ("sha", "main"),
                ("author", "alice"),
                ("since", "2026-01-01T00:00:00Z"),
                ("until", "2026-02-01T00:00:00Z"),
            ],
            None,
            json!([{"sha": "abc"}]),
        ),
        case(
            "github_create_release",
            HttpMethod::Post,
            "/repos/octo/hello/releases",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("tag_name", json!("v1.0.0")),
                ("name", json!("Release 1")),
                ("body", json!("Notes")),
                ("draft", json!(true)),
                ("prerelease", json!(true)),
                ("target_commitish", json!("main")),
            ],
            &[],
            Some(json!({
                "tag_name": "v1.0.0",
                "draft": true,
                "prerelease": true,
                "name": "Release 1",
                "body": "Notes",
                "target_commitish": "main",
            })),
            json!({"tag_name": "v1.0.0"}),
        ),
        case(
            "github_list_workflow_runs",
            HttpMethod::Get,
            "/repos/octo/hello/actions/workflows/ci.yml/runs",
            &[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("workflow_id", json!("ci.yml")),
                ("branch", json!("main")),
                ("status", json!("success")),
                ("limit", json!(5)),
            ],
            &[("per_page", "5"), ("branch", "main"), ("status", "success")],
            None,
            json!({"total_count": 1, "workflow_runs": []}),
        ),
    ]
}

#[test]
fn module_registers_all_19_actions() {
    let tools = github::tools();
    assert_eq!(tools.len(), 19);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "github_tool")
    );
}

#[tokio::test]
async fn every_action_returns_the_wrapped_payload_and_sends_the_upstream_request() {
    let cases = cases();
    assert_eq!(cases.len(), 18);

    for case in cases {
        let expected = json!({"success": true, "data": case.data});
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            case.method,
            &case.url,
            200,
            case.data.to_string(),
        ));
        let ctx = context(mock.clone(), TOKEN);

        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, expected, "returned JSON for {}", case.name);

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "request count for {}", case.name);
        assert_eq!(requests[0].method, case.method, "method for {}", case.name);
        assert_eq!(requests[0].url, case.url, "url for {}", case.name);
        assert_eq!(
            requests[0].query,
            expected_query(&case.query),
            "query for {}",
            case.name
        );
        assert_eq!(
            requests[0].headers,
            expected_headers(TOKEN),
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
        match &case.body {
            Some(body) => {
                let sent: Value = serde_json::from_str(
                    requests[0]
                        .body
                        .as_deref()
                        .unwrap_or_else(|| panic!("body for {}", case.name)),
                )
                .unwrap_or_else(|error| panic!("body JSON for {}: {error}", case.name));
                assert_eq!(sent, *body, "request body for {}", case.name);
            }
            None => assert!(
                requests[0].body.is_none(),
                "unexpected body for {}",
                case.name
            ),
        }
    }
}

#[tokio::test]
async fn every_action_reports_missing_credentials_before_validating_arguments() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock.clone());
        let value = tool(case.name).call(Map::new(), &ctx).await;
        assert_eq!(value, auth_error(), "auth error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_maps_401_403_404_and_422_to_the_upstream_dictionary() {
    for case in cases() {
        for (status, body, expected) in [
            (
                401u16,
                "ignored".to_string(),
                json!({"error": "Invalid or expired GitHub token"}),
            ),
            (
                403,
                "ignored".to_string(),
                json!({"error": "Forbidden - check token permissions or rate limit"}),
            ),
            (
                404,
                "ignored".to_string(),
                json!({"error": "Resource not found"}),
            ),
            (
                422,
                json!({"message": "Validation failed"}).to_string(),
                json!({"error": "Validation error: Validation failed"}),
            ),
        ] {
            let mock = Arc::new(MockHttpClient::new().with_response_for(
                case.method,
                &case.url,
                status,
                body,
            ));
            let ctx = context(mock, TOKEN);
            let value = tool(case.name).call(args(&case.args), &ctx).await;
            assert_eq!(value, expected, "status {status} for {}", case.name);
        }
    }
}

#[tokio::test]
async fn other_http_errors_keep_the_message_or_raw_body_detail() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            case.method,
            &case.url,
            500,
            json!({"message": "boom"}).to_string(),
        ));
        let ctx = context(mock, TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "GitHub API error (HTTP 500): boom"}),
            "JSON detail for {}",
            case.name
        );

        let mock = Arc::new(MockHttpClient::new().with_response_for(
            case.method,
            &case.url,
            502,
            "plain failure",
        ));
        let ctx = context(mock, TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "GitHub API error (HTTP 502): plain failure"}),
            "text detail for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn a_422_without_a_json_message_uses_the_upstream_fallback() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/repos/octo/hello"),
        422,
        "not json",
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_repo").call(args(&repo_args()), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Validation error: Validation failed"})
    );
}

#[tokio::test]
async fn an_undecodable_success_body_becomes_an_empty_data_object() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/repos/octo/hello"),
        200,
        "not json",
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_repo").call(args(&repo_args()), &ctx).await;
    assert_eq!(value, json!({"success": true, "data": {}}));
}

#[tokio::test]
async fn transport_failures_keep_the_upstream_dictionaries_and_sanitise_secrets() {
    let repo_url = url("/repos/octo/hello");
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &repo_url));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_repo").call(args(&repo_args()), &ctx).await;
    assert_eq!(value, json!({"error": "Request timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &repo_url,
        "connection refused",
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_repo").call(args(&repo_args()), &ctx).await;
    assert_eq!(value, json!({"error": "Network error: connection refused"}));

    // A message mentioning the auth header must not be echoed (R-018).
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &repo_url,
        "Authorization: Bearer ghp_fake_test_token",
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_repo").call(args(&repo_args()), &ctx).await;
    assert_eq!(value, json!({"error": "Network error occurred"}));
}

#[tokio::test]
async fn path_parameters_reject_slashes_and_parent_segments() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    let checks = [
        (
            "github_get_repo",
            args(&[("owner", json!("a/b")), ("repo", json!("hello"))]),
            "Invalid owner: cannot contain '/' or '..'",
        ),
        (
            "github_get_repo",
            args(&[("owner", json!("octo")), ("repo", json!(".."))]),
            "Invalid repo: cannot contain '/' or '..'",
        ),
        (
            "github_get_branch",
            args(&[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("branch", json!("a..b")),
            ]),
            "Invalid branch: cannot contain '/' or '..'",
        ),
        (
            "github_get_user_profile",
            args(&[("username", json!("a/b"))]),
            "Invalid username: cannot contain '/' or '..'",
        ),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "sanitize for {name}");
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn missing_required_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    let checks = [
        (
            "github_get_repo",
            args(&[("owner", json!("octo"))]),
            "repo is required",
        ),
        ("github_search_repos", Map::new(), "query is required"),
        ("github_list_issues", Map::new(), "owner is required"),
        (
            "github_get_issue",
            args(&repo_args()),
            "issue_number is required",
        ),
        (
            "github_create_issue",
            args(&repo_args()),
            "title is required",
        ),
        (
            "github_update_issue",
            args(&repo_args()),
            "issue_number is required",
        ),
        (
            "github_get_pull_request",
            args(&repo_args()),
            "pull_number is required",
        ),
        (
            "github_create_pull_request",
            args(&[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("title", json!("T")),
                ("head", json!("feature")),
            ]),
            "base is required",
        ),
        ("github_search_code", Map::new(), "query is required"),
        (
            "github_get_branch",
            args(&repo_args()),
            "branch is required",
        ),
        (
            "github_get_user_profile",
            Map::new(),
            "username is required",
        ),
        ("github_get_user_emails", Map::new(), "username is required"),
        ("github_list_commits", Map::new(), "owner is required"),
        (
            "github_create_release",
            args(&repo_args()),
            "tag_name is required",
        ),
        ("github_list_workflow_runs", Map::new(), "owner is required"),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "missing args for {name}");
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn list_repos_defaults_to_the_authenticated_user() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/user/repos"),
        200,
        json!([{"id": 1}]).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("github_list_repos").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"success": true, "data": [{"id": 1}]}));
    let requests = mock.requests();
    assert_eq!(requests[0].url, url("/user/repos"));
    assert_eq!(
        requests[0].query,
        expected_query(&[
            ("visibility", "all"),
            ("sort", "updated"),
            ("per_page", "30"),
        ])
    );
}

#[tokio::test]
async fn workflow_runs_without_a_workflow_id_use_the_repository_endpoint() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/repos/octo/hello/actions/runs"),
        200,
        json!({"total_count": 0}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("github_list_workflow_runs")
        .call(args(&repo_args()), &ctx)
        .await;
    assert_eq!(value, json!({"success": true, "data": {"total_count": 0}}));
    let requests = mock.requests();
    assert_eq!(requests[0].url, url("/repos/octo/hello/actions/runs"));
    assert_eq!(requests[0].query, expected_query(&[("per_page", "20")]));
}

#[tokio::test]
async fn the_account_parameter_is_accepted_without_changing_the_credential() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/repos/octo/hello"),
        200,
        json!({"id": 1}).to_string(),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_repo")
        .call(
            args(&[
                ("owner", json!("octo")),
                ("repo", json!("hello")),
                ("account", json!("work")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "data": {"id": 1}}));
}

#[tokio::test]
async fn get_user_emails_collects_commit_authors_from_public_push_events() {
    let profile_url = url("/users/octocat");
    let events_url = url("/users/octocat/events/public");
    let profile = json!({"login": "octocat", "email": "public@example.com"});
    let events = json!([
        {
            "type": "PushEvent",
            "payload": {"commits": [
                {"author": {"email": "alice@example.com"}},
                {"author": {"email": "123+noreply@users.noreply.github.com"}},
                {"author": {"email": "alice@example.com"}},
                {"author": {"email": ""}},
                {"author": {"email": "not-an-email"}},
            ]},
        },
        {"type": "WatchEvent", "payload": {}},
    ]);
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&profile_url, 200, profile.to_string())
            .with_response_for(HttpMethod::Get, &events_url, 200, events.to_string()),
    );
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("github_get_user_emails")
        .call(args(&[("username", json!("octocat"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "username": "octocat",
            "emails": [{"email": "alice@example.com", "source": "commit"}],
            "total": 1,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, profile_url);
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[1].url, events_url);
    assert_eq!(requests[1].query, expected_query(&[("per_page", "30")]));
    assert_eq!(requests[1].headers, expected_headers(TOKEN));
}

#[tokio::test]
async fn get_user_emails_ignores_a_profile_error_and_non_200_events() {
    let profile_url = url("/users/octocat");
    let events_url = url("/users/octocat/events/public");

    // Profile 404 returns an error dictionary (not an exception) upstream, so
    // the events request still runs.
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &profile_url, 404, "not found")
            .with_response_for(HttpMethod::Get, &events_url, 500, "boom"),
    );
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_user_emails")
        .call(args(&[("username", json!("octocat"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"username": "octocat", "emails": [], "total": 0})
    );
}

#[tokio::test]
async fn get_user_emails_surfaces_transport_failures() {
    let profile_url = url("/users/octocat");
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &profile_url));
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_user_emails")
        .call(args(&[("username", json!("octocat"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request timed out"}));
}

#[tokio::test]
async fn get_user_emails_reports_an_undecodable_events_body() {
    let profile_url = url("/users/octocat");
    let events_url = url("/users/octocat/events/public");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &profile_url, 200, "{}")
            .with_response_for(HttpMethod::Get, &events_url, 200, "not json"),
    );
    let ctx = context(mock, TOKEN);
    let value = tool("github_get_user_emails")
        .call(args(&[("username", json!("octocat"))]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("Invalid JSON response: "),
        "unexpected payload: {value}"
    );
}
