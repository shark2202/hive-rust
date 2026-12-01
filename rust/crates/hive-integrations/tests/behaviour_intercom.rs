//! Behaviour parity for the Intercom module (TOOL-08).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete
//! JSON plus method, URL, query, headers, body and timeout, and an error path
//! (credential guard, validation objects, status table, the lazy `/me` lookup
//! and transport failures with token redaction R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::intercom::{self, API_BASE, API_VERSION};

const TOKEN: &str = "intercom-token";

fn tool(name: &str) -> RegisteredTool {
    intercom::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("intercom", TOKEN)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("intercom", "")]);
    ToolContext::new(mock, Arc::new(credentials))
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

fn headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
        ("Intercom-Version".to_string(), API_VERSION.to_string()),
    ]
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn assert_request(
    request: &RecordedRequest,
    method: HttpMethod,
    target: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
    timeout: Duration,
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
    assert_eq!(request.timeout, timeout, "timeout for {target}");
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
    for registered in intercom::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Intercom credentials not configured",
                "help": "Set INTERCOM_ACCESS_TOKEN environment variable or configure via credential store",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn search_conversations_without_filters_uses_recent_query() {
    let response = json!({"type": "conversation.list", "data": []});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations/search"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_search_conversations")
        .call(args(&[("limit", json!(20))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/conversations/search"),
        Vec::new(),
        Some(json!({
            "query": {"field": "created_at", "operator": ">", "value": 0},
            "pagination": {"per_page": 20},
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn search_conversations_builds_and_filters() {
    let tags = json!({"data": [{"id": "tag1", "name": "vip"}]});
    let response = json!({"type": "conversation.list", "data": []});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &url("/tags"), 200, tags.to_string())
            .with_response_for(
                HttpMethod::Post,
                &url("/conversations/search"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("intercom_search_conversations")
        .call(
            args(&[
                ("status", json!("open")),
                ("assignee_id", json!("adm1")),
                ("tag", json!("vip")),
                ("created_after", json!("1970-01-01")),
                ("limit", json!(150)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &url("/tags"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &url("/conversations/search"),
        Vec::new(),
        Some(json!({
            "query": {
                "operator": "AND",
                "value": [
                    {"field": "state", "operator": "=", "value": "open"},
                    {"field": "admin_assignee_id", "operator": "=", "value": "adm1"},
                    {"field": "tag_ids", "operator": "IN", "value": ["tag1"]},
                    {"field": "created_at", "operator": ">", "value": 0},
                ],
            },
            "pagination": {"per_page": 150},
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn get_conversation_success_requests_plaintext() {
    let response = json!({"id": "c1", "title": "Help"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations/c1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_get_conversation")
        .call(args(&[("conversation_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/conversations/c1"),
        q(&[("display_as", "plaintext")]),
        None,
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn get_contact_by_id_success() {
    let response = json!({"id": "c1", "email": "a@b.c"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/contacts/c1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_get_contact")
        .call(args(&[("contact_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/contacts/c1"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn get_contact_by_email_falls_back_to_search() {
    let response = json!({"data": [{"id": "c2", "email": "a@b.c"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/contacts/search"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_get_contact")
        .call(args(&[("email", json!("a@b.c"))]), &ctx)
        .await;
    assert_eq!(value, json!({"id": "c2", "email": "a@b.c"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/contacts/search"),
        Vec::new(),
        Some(json!({
            "query": {"field": "email", "operator": "=", "value": "a@b.c"},
            "pagination": {"per_page": 1},
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn search_contacts_success_builds_or_query() {
    let response = json!({"type": "list", "data": []});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/contacts/search"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_search_contacts")
        .call(args(&[("query", json!("ada"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/contacts/search"),
        Vec::new(),
        Some(json!({
            "query": {
                "operator": "OR",
                "value": [
                    {"field": "email", "operator": "=", "value": "ada"},
                    {"field": "name", "operator": "~", "value": "ada"},
                ],
            },
            "pagination": {"per_page": 20},
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn add_note_fetches_admin_then_replies() {
    let me = json!({"id": 7, "name": "Admin"});
    let response = json!({"id": "c1", "parts": []});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &url("/me"), 200, me.to_string())
            .with_response_for(
                HttpMethod::Post,
                &url("/conversations/c1/reply"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("intercom_add_note")
        .call(
            args(&[("conversation_id", json!("c1")), ("body", json!("note"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &url("/me"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &url("/conversations/c1/reply"),
        Vec::new(),
        Some(json!({
            "type": "admin",
            "admin_id": "7",
            "message_type": "note",
            "body": "note",
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn add_tag_to_conversation_creates_tag_and_attaches() {
    let tag = json!({"id": "tag1", "name": "vip"});
    let me = json!({"id": 7});
    let response = json!({"id": "tag1"});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, &url("/tags"), 200, tag.to_string())
            .with_response_for(HttpMethod::Get, &url("/me"), 200, me.to_string())
            .with_response_for(
                HttpMethod::Post,
                &url("/conversations/c1/tags"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("intercom_add_tag")
        .call(
            args(&[("name", json!("vip")), ("conversation_id", json!("c1"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_request(
        &requests[0],
        HttpMethod::Post,
        &url("/tags"),
        Vec::new(),
        Some(json!({"name": "vip"})),
        Duration::from_secs(30),
    );
    assert_request(
        &requests[1],
        HttpMethod::Get,
        &url("/me"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
    assert_request(
        &requests[2],
        HttpMethod::Post,
        &url("/conversations/c1/tags"),
        Vec::new(),
        Some(json!({"id": "tag1", "admin_id": "7"})),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn add_tag_to_contact_skips_admin_lookup() {
    let tag = json!({"id": 5, "name": "vip"});
    let response = json!({"id": "c1"});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, &url("/tags"), 200, tag.to_string())
            .with_response_for(
                HttpMethod::Post,
                &url("/contacts/c1/tags"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("intercom_add_tag")
        .call(
            args(&[("name", json!("vip")), ("contact_id", json!("c1"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &url("/contacts/c1/tags"),
        Vec::new(),
        Some(json!({"id": "5"})),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn assign_conversation_success() {
    let me = json!({"id": "admin-1"});
    let response = json!({"id": "c1"});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &url("/me"), 200, me.to_string())
            .with_response_for(
                HttpMethod::Post,
                &url("/conversations/c1/parts"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("intercom_assign_conversation")
        .call(
            args(&[
                ("conversation_id", json!("c1")),
                ("assignee_id", json!("a1")),
                ("assignee_type", json!("team")),
                ("body", json!("note")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &url("/conversations/c1/parts"),
        Vec::new(),
        Some(json!({
            "type": "admin",
            "admin_id": "admin-1",
            "assignee_id": "a1",
            "assignee_type": "team",
            "message_type": "assignment",
            "body": "note",
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn list_teams_success() {
    let response = json!({"type": "team.list", "teams": [{"id": "t1"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/teams"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_list_teams").call(Map::new(), &ctx).await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/teams"),
        Vec::new(),
        None,
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn close_conversation_success_omits_empty_body() {
    let me = json!({"id": 7});
    let response = json!({"id": "c1"});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &url("/me"), 200, me.to_string())
            .with_response_for(
                HttpMethod::Post,
                &url("/conversations/c1/parts"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("intercom_close_conversation")
        .call(args(&[("conversation_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &url("/conversations/c1/parts"),
        Vec::new(),
        Some(json!({
            "type": "admin",
            "admin_id": "7",
            "message_type": "close",
        })),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn create_contact_success_omits_empty_fields() {
    let response = json!({"type": "contact", "id": "c1"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/contacts"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_create_contact")
        .call(
            args(&[
                ("email", json!("a@b.c")),
                ("name", json!("Ada")),
                ("phone", json!("")),
                ("external_id", json!("")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/contacts"),
        Vec::new(),
        Some(json!({"role": "user", "email": "a@b.c", "name": "Ada"})),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn list_conversations_success_paginates() {
    let response = json!({"type": "conversation.list", "data": [], "pages": {}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("intercom_list_conversations")
        .call(
            args(&[("limit", json!(25)), ("starting_after", json!("cur"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/conversations"),
        q(&[
            ("per_page", "25"),
            ("display_as", "plaintext"),
            ("starting_after", "cur"),
        ]),
        None,
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("/conversations/c1"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("intercom_get_conversation")
            .call(args(&[("conversation_id", json!("c1"))]), &ctx)
            .await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({"error": "Invalid or expired Intercom access token"})
    );
    assert_eq!(
        call(403, "{}").await,
        json!({"error": "Insufficient permissions. Check your Intercom app scopes."})
    );
    assert_eq!(
        call(404, "{}").await,
        json!({"error": "Resource not found"})
    );
    assert_eq!(
        call(429, "{}").await,
        json!({"error": "Intercom rate limit exceeded. Try again later."})
    );
    assert_eq!(
        call(500, r#"{"errors": [{"message": "boom"}]}"#).await,
        json!({"error": "Intercom API error (HTTP 500): boom"})
    );
    assert_eq!(
        call(500, r#"{"errors": []}"#).await,
        json!({"error": "Intercom API error (HTTP 500): {\"errors\": []}"})
    );
    assert_eq!(
        call(200, "not json").await,
        json!({"error": "Invalid JSON response: not json"})
    );
}

#[tokio::test]
async fn validation_errors_match_upstream() {
    async fn call(name: &str, pairs: &[(&str, Value)]) -> Value {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock);
        tool(name).call(args(pairs), &ctx).await
    }

    assert_eq!(
        call("intercom_search_conversations", &[("limit", json!(0))]).await,
        json!({"error": "limit must be between 1 and 150"})
    );
    assert_eq!(
        call("intercom_search_conversations", &[("limit", json!(151))]).await,
        json!({"error": "limit must be between 1 and 150"})
    );
    assert_eq!(
        call(
            "intercom_search_conversations",
            &[("status", json!("pending"))],
        )
        .await,
        json!({"error": "status must be 'open', 'closed', or 'snoozed'"})
    );
    assert_eq!(
        call(
            "intercom_search_conversations",
            &[("created_after", json!("not-a-date"))],
        )
        .await,
        json!({"error": "created_after must be a valid ISO date string (e.g., '2026-01-15')"})
    );
    assert_eq!(
        call("intercom_get_contact", &[]).await,
        json!({"error": "Either contact_id or email must be provided"})
    );
    assert_eq!(
        call("intercom_add_tag", &[("name", json!("vip"))]).await,
        json!({"error": "Either conversation_id or contact_id must be provided"})
    );
    assert_eq!(
        call(
            "intercom_add_tag",
            &[
                ("name", json!("vip")),
                ("conversation_id", json!("c1")),
                ("contact_id", json!("c2")),
            ],
        )
        .await,
        json!({"error": "Provide conversation_id or contact_id, not both"})
    );
    assert_eq!(
        call(
            "intercom_assign_conversation",
            &[
                ("conversation_id", json!("c1")),
                ("assignee_id", json!("a1")),
                ("assignee_type", json!("bot")),
            ],
        )
        .await,
        json!({"error": "assignee_type must be 'admin' or 'team'"})
    );
    assert_eq!(
        call(
            "intercom_close_conversation",
            &[("conversation_id", json!(""))]
        )
        .await,
        json!({"error": "conversation_id is required"})
    );
    assert_eq!(
        call("intercom_create_contact", &[("role", json!("Admin"))]).await,
        json!({"error": "role must be 'user' or 'lead'"})
    );
    assert_eq!(
        call(
            "intercom_search_contacts",
            &[("query", json!("x")), ("limit", json!(0))]
        )
        .await,
        json!({"error": "limit must be between 1 and 150"})
    );
}

#[tokio::test]
async fn tag_resolution_failures_match_upstream() {
    let tags = json!({"data": [{"id": "tag1", "name": "vip"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tags"),
        200,
        tags.to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("intercom_search_conversations")
        .call(args(&[("tag", json!("missing"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Tag not found: missing"}));
    assert_eq!(mock.requests().len(), 1);

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/tags"),
        500,
        "oops",
    ));
    let ctx = context(mock);
    let value = tool("intercom_search_conversations")
        .call(args(&[("tag", json!("vip"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Intercom API error (HTTP 500): oops"})
    );
}

#[tokio::test]
async fn admin_lookup_failure_prevents_the_write() {
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Get, &url("/me"), 401, "{}"));
    let ctx = context(mock.clone());
    let value = tool("intercom_add_note")
        .call(
            args(&[("conversation_id", json!("c1")), ("body", json!("note"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Invalid or expired Intercom access token"})
    );
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn transport_failures_redact_the_token() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("/conversations/c1")),
    );
    let ctx = context(mock);
    let value = tool("intercom_get_conversation")
        .call(args(&[("conversation_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Request timed out"}));

    let message = format!("tls failure for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/conversations/c1"),
        &message,
    ));
    let ctx = context(mock);
    let value = tool("intercom_get_conversation")
        .call(args(&[("conversation_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: tls failure for [REDACTED]"})
    );
}

#[tokio::test]
async fn missing_required_arguments_return_upstream_style_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("intercom_get_conversation")
        .call(Map::new(), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Missing required argument: 'conversation_id'"})
    );
    let value = tool("intercom_add_note")
        .call(args(&[("conversation_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Missing required argument: 'body'"}));
    assert!(mock.requests().is_empty());
}
