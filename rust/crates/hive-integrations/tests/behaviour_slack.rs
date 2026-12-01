//! Behaviour parity for the Slack module (TOOL-05).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Success cases assert the complete returned JSON plus the
//! method, URL, query ordering, headers, body and timeout of every call.
//! Error cases cover the credential guard for all 51 actions, the Slack
//! `ok:false` message table, HTTP statuses, transport failures, invalid JSON,
//! multi-step failures and argument validation.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::slack::{self, API_BASE, SEARCH_TOKEN_HELP, SEARCH_TOKEN_HINT};

const TOKEN: &str = "xoxb-test-token";
const USER_TOKEN: &str = "xoxp-test-token";
const WEBHOOK: &str = "https://hooks.slack.com/triggers/T1/123/abc";

fn tool(name: &str) -> RegisteredTool {
    slack::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("slack", TOKEN), ("slack_user", USER_TOKEN)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("slack", ""), ("slack_user", "")]);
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

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn bot_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
    ]
}

fn user_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {USER_TOKEN}")),
        (
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        ),
    ]
}

fn assert_request(
    request: &RecordedRequest,
    method: HttpMethod,
    target: &str,
    expected_query: Vec<(String, String)>,
    expected_headers: Vec<(String, String)>,
    expected_body: Option<String>,
    timeout: Duration,
) {
    assert_eq!(request.method, method, "method for {target}");
    assert_eq!(request.url, target, "url");
    assert_eq!(request.query, expected_query, "query for {target}");
    assert_eq!(request.headers, expected_headers, "headers for {target}");
    assert_eq!(request.body, expected_body, "body for {target}");
    assert_eq!(request.timeout, timeout, "timeout for {target}");
    assert!(!request.follow_redirects);
}

fn assert_get(
    request: &RecordedRequest,
    path: &str,
    expected_query: Vec<(String, String)>,
    token: &str,
) {
    let headers = if token == USER_TOKEN {
        user_headers()
    } else {
        bot_headers()
    };
    assert_request(
        request,
        HttpMethod::Get,
        &url(path),
        expected_query,
        headers,
        None,
        Duration::from_secs(30),
    );
}

fn assert_post(request: &RecordedRequest, path: &str, body: &Value, token: &str) {
    let headers = if token == USER_TOKEN {
        user_headers()
    } else {
        bot_headers()
    };
    assert_request(
        request,
        HttpMethod::Post,
        &url(path),
        Vec::new(),
        headers,
        Some(body.to_string()),
        Duration::from_secs(30),
    );
}

fn auth_error() -> Value {
    json!({
        "error": "Slack credentials not configured",
        "help": "Set SLACK_BOT_TOKEN environment variable or configure via credential store",
    })
}

// ---------------------------------------------------------------------------
// Messages, channels, history
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_send_message_success() {
    let response = json!({
        "ok": true,
        "channel": "C1",
        "ts": "1.2",
        "message": {"text": "hello"},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_send_message")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("text", json!("hello")),
                ("thread_ts", json!("9.9")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "channel": "C1",
            "ts": "1.2",
            "message": {"text": "hello"},
        })
    );
    assert_post(
        &mock.requests()[0],
        "/chat.postMessage",
        &json!({"channel": "C1", "text": "hello", "thread_ts": "9.9"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_list_channels_success() {
    let response = json!({
        "ok": true,
        "channels": [
            {"id": "C1", "name": "general", "is_private": false, "num_members": 50, "topic": {"value": "hi"}},
            {"id": "C2", "name": "random"}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_channels").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "channels": [
                {"id": "C1", "name": "general", "is_private": false, "num_members": 50, "topic": "hi"},
                {"id": "C2", "name": "random", "is_private": false, "num_members": 0, "topic": ""}
            ],
            "count": 2,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/conversations.list",
        q(&[
            ("types", "public_channel,private_channel"),
            ("limit", "100"),
            ("exclude_archived", "true"),
        ]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_get_channel_history_success() {
    let response = json!({
        "ok": true,
        "messages": [
            {"ts": "1.1", "user": "U1", "text": "hello", "type": "message", "thread_ts": "1.0"},
            {"ts": "1.2", "user": "U2", "text": "hi", "type": "message"}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.history"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_channel_history")
        .call(args(&[("channel", json!("C1")), ("limit", json!(5))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "messages": [
                {"ts": "1.1", "user": "U1", "text": "hello", "type": "message", "thread_ts": "1.0"},
                {"ts": "1.2", "user": "U2", "text": "hi", "type": "message", "thread_ts": null}
            ],
            "count": 2,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/conversations.history",
        q(&[("channel", "C1"), ("limit", "5")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_add_reaction_strips_colons() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/reactions.add"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_add_reaction")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("timestamp", json!("1.2")),
                ("emoji", json!(":thumbsup:")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_post(
        &mock.requests()[0],
        "/reactions.add",
        &json!({"channel": "C1", "timestamp": "1.2", "name": "thumbsup"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_get_user_info_success() {
    let response = json!({
        "ok": true,
        "user": {
            "id": "U1",
            "name": "jdoe",
            "real_name": "John Doe",
            "is_admin": false,
            "is_bot": false,
            "tz": "America/Los_Angeles",
            "profile": {"email": "jdoe@example.com", "title": "Engineer"}
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/users.info"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_user_info")
        .call(args(&[("user_id", json!("U1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "user": {
                "id": "U1",
                "name": "jdoe",
                "real_name": "John Doe",
                "email": "jdoe@example.com",
                "title": "Engineer",
                "is_admin": false,
                "is_bot": false,
                "tz": "America/Los_Angeles",
            },
        })
    );
    assert_get(
        &mock.requests()[0],
        "/users.info",
        q(&[("user", "U1")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_update_message_success() {
    let response = json!({"ok": true, "channel": "C1", "ts": "1.2", "text": "new"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.update"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_update_message")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("ts", json!("1.2")),
                ("text", json!("new")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "channel": "C1", "ts": "1.2"})
    );
    assert_post(
        &mock.requests()[0],
        "/chat.update",
        &json!({"channel": "C1", "ts": "1.2", "text": "new"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_delete_message_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.delete"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_delete_message")
        .call(
            args(&[("channel", json!("C1")), ("ts", json!("1.2"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_post(
        &mock.requests()[0],
        "/chat.delete",
        &json!({"channel": "C1", "ts": "1.2"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_schedule_message_success() {
    let response = json!({
        "ok": true,
        "channel": "C1",
        "scheduled_message_id": "Q1",
        "post_at": 1769865600,
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.scheduleMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_schedule_message")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("text", json!("later")),
                ("post_at", json!(1769865600)),
                ("thread_ts", json!("9.9")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "scheduled_message_id": "Q1",
            "post_at": 1769865600,
        })
    );
    assert_post(
        &mock.requests()[0],
        "/chat.scheduleMessage",
        &json!({
            "channel": "C1",
            "text": "later",
            "post_at": 1769865600,
            "thread_ts": "9.9",
        }),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_create_channel_success() {
    let response = json!({
        "ok": true,
        "channel": {"id": "C9", "name": "new-channel", "is_private": true},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.create"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_create_channel")
        .call(
            args(&[("name", json!("new-channel")), ("is_private", json!(true))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "channel": {"id": "C9", "name": "new-channel", "is_private": true},
        })
    );
    assert_post(
        &mock.requests()[0],
        "/conversations.create",
        &json!({"name": "new-channel", "is_private": true}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_archive_channel_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.archive"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_archive_channel")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_post(
        &mock.requests()[0],
        "/conversations.archive",
        &json!({"channel": "C1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_invite_to_channel_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.invite"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_invite_to_channel")
        .call(
            args(&[("channel", json!("C1")), ("user_ids", json!("U1,U2"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_post(
        &mock.requests()[0],
        "/conversations.invite",
        &json!({"channel": "C1", "users": "U1,U2"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_set_channel_topic_success() {
    let response = json!({"ok": true, "topic": "New topic"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.setTopic"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_set_channel_topic")
        .call(
            args(&[("channel", json!("C1")), ("topic", json!("New topic"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "topic": "New topic"}));
    assert_post(
        &mock.requests()[0],
        "/conversations.setTopic",
        &json!({"channel": "C1", "topic": "New topic"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_remove_reaction_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/reactions.remove"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_remove_reaction")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("timestamp", json!("1.2")),
                ("emoji", json!(":x:")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_post(
        &mock.requests()[0],
        "/reactions.remove",
        &json!({"channel": "C1", "timestamp": "1.2", "name": "x"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_list_users_filters_deleted_and_defaults() {
    let response = json!({
        "ok": true,
        "members": [
            {"id": "U1", "name": "alice", "real_name": "Alice"},
            {"id": "U2", "name": "bob", "real_name": "Bob", "is_admin": true, "is_bot": false},
            {"id": "U3", "name": "gone", "deleted": true}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/users.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_users")
        .call(args(&[("limit", json!(7))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "users": [
                {"id": "U1", "name": "alice", "real_name": "Alice", "is_admin": false, "is_bot": false},
                {"id": "U2", "name": "bob", "real_name": "Bob", "is_admin": true, "is_bot": false}
            ],
            "count": 2,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/users.list",
        q(&[("limit", "7")]),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Files, search, threads, pins, bookmarks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_upload_file_three_step_flow() {
    let upload_url = "https://files.slack.com/upload/v1/abc";
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("/files.getUploadURLExternal"),
                200,
                json!({"ok": true, "upload_url": upload_url, "file_id": "F1"}).to_string(),
            )
            .with_response_for(HttpMethod::Post, upload_url, 200, "")
            .with_response_for(
                HttpMethod::Post,
                &url("/files.completeUploadExternal"),
                200,
                json!({
                    "ok": true,
                    "files": [{
                        "id": "F1",
                        "name": "report.csv",
                        "title": "Report",
                        "permalink": "https://p",
                    }],
                })
                .to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("slack_upload_file")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("content", json!("a,b,c")),
                ("filename", json!("report.csv")),
                ("title", json!("Report")),
                ("comment", json!("done")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "file": {"id": "F1", "name": "report.csv", "title": "Report", "permalink": "https://p"},
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_get(
        &requests[0],
        "/files.getUploadURLExternal",
        q(&[("filename", "report.csv"), ("length", "5")]),
        TOKEN,
    );
    assert_request(
        &requests[1],
        HttpMethod::Post,
        upload_url,
        Vec::new(),
        vec![(
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        )],
        Some("a,b,c".to_string()),
        Duration::from_secs(60),
    );
    assert_post(
        &requests[2],
        "/files.completeUploadExternal",
        &json!({
            "files": [{"id": "F1", "title": "Report"}],
            "channel_id": "C1",
            "initial_comment": "done",
        }),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_search_messages_uses_user_token() {
    let response = json!({
        "ok": true,
        "messages": {
            "total": 2,
            "matches": [
                {
                    "text": "Hello world",
                    "user": "U1",
                    "ts": "1.1",
                    "channel": {"name": "general"},
                    "permalink": "https://p1"
                },
                {"text": "Hello there", "user": "U2", "ts": "1.2"}
            ]
        }
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/search.messages"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_search_messages")
        .call(
            args(&[("query", json!("Hello")), ("count", json!(5))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "total": 2,
            "messages": [
                {"text": "Hello world", "user": "U1", "channel": "general", "ts": "1.1", "permalink": "https://p1"},
                {"text": "Hello there", "user": "U2", "channel": null, "ts": "1.2", "permalink": null}
            ],
        })
    );
    assert_get(
        &mock.requests()[0],
        "/search.messages",
        q(&[
            ("query", "Hello"),
            ("count", "5"),
            ("sort", "timestamp"),
            ("sort_dir", "desc"),
        ]),
        USER_TOKEN,
    );
}

#[tokio::test]
async fn slack_search_messages_token_hint() {
    let response = json!({"ok": false, "error": "not_allowed_token_type"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/search.messages"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_search_messages")
        .call(args(&[("query", json!("Hello"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": SEARCH_TOKEN_HINT,
            "error_code": "not_allowed_token_type",
            "help": SEARCH_TOKEN_HELP,
        })
    );
}

#[tokio::test]
async fn slack_get_thread_replies_success() {
    let response = json!({
        "ok": true,
        "messages": [
            {"ts": "1.0", "user": "U1", "text": "parent"},
            {"ts": "1.1", "user": "U2", "text": "reply"}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.replies"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_thread_replies")
        .call(
            args(&[("channel", json!("C1")), ("thread_ts", json!("1.0"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "messages": [
                {"ts": "1.0", "user": "U1", "text": "parent"},
                {"ts": "1.1", "user": "U2", "text": "reply"}
            ],
            "count": 2,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/conversations.replies",
        q(&[("channel", "C1"), ("ts", "1.0"), ("limit", "50")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_pin_and_unpin_success() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Post,
                &url("/pins.add"),
                200,
                json!({"ok": true}).to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &url("/pins.remove"),
                200,
                json!({"ok": true}).to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let pinned = tool("slack_pin_message")
        .call(
            args(&[("channel", json!("C1")), ("timestamp", json!("1.2"))]),
            &ctx,
        )
        .await;
    assert_eq!(pinned, json!({"success": true}));
    let unpinned = tool("slack_unpin_message")
        .call(
            args(&[("channel", json!("C1")), ("timestamp", json!("1.2"))]),
            &ctx,
        )
        .await;
    assert_eq!(unpinned, json!({"success": true}));
    let requests = mock.requests();
    assert_post(
        &requests[0],
        "/pins.add",
        &json!({"channel": "C1", "timestamp": "1.2"}),
        TOKEN,
    );
    assert_post(
        &requests[1],
        "/pins.remove",
        &json!({"channel": "C1", "timestamp": "1.2"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_list_pins_success() {
    let response = json!({
        "ok": true,
        "items": [
            {"type": "message", "created": 1234567890, "message": {"text": "Important"}},
            {"type": "message", "created": 1234567891}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/pins.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_pins")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "pins": [
                {"type": "message", "created": 1234567890, "message": "Important"},
                {"type": "message", "created": 1234567891, "message": null}
            ],
            "count": 2,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/pins.list",
        q(&[("channel", "C1")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_add_bookmark_success() {
    let response = json!({
        "ok": true,
        "bookmark": {"id": "B1", "title": "Docs", "link": "https://docs"},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/bookmarks.add"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_add_bookmark")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("title", json!("Docs")),
                ("link", json!("https://docs")),
                ("emoji", json!(":book:")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "bookmark": {"id": "B1", "title": "Docs", "link": "https://docs"},
        })
    );
    assert_post(
        &mock.requests()[0],
        "/bookmarks.add",
        &json!({
            "channel_id": "C1",
            "title": "Docs",
            "type": "link",
            "link": "https://docs",
            "emoji": ":book:",
        }),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Scheduled messages, DMs, utilities
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_list_scheduled_messages_success() {
    let response = json!({
        "ok": true,
        "scheduled_messages": [
            {"id": "Q1", "channel_id": "C1", "post_at": 1769865600, "text": "Reminder"}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.scheduledMessages.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_scheduled_messages")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "scheduled_messages": [
                {"id": "Q1", "channel_id": "C1", "post_at": 1769865600, "text": "Reminder"}
            ],
            "count": 1,
        })
    );
    assert_post(
        &mock.requests()[0],
        "/chat.scheduledMessages.list",
        &json!({"channel": "C1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_delete_scheduled_message_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.deleteScheduledMessage"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_delete_scheduled_message")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("scheduled_message_id", json!("Q1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true}));
    assert_post(
        &mock.requests()[0],
        "/chat.deleteScheduledMessage",
        &json!({"channel": "C1", "scheduled_message_id": "Q1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_send_dm_opens_channel_then_posts() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Post,
                &url("/conversations.open"),
                200,
                json!({"ok": true, "channel": {"id": "D1"}}).to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &url("/chat.postMessage"),
                200,
                json!({"ok": true, "channel": "D1", "ts": "1.2"}).to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("slack_send_dm")
        .call(
            args(&[("user_id", json!("U1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "channel": "D1", "ts": "1.2"})
    );
    let requests = mock.requests();
    assert_post(
        &requests[0],
        "/conversations.open",
        &json!({"users": "U1"}),
        TOKEN,
    );
    assert_post(
        &requests[1],
        "/chat.postMessage",
        &json!({"channel": "D1", "text": "hi"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_get_permalink_success() {
    let response = json!({"ok": true, "permalink": "https://workspace.slack.com/archives/C1/p1"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/chat.getPermalink"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_permalink")
        .call(
            args(&[("channel", json!("C1")), ("message_ts", json!("1.2"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "permalink": "https://workspace.slack.com/archives/C1/p1"})
    );
    assert_get(
        &mock.requests()[0],
        "/chat.getPermalink",
        q(&[("channel", "C1"), ("message_ts", "1.2")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_send_ephemeral_success() {
    let response = json!({"ok": true, "message_ts": "1.2"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postEphemeral"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_send_ephemeral")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("user_id", json!("U1")),
                ("text", json!("secret")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "message_ts": "1.2"}));
    assert_post(
        &mock.requests()[0],
        "/chat.postEphemeral",
        &json!({"channel": "C1", "user": "U1", "text": "secret"}),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Block Kit and views
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_post_blocks_success() {
    let response = json!({"ok": true, "channel": "C1", "ts": "1.2"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let blocks = json!([{"type": "section", "text": {"type": "mrkdwn", "text": "*Hi*"}}]);
    let value = tool("slack_post_blocks")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("blocks", json!(blocks.to_string())),
                ("text", json!("Fallback")),
                ("thread_ts", json!("9.9")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "channel": "C1", "ts": "1.2"})
    );
    assert_post(
        &mock.requests()[0],
        "/chat.postMessage",
        &json!({
            "channel": "C1",
            "text": "Fallback",
            "thread_ts": "9.9",
            "blocks": blocks,
        }),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_open_modal_truncates_title_and_builds_view() {
    let response = json!({"ok": true, "view": {"id": "V1"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/views.open"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let blocks = json!([{"type": "input"}]);
    let value = tool("slack_open_modal")
        .call(
            args(&[
                ("trigger_id", json!("t1")),
                ("title", json!("ABCDEFGHIJKLMNOPQRSTUVWXYZ")),
                ("blocks", json!(blocks.to_string())),
                ("callback_id", json!("cb1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "view_id": "V1"}));
    assert_post(
        &mock.requests()[0],
        "/views.open",
        &json!({
            "trigger_id": "t1",
            "view": {
                "type": "modal",
                "title": {"type": "plain_text", "text": "ABCDEFGHIJKLMNOPQRSTUVWX"},
                "submit": {"type": "plain_text", "text": "Submit"},
                "close": {"type": "plain_text", "text": "Cancel"},
                "blocks": blocks,
                "callback_id": "cb1",
            },
        }),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_update_home_tab_success() {
    let response = json!({"ok": true, "view": {"id": "V2"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/views.publish"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let blocks = json!([{"type": "section"}]);
    let value = tool("slack_update_home_tab")
        .call(
            args(&[
                ("user_id", json!("U1")),
                ("blocks", json!(blocks.to_string())),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "view_id": "V2"}));
    assert_post(
        &mock.requests()[0],
        "/views.publish",
        &json!({"user_id": "U1", "view": {"type": "home", "blocks": blocks}}),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Status, presence, reminders, user groups
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_set_status_uses_user_token_and_zero_expiration() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/users.profile.set"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_set_status")
        .call(
            args(&[
                ("status_text", json!("In a meeting")),
                ("status_emoji", json!(":calendar:")),
                ("expiration_minutes", json!(0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "status_text": "In a meeting",
            "status_emoji": ":calendar:",
        })
    );
    assert_post(
        &mock.requests()[0],
        "/users.profile.set",
        &json!({"profile": {"status_text": "In a meeting", "status_emoji": ":calendar:"}}),
        USER_TOKEN,
    );
}

#[tokio::test]
async fn slack_set_status_computes_expiration() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/users.profile.set"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_secs() as i64);

    let value = tool("slack_set_status")
        .call(
            args(&[
                ("status_text", json!("Lunch")),
                ("expiration_minutes", json!(2)),
            ]),
            &ctx,
        )
        .await;
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |value| value.as_secs() as i64);
    assert_eq!(
        value,
        json!({"success": true, "status_text": "Lunch", "status_emoji": null})
    );
    let request = &mock.requests()[0];
    let body: Value = serde_json::from_str(&request.body.clone().unwrap_or_default())
        .expect("profile body is JSON");
    let expiration = body["profile"]["status_expiration"]
        .as_i64()
        .expect("expiration is an integer");
    assert!(expiration >= before + 120 && expiration <= after + 120);
    assert_eq!(body["profile"]["status_text"], json!("Lunch"));
}

#[tokio::test]
async fn slack_set_presence_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/users.setPresence"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_set_presence")
        .call(args(&[("presence", json!("away"))]), &ctx)
        .await;
    assert_eq!(value, json!({"success": true, "presence": "away"}));
    assert_post(
        &mock.requests()[0],
        "/users.setPresence",
        &json!({"presence": "away"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_get_presence_success() {
    let response = json!({"ok": true, "presence": "active", "online": true, "auto_away": false});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/users.getPresence"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_presence")
        .call(args(&[("user_id", json!("U1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "user_id": "U1",
            "presence": "active",
            "online": true,
            "auto_away": false,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/users.getPresence",
        q(&[("user", "U1")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_create_reminder_success() {
    let response = json!({
        "ok": true,
        "reminder": {"id": "Rm1", "text": "Standup", "time": 1769865600},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/reminders.add"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_create_reminder")
        .call(
            args(&[
                ("text", json!("Standup")),
                ("time", json!("in 5 minutes")),
                ("user_id", json!("U1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "reminder_id": "Rm1", "text": "Standup", "time": 1769865600})
    );
    assert_post(
        &mock.requests()[0],
        "/reminders.add",
        &json!({"text": "Standup", "time": "in 5 minutes", "user": "U1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_list_reminders_success() {
    let response = json!({
        "ok": true,
        "reminders": [
            {"id": "Rm1", "text": "Standup", "time": 1769865600, "complete_ts": 0},
            {"id": "Rm2", "text": "Lunch", "time": 1769865700}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/reminders.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_reminders").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "count": 2,
            "reminders": [
                {"id": "Rm1", "text": "Standup", "time": 1769865600, "complete_ts": 0},
                {"id": "Rm2", "text": "Lunch", "time": 1769865700, "complete_ts": null}
            ],
        })
    );
    assert_get(&mock.requests()[0], "/reminders.list", Vec::new(), TOKEN);
}

#[tokio::test]
async fn slack_delete_reminder_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/reminders.delete"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_delete_reminder")
        .call(args(&[("reminder_id", json!("Rm1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"success": true, "deleted": "Rm1"}));
    assert_post(
        &mock.requests()[0],
        "/reminders.delete",
        &json!({"reminder": "Rm1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_create_usergroup_success() {
    let response = json!({
        "ok": true,
        "usergroup": {"id": "S1", "name": "Design", "handle": "design"},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/usergroups.create"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_create_usergroup")
        .call(
            args(&[
                ("name", json!("Design")),
                ("handle", json!("design")),
                ("description", json!("Designers")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "usergroup_id": "S1", "name": "Design", "handle": "design"})
    );
    assert_post(
        &mock.requests()[0],
        "/usergroups.create",
        &json!({"name": "Design", "handle": "design", "description": "Designers"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_update_usergroup_members_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/usergroups.users.update"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_update_usergroup_members")
        .call(
            args(&[
                ("usergroup_id", json!("S1")),
                ("user_ids", json!(" U1 ,, U2 ")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "usergroup_id": "S1", "members_count": 2})
    );
    assert_post(
        &mock.requests()[0],
        "/usergroups.users.update",
        &json!({"usergroup": "S1", "users": "U1,U2"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_list_usergroups_success() {
    let response = json!({
        "ok": true,
        "usergroups": [
            {"id": "S1", "name": "Design", "handle": "design", "user_count": 3},
            {"id": "S2", "name": "Eng"}
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/usergroups.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_usergroups").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "count": 2,
            "usergroups": [
                {"id": "S1", "name": "Design", "handle": "design", "user_count": 3},
                {"id": "S2", "name": "Eng", "handle": null, "user_count": 0}
            ],
        })
    );
    assert_get(
        &mock.requests()[0],
        "/usergroups.list",
        q(&[("include_count", "true"), ("include_users", "true")]),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Emoji and canvas
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_list_emoji_success() {
    let response = json!({
        "ok": true,
        "emoji": {
            "party": "https://emoji/party.png",
            "cat": "https://emoji/cat.png"
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/emoji.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_emoji").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "count": 2,
            "emoji": ["party", "cat"],
            "sample": {
                "party": "https://emoji/party.png",
                "cat": "https://emoji/cat.png"
            },
        })
    );
    assert_get(&mock.requests()[0], "/emoji.list", Vec::new(), TOKEN);
}

#[tokio::test]
async fn slack_create_canvas_success() {
    let response = json!({"ok": true, "canvas_id": "F1"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/canvases.create"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_create_canvas")
        .call(
            args(&[
                ("title", json!("Notes")),
                ("markdown_content", json!("# Hello")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "canvas_id": "F1", "title": "Notes"})
    );
    assert_post(
        &mock.requests()[0],
        "/canvases.create",
        &json!({
            "title": "Notes",
            "document_content": {"type": "markdown", "markdown": "# Hello"},
        }),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_edit_canvas_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/canvases.edit"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_edit_canvas")
        .call(
            args(&[
                ("canvas_id", json!("F1")),
                ("markdown_content", json!("more")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "canvas_id": "F1", "operation": "insert_at_end"})
    );
    assert_post(
        &mock.requests()[0],
        "/canvases.edit",
        &json!({
            "canvas_id": "F1",
            "changes": [{
                "operation": "insert_at_end",
                "document_content": {"type": "markdown", "markdown": "more"},
            }],
        }),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Analytics and workflow
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_get_messages_for_analysis_success() {
    let history = json!({
        "ok": true,
        "messages": [
            {
                "text": "Q?",
                "user": "U1",
                "ts": "1.1",
                "thread_ts": "1.1",
                "reply_count": 1,
                "reactions": [{"name": "eyes", "count": 2}]
            },
            {
                "text": "hi",
                "user": "U2",
                "ts": "1.2",
                "bot_id": "B1",
                "parent_user_id": "U0"
            }
        ],
    });
    let replies = json!({
        "ok": true,
        "messages": [
            {"text": "Q?", "user": "U1"},
            {"text": "A!", "user": "U2"}
        ],
    });
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("/conversations.history"),
                200,
                history.to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &url("/conversations.replies"),
                200,
                replies.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("slack_get_messages_for_analysis")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "channel": "C1",
            "count": 2,
            "messages": [
                {
                    "text": "Q?",
                    "user": "U1",
                    "ts": "1.1",
                    "is_bot": false,
                    "reactions": [{"emoji": "eyes", "count": 2}],
                    "reply_count": 1,
                    "is_thread_parent": true,
                    "is_thread_reply": false,
                    "thread_replies": [{"text": "A!", "user": "U2"}],
                },
                {
                    "text": "hi",
                    "user": "U2",
                    "ts": "1.2",
                    "is_bot": true,
                    "reactions": [],
                    "reply_count": 0,
                    "is_thread_parent": false,
                    "is_thread_reply": true,
                }
            ],
            "note": "Use your intelligence to analyze this data. Look for patterns, unanswered questions, engagement levels, sentiment and anything user asks for.",
        })
    );
    let requests = mock.requests();
    assert_get(
        &requests[0],
        "/conversations.history",
        q(&[("channel", "C1"), ("limit", "100")]),
        TOKEN,
    );
    assert_get(
        &requests[1],
        "/conversations.replies",
        q(&[("channel", "C1"), ("ts", "1.1"), ("limit", "50")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_trigger_workflow_posts_to_webhook_without_headers() {
    let mock =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, WEBHOOK, 200, "ok"));
    let ctx = context(mock.clone());

    let value = tool("slack_trigger_workflow")
        .call(
            args(&[
                ("webhook_url", json!(WEBHOOK)),
                ("payload", json!("{\"key\":\"value\"}")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "status_code": 200}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        WEBHOOK,
        Vec::new(),
        Vec::new(),
        Some(json!({"key": "value"}).to_string()),
        Duration::from_secs(30),
    );
}

// ---------------------------------------------------------------------------
// Power tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slack_get_conversation_context_resolves_users_once() {
    let history = json!({
        "ok": true,
        "messages": [
            {"ts": "1.1", "user": "U1", "text": "Hello", "reply_count": 1},
            {"ts": "1.2", "user": "U1", "text": "Again"}
        ],
    });
    let user = json!({"ok": true, "user": {"id": "U1", "real_name": "Alice"}});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("/conversations.history"),
                200,
                history.to_string(),
            )
            .with_response_for(HttpMethod::Get, &url("/users.info"), 200, user.to_string()),
    );
    let ctx = context(mock.clone());

    let value = tool("slack_get_conversation_context")
        .call(
            args(&[("channel", json!("C1")), ("limit", json!(10))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "channel": "C1",
            "message_count": 2,
            "messages": [
                {"user_id": "U1", "user_name": "Alice", "text": "Hello", "ts": "1.1", "has_replies": true},
                {"user_id": "U1", "user_name": "Alice", "text": "Again", "ts": "1.2", "has_replies": false}
            ],
            "users_in_conversation": ["Alice"],
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_get(
        &requests[0],
        "/conversations.history",
        q(&[("channel", "C1"), ("limit", "10")]),
        TOKEN,
    );
    assert_get(&requests[1], "/users.info", q(&[("user", "U1")]), TOKEN);
}

#[tokio::test]
async fn slack_find_user_by_email_returns_raw_payload() {
    let response = json!({
        "ok": true,
        "user": {"id": "U1", "name": "john.doe", "profile": {"email": "j@example.com"}},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/users.lookupByEmail"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_find_user_by_email")
        .call(args(&[("email", json!("j@example.com"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_get(
        &mock.requests()[0],
        "/users.lookupByEmail",
        q(&[("email", "j@example.com")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_kick_user_from_channel_returns_raw_payload() {
    let response = json!({"ok": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.kick"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_kick_user_from_channel")
        .call(
            args(&[("channel", json!("C1")), ("user", json!("U1"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_post(
        &mock.requests()[0],
        "/conversations.kick",
        &json!({"channel": "C1", "user": "U1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_delete_file_returns_raw_payload() {
    let response = json!({"ok": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/files.delete"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_delete_file")
        .call(args(&[("file_id", json!("F1"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_post(
        &mock.requests()[0],
        "/files.delete",
        &json!({"file": "F1"}),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_get_team_stats_success() {
    let team = json!({
        "ok": true,
        "team": {"id": "T1", "name": "My Workspace", "domain": "myworkspace"},
    });
    let users = json!({"ok": true, "members": [{"id": "U1"}, {"id": "U2"}]});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &url("/team.info"), 200, team.to_string())
            .with_response_for(HttpMethod::Get, &url("/users.list"), 200, users.to_string()),
    );
    let ctx = context(mock.clone());

    let value = tool("slack_get_team_stats").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "team_name": "My Workspace",
            "team_domain": "myworkspace",
            "team_id": "T1",
            "member_count_sample": 2,
            "note": "For exact member count, paginate through users.list",
        })
    );
    let requests = mock.requests();
    assert_get(&requests[0], "/team.info", Vec::new(), TOKEN);
    assert_get(&requests[1], "/users.list", q(&[("limit", "1")]), TOKEN);
}

#[tokio::test]
async fn slack_get_channel_info_projects_channel() {
    let response = json!({
        "ok": true,
        "channel": {
            "id": "C1",
            "name": "general",
            "is_channel": true,
            "is_private": false,
            "is_archived": false,
            "is_general": true,
            "topic": {"value": "Topic"},
            "purpose": {"value": "Purpose"},
            "num_members": 50,
            "creator": "U1",
            "created": 1234567890
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.info"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_channel_info")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "C1",
            "name": "general",
            "is_channel": true,
            "is_private": false,
            "is_archived": false,
            "is_general": true,
            "topic": "Topic",
            "purpose": "Purpose",
            "num_members": 50,
            "creator": "U1",
            "created": 1234567890,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/conversations.info",
        q(&[("channel", "C1")]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_list_files_success() {
    let response = json!({
        "ok": true,
        "files": [
            {
                "id": "F1",
                "name": "a.txt",
                "title": "A",
                "mimetype": "text/plain",
                "filetype": "text",
                "size": 12,
                "user": "U1",
                "created": 123,
                "permalink": "https://p"
            }
        ],
        "paging": {"total": 1, "page": 1, "pages": 1},
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/files.list"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_list_files")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("user", json!("U1")),
                ("types", json!("images")),
                ("count", json!(5)),
                ("page", json!(2)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "files": [{
                "id": "F1",
                "name": "a.txt",
                "title": "A",
                "mimetype": "text/plain",
                "filetype": "text",
                "size": 12,
                "user": "U1",
                "created": 123,
                "permalink": "https://p",
            }],
            "count": 1,
            "total": 1,
            "page": 1,
            "pages": 1,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/files.list",
        q(&[
            ("count", "5"),
            ("page", "2"),
            ("channel", "C1"),
            ("user", "U1"),
            ("types", "images"),
        ]),
        TOKEN,
    );
}

#[tokio::test]
async fn slack_get_file_info_success() {
    let response = json!({
        "ok": true,
        "file": {
            "id": "F1",
            "name": "a.txt",
            "title": "A",
            "mimetype": "text/plain",
            "filetype": "text",
            "size": 12,
            "user": "U1",
            "created": 123,
            "permalink": "https://p",
            "url_private": "https://private",
            "channels": ["C1"],
            "shares": {"public": {"C1": {"ts": "1"}, "C2": {"ts": "2"}}},
            "comments_count": 3
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/files.info"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("slack_get_file_info")
        .call(args(&[("file_id", json!("F1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "F1",
            "name": "a.txt",
            "title": "A",
            "mimetype": "text/plain",
            "filetype": "text",
            "size": 12,
            "user": "U1",
            "created": 123,
            "permalink": "https://p",
            "url_private": "https://private",
            "channels": ["C1"],
            "shares": ["C1", "C2"],
            "comments_count": 3,
        })
    );
    assert_get(
        &mock.requests()[0],
        "/files.info",
        q(&[("file", "F1")]),
        TOKEN,
    );
}

// ---------------------------------------------------------------------------
// Error paths
// ---------------------------------------------------------------------------

/// Every action refuses to run without credentials (upstream `_get_client`).
#[tokio::test]
async fn slack_all_actions_require_credentials() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_key_context(mock.clone());

    let tools = slack::tools();
    assert_eq!(tools.len(), 51);
    for registered in tools {
        let value = registered.call(Map::new(), &ctx).await;
        assert_eq!(
            value,
            auth_error(),
            "missing credential error for {}",
            registered.definition.name
        );
    }
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn slack_envelope_error_table() {
    let cases = [
        ("invalid_auth", "Invalid Slack bot token"),
        ("token_revoked", "Slack bot token has been revoked"),
        (
            "channel_not_found",
            "Channel not found or bot is not a member",
        ),
        ("not_in_channel", "Bot is not a member of this channel"),
        ("is_archived", "Channel is archived"),
        ("msg_too_long", "Message text is too long"),
        ("ratelimited", "Rate limit exceeded. Try again later."),
        ("other_error", "Slack API error: other_error"),
    ];
    for (code, expected) in cases {
        let body = json!({"ok": false, "error": code});
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &url("/chat.postMessage"),
            200,
            body.to_string(),
        ));
        let ctx = context(mock);
        let value = tool("slack_send_message")
            .call(
                args(&[("channel", json!("C1")), ("text", json!("hi"))]),
                &ctx,
            )
            .await;
        assert_eq!(
            value,
            json!({"error": expected, "error_code": code}),
            "error mapping for {code}"
        );
    }
}

#[tokio::test]
async fn slack_missing_scope_error_uses_needed() {
    let body = json!({"ok": false, "error": "missing_scope", "needed": "channels:history"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        200,
        body.to_string(),
    ));
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Missing required scope: channels:history",
            "error_code": "missing_scope",
        })
    );
}

#[tokio::test]
async fn slack_ok_false_without_error_uses_unknown_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        200,
        json!({"ok": false}).to_string(),
    ));
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Slack API error: unknown_error", "error_code": "unknown_error"})
    );
}

#[tokio::test]
async fn slack_http_status_error_includes_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        500,
        "boom",
    ));
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "HTTP error 500: boom"}));
}

#[tokio::test]
async fn slack_invalid_json_success_body_is_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        200,
        "not json",
    ));
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Invalid JSON response: not json"}));
}

#[tokio::test]
async fn slack_timeout_is_reported() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Post, &url("/chat.postMessage")),
    );
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Request timed out"}));
}

#[tokio::test]
async fn slack_network_error_redacts_bot_token() {
    let message = format!("connection failed for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        &message,
    ));
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}

#[tokio::test]
async fn slack_network_error_hides_bearer_details() {
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        &url("/chat.postMessage"),
        "malformed Bearer header",
    ));
    let ctx = context(mock);
    let value = tool("slack_send_message")
        .call(
            args(&[("channel", json!("C1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Network error occurred"}));
}

#[tokio::test]
async fn slack_trigger_workflow_redacts_webhook_url() {
    let message = format!("failed to call {WEBHOOK}");
    let mock =
        Arc::new(MockHttpClient::new().with_network_error_for(HttpMethod::Post, WEBHOOK, &message));
    let ctx = context(mock);
    let value = tool("slack_trigger_workflow")
        .call(args(&[("webhook_url", json!(WEBHOOK))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: failed to call [REDACTED]"})
    );
}

#[tokio::test]
async fn slack_argument_validation_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let channel_info = tool("slack_get_channel_info")
        .call(args(&[("channel", json!(""))]), &ctx)
        .await;
    assert_eq!(channel_info, json!({"error": "channel is required"}));

    let file_info = tool("slack_get_file_info")
        .call(args(&[("file_id", json!(""))]), &ctx)
        .await;
    assert_eq!(file_info, json!({"error": "file_id is required"}));

    let presence = tool("slack_set_presence")
        .call(args(&[("presence", json!("busy"))]), &ctx)
        .await;
    assert_eq!(
        presence,
        json!({"error": "presence must be 'auto' or 'away'"})
    );

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn slack_invalid_blocks_json_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let post = tool("slack_post_blocks")
        .call(
            args(&[("channel", json!("C1")), ("blocks", json!("not json"))]),
            &ctx,
        )
        .await;
    assert!(
        post["error"]
            .as_str()
            .is_some_and(|text| text.starts_with("Invalid blocks JSON:")),
        "post_blocks error: {post}"
    );

    let modal = tool("slack_open_modal")
        .call(
            args(&[
                ("trigger_id", json!("t1")),
                ("title", json!("T")),
                ("blocks", json!("not json")),
            ]),
            &ctx,
        )
        .await;
    assert!(
        modal["error"]
            .as_str()
            .is_some_and(|text| text.starts_with("Invalid blocks JSON:")),
        "open_modal error: {modal}"
    );

    let home = tool("slack_update_home_tab")
        .call(
            args(&[("user_id", json!("U1")), ("blocks", json!("not json"))]),
            &ctx,
        )
        .await;
    assert!(
        home["error"]
            .as_str()
            .is_some_and(|text| text.starts_with("Invalid blocks JSON:")),
        "update_home_tab error: {home}"
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn slack_invalid_payload_json_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("slack_trigger_workflow")
        .call(
            args(&[("webhook_url", json!(WEBHOOK)), ("payload", json!("{bad"))]),
            &ctx,
        )
        .await;
    assert!(
        value["error"]
            .as_str()
            .is_some_and(|text| text.starts_with("Invalid payload JSON:")),
        "trigger_workflow error: {value}"
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn slack_send_dm_propagates_open_error_and_missing_channel() {
    let failing = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.open"),
        200,
        json!({"ok": false, "error": "channel_not_found"}).to_string(),
    ));
    let ctx = context(failing);
    let value = tool("slack_send_dm")
        .call(
            args(&[("user_id", json!("U1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Channel not found or bot is not a member",
            "error_code": "channel_not_found",
        })
    );

    let missing = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("/conversations.open"),
        200,
        json!({"ok": true}).to_string(),
    ));
    let ctx = context(missing);
    let value = tool("slack_send_dm")
        .call(
            args(&[("user_id", json!("U1")), ("text", json!("hi"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Failed to open DM channel"}));
}

#[tokio::test]
async fn slack_upload_file_error_paths() {
    let no_url = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/files.getUploadURLExternal"),
        200,
        json!({"ok": true, "file_id": "F1"}).to_string(),
    ));
    let ctx = context(no_url);
    let value = tool("slack_upload_file")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("content", json!("data")),
                ("filename", json!("a.txt")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Failed to get upload URL from Slack"})
    );

    let upload_url = "https://files.slack.com/upload/v1/bad";
    let failing = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("/files.getUploadURLExternal"),
                200,
                json!({"ok": true, "upload_url": upload_url, "file_id": "F1"}).to_string(),
            )
            .with_response_for(HttpMethod::Post, upload_url, 500, "nope"),
    );
    let ctx = context(failing);
    let value = tool("slack_upload_file")
        .call(
            args(&[
                ("channel", json!("C1")),
                ("content", json!("data")),
                ("filename", json!("a.txt")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "File upload failed: 500"}));
}

#[tokio::test]
async fn slack_team_stats_returns_team_error() {
    let team = json!({"ok": false, "error": "invalid_auth"});
    let users = json!({"ok": true, "members": [{"id": "U1"}]});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, &url("/team.info"), 200, team.to_string())
            .with_response_for(HttpMethod::Get, &url("/users.list"), 200, users.to_string()),
    );
    let ctx = context(mock.clone());
    let value = tool("slack_get_team_stats").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Invalid Slack bot token", "error_code": "invalid_auth"})
    );
    assert_eq!(mock.requests().len(), 2);
}

#[tokio::test]
async fn slack_analysis_returns_history_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.history"),
        200,
        json!({"ok": false, "error": "invalid_auth"}).to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("slack_get_messages_for_analysis")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Invalid Slack bot token", "error_code": "invalid_auth"})
    );
}

#[tokio::test]
async fn slack_conversation_context_returns_history_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.history"),
        200,
        json!({"ok": false, "error": "not_in_channel"}).to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("slack_get_conversation_context")
        .call(args(&[("channel", json!("C1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Bot is not a member of this channel",
            "error_code": "not_in_channel",
        })
    );
}

#[tokio::test]
async fn slack_list_channels_propagates_envelope_error() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/conversations.list"),
        200,
        json!({"ok": false, "error": "ratelimited"}).to_string(),
    ));
    let ctx = context(mock);
    let value = tool("slack_list_channels").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "error": "Rate limit exceeded. Try again later.",
            "error_code": "ratelimited",
        })
    );
}
