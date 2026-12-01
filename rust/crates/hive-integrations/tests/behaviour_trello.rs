//! Behaviour parity for the Trello module (TOOL-06).
//!
//! All requests go through `MockHttpClient` (R-020). Success cases assert the
//! complete returned JSON plus method, URL, the exact `key`/`token`-first query
//! ordering, timeout and the absence of a body. Error cases cover credentials,
//! limit/description validation, required arguments, the status mapping and
//! transport failures.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::trello::{self, API_BASE};

const KEY: &str = "trello-test-key";
const TOKEN: &str = "trello-test-token";

fn tool(name: &str) -> RegisteredTool {
    trello::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("trello_key", KEY),
        ("trello_token", TOKEN),
        ("trello_api_key", ""),
        ("trello_api_token", ""),
    ]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("trello_key", ""),
        ("trello_token", ""),
        ("trello_api_key", ""),
        ("trello_api_token", ""),
    ]);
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

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut values = vec![
        ("key".to_string(), KEY.to_string()),
        ("token".to_string(), TOKEN.to_string()),
    ];
    values.extend(
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
    );
    values
}

fn assert_request(
    request: &hive_integrations::http::RecordedRequest,
    method: HttpMethod,
    target: &str,
    expected_query: Vec<(String, String)>,
) {
    assert_eq!(request.method, method);
    assert_eq!(request.url, target);
    assert_eq!(request.query, expected_query);
    assert!(request.headers.is_empty());
    assert_eq!(request.timeout, Duration::from_secs(30));
    assert!(!request.follow_redirects);
    assert!(request.body.is_none());
}

#[tokio::test]
async fn trello_list_boards_wraps_list_with_defaults() {
    let body = json!([{"id": "b1", "name": "Board", "url": "u"}]).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/members/me/boards"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("trello_list_boards")
        .call(args(&[("limit", json!(5))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"boards": [{"id": "b1", "name": "Board", "url": "u"}]})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/members/me/boards"),
        query(&[("fields", "id,name,url"), ("limit", "5")]),
    );
}

#[tokio::test]
async fn trello_get_member_joins_fields_and_passes_objects_through() {
    let body = json!({"id": "u1", "fullName": "Ada"}).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/members/alice"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("trello_get_member")
        .call(
            args(&[
                ("member_id", json!("alice")),
                ("fields", json!(["fullName", "username", "url"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": "u1", "fullName": "Ada"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/members/alice"),
        query(&[("fields", "fullName,username,url")]),
    );
}

#[tokio::test]
async fn trello_list_lists_and_cards_wrap_arrays() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("/boards/b1/lists"),
                200,
                json!([{"id": "l1", "name": "Todo", "closed": false}]).to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &url("/lists/l1/cards"),
                200,
                json!([{"id": "c1", "name": "Card"}]).to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let lists = tool("trello_list_lists")
        .call(args(&[("board_id", json!("b1"))]), &ctx)
        .await;
    assert_eq!(
        lists,
        json!({"lists": [{"id": "l1", "name": "Todo", "closed": false}]})
    );

    let cards = tool("trello_list_cards")
        .call(
            args(&[
                ("list_id", json!("l1")),
                ("fields", json!(["id", "name", "desc", "url"])),
                ("limit", json!(1000)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(cards, json!({"cards": [{"id": "c1", "name": "Card"}]}));

    let requests = mock.requests();
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &url("/boards/b1/lists"),
        query(&[("fields", "id,name,closed")]),
    );
    assert_request(
        &requests[1],
        HttpMethod::Get,
        &url("/lists/l1/cards"),
        query(&[("fields", "id,name,desc,url"), ("limit", "1000")]),
    );
}

#[tokio::test]
async fn trello_create_card_sends_optional_parameters() {
    let body = json!({"id": "c1", "name": "Card"}).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/cards"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("trello_create_card")
        .call(
            args(&[
                ("list_id", json!("l1")),
                ("name", json!("Card")),
                ("desc", json!("details")),
                ("due", json!("2026-01-01T00:00:00Z")),
                ("id_members", json!(["m1", "m2"])),
                ("id_labels", json!(["lab1"])),
                ("pos", json!("top")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": "c1", "name": "Card"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/cards"),
        query(&[
            ("idList", "l1"),
            ("name", "Card"),
            ("desc", "details"),
            ("due", "2026-01-01T00:00:00Z"),
            ("idMembers", "m1,m2"),
            ("idLabels", "lab1"),
            ("pos", "top"),
        ]),
    );
}

#[tokio::test]
async fn trello_create_card_omits_none_and_empty_lists() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/cards"),
        200,
        "{}".to_string(),
    ));
    let ctx = context(mock.clone());
    let _ = tool("trello_create_card")
        .call(
            args(&[
                ("list_id", json!("l1")),
                ("name", json!("Card")),
                ("id_members", json!([])),
                ("id_labels", json!([])),
            ]),
            &ctx,
        )
        .await;
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/cards"),
        query(&[("idList", "l1"), ("name", "Card")]),
    );
}

#[tokio::test]
async fn trello_move_and_update_card_use_put() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("/cards/c1"),
        200,
        "{}".to_string(),
    ));
    let ctx = context(mock.clone());

    let moved = tool("trello_move_card")
        .call(
            args(&[
                ("card_id", json!("c1")),
                ("list_id", json!("l2")),
                ("pos", json!("bottom")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(moved, json!({}));

    let updated = tool("trello_update_card")
        .call(
            args(&[
                ("card_id", json!("c1")),
                ("name", json!("New")),
                ("desc", json!("Desc")),
                ("due", json!("2026-02-02")),
                ("closed", json!(false)),
                ("list_id", json!("l3")),
                ("pos", json!("12")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(updated, json!({}));

    let requests = mock.requests();
    assert_request(
        &requests[0],
        HttpMethod::Put,
        &url("/cards/c1"),
        query(&[("idList", "l2"), ("pos", "bottom")]),
    );
    assert_request(
        &requests[1],
        HttpMethod::Put,
        &url("/cards/c1"),
        query(&[
            ("name", "New"),
            ("desc", "Desc"),
            ("due", "2026-02-02"),
            ("closed", "false"),
            ("idList", "l3"),
            ("pos", "12"),
        ]),
    );
}

#[tokio::test]
async fn trello_update_card_omits_closed_when_absent() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("/cards/c1"),
        200,
        "{}".to_string(),
    ));
    let ctx = context(mock.clone());
    let _ = tool("trello_update_card")
        .call(args(&[("card_id", json!("c1"))]), &ctx)
        .await;
    assert_request(
        &mock.requests()[0],
        HttpMethod::Put,
        &url("/cards/c1"),
        query(&[]),
    );
}

#[tokio::test]
async fn trello_add_comment_and_attachment() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Post,
                &url("/cards/c1/actions/comments"),
                200,
                json!({"id": "a1"}).to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &url("/cards/c1/attachments"),
                200,
                json!({"id": "att1"}).to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let comment = tool("trello_add_comment")
        .call(
            args(&[("card_id", json!("c1")), ("text", json!("hello"))]),
            &ctx,
        )
        .await;
    assert_eq!(comment, json!({"id": "a1"}));

    let attachment = tool("trello_add_attachment")
        .call(
            args(&[
                ("card_id", json!("c1")),
                ("attachment_url", json!("https://example.com/f")),
                ("name", json!("f")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(attachment, json!({"id": "att1"}));

    let requests = mock.requests();
    assert_request(
        &requests[0],
        HttpMethod::Post,
        &url("/cards/c1/actions/comments"),
        query(&[("text", "hello")]),
    );
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &url("/cards/c1/attachments"),
        query(&[("url", "https://example.com/f"), ("name", "f")]),
    );
}

#[tokio::test]
async fn trello_get_card_uses_full_field_set() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/cards/c1"),
        200,
        json!({"id": "c1", "members": [], "checklists": [], "attachments": []}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("trello_get_card")
        .call(args(&[("card_id", json!("c1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"id": "c1", "members": [], "checklists": [], "attachments": []})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/cards/c1"),
        query(&[
            ("fields", "all"),
            ("members", "true"),
            ("member_fields", "fullName,username"),
            ("checklists", "all"),
            ("checklist_fields", "name"),
            ("attachments", "true"),
            ("attachment_fields", "name,url"),
        ]),
    );
}

#[tokio::test]
async fn trello_create_list_sends_board_and_position() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/lists"),
        200,
        json!({"id": "l9", "name": "Doing"}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("trello_create_list")
        .call(
            args(&[
                ("board_id", json!("b1")),
                ("name", json!("Doing")),
                ("pos", json!("top")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": "l9", "name": "Doing"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("/lists"),
        query(&[("idBoard", "b1"), ("name", "Doing"), ("pos", "top")]),
    );
}

#[tokio::test]
async fn trello_search_cards_extracts_cards_and_count() {
    let body = json!({"cards": [{"id": "c1", "name": "Hit"}]}).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/search"),
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("trello_search_cards")
        .call(
            args(&[
                ("query", json!("hit")),
                ("board_id", json!("b1")),
                ("limit", json!(500)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"cards": [{"id": "c1", "name": "Hit"}], "count": 1})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/search"),
        query(&[
            ("query", "hit"),
            ("modelTypes", "cards"),
            ("cards_limit", "500"),
            ("idBoards", "b1"),
        ]),
    );
}

#[tokio::test]
async fn trello_search_cards_without_board_and_missing_cards() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/search"),
        200,
        json!({}).to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("trello_search_cards")
        .call(args(&[("query", json!("x"))]), &ctx)
        .await;
    assert_eq!(value, json!({"cards": [], "count": 0}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &url("/search"),
        query(&[
            ("query", "x"),
            ("modelTypes", "cards"),
            ("cards_limit", "10"),
        ]),
    );
}

#[tokio::test]
async fn trello_requires_credentials_without_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_key_context(mock.clone());
    assert_eq!(
        tool("trello_list_boards").call(Map::new(), &ctx).await,
        json!({
            "error": "Trello credentials not configured",
            "help": "Set TRELLO_API_KEY and TRELLO_API_TOKEN environment variables or configure via credential store",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn trello_validates_limits() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let expected = json!({
        "error": "limit must be between 1 and 1000",
        "field": "limit",
        "help": "Reduce the limit or paginate by calling again with a smaller limit to fetch additional results.",
    });
    assert_eq!(
        tool("trello_list_boards")
            .call(args(&[("limit", json!(0))]), &ctx)
            .await,
        expected
    );
    assert_eq!(
        tool("trello_list_cards")
            .call(
                args(&[("list_id", json!("l1")), ("limit", json!(1001))]),
                &ctx,
            )
            .await,
        expected
    );
    assert_eq!(
        tool("trello_search_cards")
            .call(args(&[("query", json!("x")), ("limit", json!(1001))]), &ctx)
            .await,
        expected
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn trello_validates_card_description_and_required_arguments() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let too_long = "x".repeat(16_385);
    let desc_error = json!({
        "error": "desc exceeds the 16384-character limit",
        "field": "desc",
        "help": "Trim the description and retry.",
    });
    assert_eq!(
        tool("trello_create_card")
            .call(
                args(&[
                    ("list_id", json!("l1")),
                    ("name", json!("Card")),
                    ("desc", json!(too_long)),
                ]),
                &ctx,
            )
            .await,
        desc_error
    );
    assert_eq!(
        tool("trello_update_card")
            .call(
                args(&[("card_id", json!("c1")), ("desc", json!(too_long))]),
                &ctx,
            )
            .await,
        desc_error
    );
    assert_eq!(
        tool("trello_create_card")
            .call(args(&[("list_id", json!("l1")), ("name", json!(""))]), &ctx)
            .await,
        json!({"error": "Card name is required"})
    );
    assert_eq!(
        tool("trello_add_comment")
            .call(args(&[("card_id", json!("c1")), ("text", json!(""))]), &ctx)
            .await,
        json!({"error": "Comment text is required"})
    );
    assert_eq!(
        tool("trello_add_attachment")
            .call(
                args(&[("card_id", json!("c1")), ("attachment_url", json!(""))]),
                &ctx,
            )
            .await,
        json!({"error": "attachment_url is required"})
    );
    assert_eq!(
        tool("trello_create_list")
            .call(
                args(&[("board_id", json!("b1")), ("name", json!(""))]),
                &ctx
            )
            .await,
        json!({"error": "List name is required"})
    );
    assert_eq!(
        tool("trello_search_cards")
            .call(args(&[("query", json!(""))]), &ctx)
            .await,
        json!({"error": "Search query is required"})
    );
    assert_eq!(
        tool("trello_list_lists").call(Map::new(), &ctx).await,
        json!({"error": "board_id is required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn trello_status_errors_match_upstream() {
    let target = url("/members/me");
    for (status, message) in [
        (401, "Invalid Trello API key or token".to_string()),
        (
            403,
            "Insufficient permissions. Check your Trello token scopes.".to_string(),
        ),
        (404, "Resource not found".to_string()),
        (
            429,
            "Trello rate limit exceeded. Try again later.".to_string(),
        ),
        (
            500,
            "Trello API error (HTTP 500): server exploded".to_string(),
        ),
    ] {
        let body = if status == 500 {
            json!({"message": "server exploded"}).to_string()
        } else {
            "ignored".to_string()
        };
        let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &target,
            status,
            body,
        )));
        assert_eq!(
            tool("trello_get_member").call(Map::new(), &ctx).await,
            json!({"error": message})
        );
    }

    // A non-JSON error body is reported verbatim.
    let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &target,
        500,
        "raw failure",
    )));
    assert_eq!(
        tool("trello_get_member").call(Map::new(), &ctx).await,
        json!({"error": "Trello API error (HTTP 500): raw failure"})
    );
}

#[tokio::test]
async fn trello_non_json_success_becomes_result_and_transport_errors_surface() {
    let ctx = context(Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/members/me"),
        200,
        "plain text",
    )));
    assert_eq!(
        tool("trello_get_member").call(Map::new(), &ctx).await,
        json!({"result": "plain text"})
    );

    let ctx = context(Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url("/members/me")),
    ));
    assert_eq!(
        tool("trello_get_member").call(Map::new(), &ctx).await,
        json!({"error": "Trello request failed: timeout"})
    );

    let ctx = context(Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/members/me"),
        "dns",
    )));
    assert_eq!(
        tool("trello_get_member").call(Map::new(), &ctx).await,
        json!({"error": "Trello request failed: dns"})
    );
}

#[tokio::test]
async fn trello_transport_errors_redact_the_secret_query_values() {
    // R-018: the key/token travel in the query string, so a transport message
    // echoing the URL must not leak them.
    let message =
        format!("error sending request for url ({API_BASE}/members/me?key={KEY}&token={TOKEN})");
    let ctx = context(Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/members/me"),
        &message,
    )));
    let value = tool("trello_get_member").call(Map::new(), &ctx).await;
    let error = value["error"].as_str().expect("error");
    assert!(!error.contains(KEY), "leaked key: {error}");
    assert!(!error.contains(TOKEN), "leaked token: {error}");
    assert_eq!(error.matches("[REDACTED]").count(), 2, "{error}");
}

#[tokio::test]
async fn move_card_requires_card_and_list_ids() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("trello_move_card")
        .call(
            args(&[("card_id", json!("")), ("list_id", json!("l1"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "card_id is required"}));
    let value = tool("trello_move_card")
        .call(
            args(&[("card_id", json!("c1")), ("list_id", json!(""))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "list_id is required"}));
    assert!(mock.requests().is_empty());
}
