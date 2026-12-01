//! Behaviour parity for the Telegram module (TOOL-08).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case that asserts the complete
//! returned JSON plus method, URL, headers, body and timeout, and an error
//! path (the shared credential guard, the upstream status table, transport
//! failures, argument validation and the token redaction rule R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::telegram::{self, API_BASE};

const TOKEN: &str = "123:test-token";

fn tool(name: &str) -> RegisteredTool {
    telegram::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("telegram", TOKEN)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("telegram", "")]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(method: &str) -> String {
    format!("{API_BASE}{TOKEN}/{method}")
}

fn headers() -> Vec<(String, String)> {
    vec![("Content-Type".to_string(), "application/json".to_string())]
}

fn assert_request(
    request: &RecordedRequest,
    method: HttpMethod,
    target: &str,
    body: &Value,
    timeout: Duration,
) {
    assert_eq!(request.method, method, "method for {target}");
    assert_eq!(request.url, target, "url");
    assert!(request.query.is_empty(), "query for {target}");
    assert_eq!(request.headers, headers(), "headers for {target}");
    assert_eq!(request.body, Some(body.to_string()), "body for {target}");
    assert_eq!(request.timeout, timeout, "timeout for {target}");
    assert!(!request.follow_redirects);
}

/// Minimal required arguments for the credential-guard sweep.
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
    for registered in telegram::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock);
        let future = registered.call(required_args(&registered), &ctx);
        let value = futures::executor::block_on(future);
        assert_eq!(
            value,
            json!({
                "error": "Telegram bot token not configured",
                "help": "Set TELEGRAM_BOT_TOKEN environment variable or configure via credential store. Get your token from @BotFather on Telegram.",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn send_message_success() {
    let response = json!({"ok": true, "result": {"message_id": 7}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("sendMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_send_message")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("text", json!("hello")),
                ("parse_mode", json!("HTML")),
                ("disable_notification", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_request(
        &requests[0],
        HttpMethod::Post,
        &url("sendMessage"),
        &json!({
            "chat_id": "42",
            "text": "hello",
            "disable_notification": true,
            "parse_mode": "HTML",
        }),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn send_document_success() {
    let response = json!({"ok": true, "result": {"message_id": 8}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("sendDocument"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_send_document")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("document", json!("https://example.com/a.pdf")),
                ("caption", json!("report")),
                ("parse_mode", json!("Markdown")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("sendDocument"),
        &json!({
            "chat_id": "42",
            "document": "https://example.com/a.pdf",
            "caption": "report",
            "parse_mode": "Markdown",
        }),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn edit_message_success() {
    let response = json!({"ok": true, "result": {"message_id": 9, "text": "new"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("editMessageText"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_edit_message")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("message_id", json!(9)),
                ("text", json!("new")),
                ("parse_mode", json!("")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("editMessageText"),
        &json!({"chat_id": "42", "message_id": 9, "text": "new"}),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn delete_message_success() {
    let response = json!({"ok": true, "result": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("deleteMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_delete_message")
        .call(
            args(&[("chat_id", json!("42")), ("message_id", json!(3))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("deleteMessage"),
        &json!({"chat_id": "42", "message_id": 3}),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn forward_message_success() {
    let response = json!({"ok": true, "result": {"message_id": 4}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("forwardMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_forward_message")
        .call(
            args(&[
                ("chat_id", json!("b")),
                ("from_chat_id", json!("a")),
                ("message_id", json!(1)),
                ("disable_notification", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("forwardMessage"),
        &json!({
            "chat_id": "b",
            "from_chat_id": "a",
            "message_id": 1,
            "disable_notification": true,
        }),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn send_photo_success() {
    let response = json!({"ok": true, "result": {"message_id": 5}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("sendPhoto"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_send_photo")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("photo", json!("file-id")),
                ("caption", json!("see")),
                ("parse_mode", json!("HTML")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("sendPhoto"),
        &json!({
            "chat_id": "42",
            "photo": "file-id",
            "caption": "see",
            "parse_mode": "HTML",
        }),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn send_chat_action_success_and_validation() {
    let response = json!({"ok": true, "result": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("sendChatAction"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_send_chat_action")
        .call(args(&[("chat_id", json!("42"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("sendChatAction"),
        &json!({"chat_id": "42", "action": "typing"}),
        Duration::from_secs(30),
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("telegram_send_chat_action")
        .call(
            args(&[("chat_id", json!("42")), ("action", json!("dancing"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Invalid action: 'dancing'",
            "help": "Must be one of: choose_sticker, find_location, record_video, record_voice, typing, upload_document, upload_photo, upload_video, upload_voice",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn get_chat_success() {
    let response = json!({"ok": true, "result": {"id": 1, "type": "private"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("getChat"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_get_chat")
        .call(args(&[("chat_id", json!("42"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("getChat"),
        &json!({"chat_id": "42"}),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn pin_message_success() {
    let response = json!({"ok": true, "result": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("pinChatMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_pin_message")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("message_id", json!(6)),
                ("disable_notification", json!(false)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("pinChatMessage"),
        &json!({
            "chat_id": "42",
            "message_id": 6,
            "disable_notification": false,
        }),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn unpin_message_success_omits_zero_id() {
    let response = json!({"ok": true, "result": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("unpinChatMessage"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_unpin_message")
        .call(args(&[("chat_id", json!("42"))]), &ctx)
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("unpinChatMessage"),
        &json!({"chat_id": "42"}),
        Duration::from_secs(30),
    );

    let value = tool("telegram_unpin_message")
        .call(
            args(&[("chat_id", json!("42")), ("message_id", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[1],
        HttpMethod::Post,
        &url("unpinChatMessage"),
        &json!({"chat_id": "42"}),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn get_chat_member_count_projects_result() {
    let response = json!({"ok": true, "result": 42});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("getChatMemberCount"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_get_chat_member_count")
        .call(args(&[("chat_id", json!("@channel"))]), &ctx)
        .await;
    assert_eq!(value, json!({"chat_id": "@channel", "member_count": 42}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("getChatMemberCount"),
        &json!({"chat_id": "@channel"}),
        Duration::from_secs(30),
    );
}

#[tokio::test]
async fn send_video_success_uses_long_timeout() {
    let response = json!({"ok": true, "result": {"message_id": 11}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("sendVideo"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_send_video")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("video", json!("https://example.com/a.mp4")),
                ("caption", json!("clip")),
                ("parse_mode", json!("HTML")),
                ("duration", json!(12)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("sendVideo"),
        &json!({
            "chat_id": "42",
            "video": "https://example.com/a.mp4",
            "caption": "clip",
            "parse_mode": "HTML",
            "duration": 12,
        }),
        Duration::from_secs(60),
    );

    // duration 0 is omitted (upstream `if duration > 0`).
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("sendVideo"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let _ = tool("telegram_send_video")
        .call(
            args(&[("chat_id", json!("42")), ("video", json!("v"))]),
            &ctx,
        )
        .await;
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("sendVideo"),
        &json!({"chat_id": "42", "video": "v"}),
        Duration::from_secs(60),
    );
}

#[tokio::test]
async fn set_chat_description_success_and_length_guard() {
    let response = json!({"ok": true, "result": true});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("setChatDescription"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("telegram_set_chat_description")
        .call(
            args(&[("chat_id", json!("42")), ("description", json!("new"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &url("setChatDescription"),
        &json!({"chat_id": "42", "description": "new"}),
        Duration::from_secs(30),
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("telegram_set_chat_description")
        .call(
            args(&[
                ("chat_id", json!("42")),
                ("description", json!("x".repeat(256))),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Description cannot exceed 255 characters"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &url("sendMessage"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("telegram_send_message")
            .call(
                args(&[("chat_id", json!("42")), ("text", json!("hello"))]),
                &ctx,
            )
            .await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({"error": "Invalid Telegram bot token"})
    );
    assert_eq!(
        call(400, r#"{"description": "chat not found"}"#).await,
        json!({"error": "Bad request: chat not found"})
    );
    assert_eq!(
        call(400, "plain body").await,
        json!({"error": "Bad request: plain body"})
    );
    assert_eq!(
        call(403, "{}").await,
        json!({"error": "Bot was blocked by the user or lacks permissions"})
    );
    assert_eq!(call(404, "{}").await, json!({"error": "Chat not found"}));
    assert_eq!(
        call(429, "{}").await,
        json!({"error": "Rate limit exceeded. Try again later."})
    );
    assert_eq!(
        call(500, r#"{"description": "boom"}"#).await,
        json!({"error": "Telegram API error (HTTP 500): boom"})
    );
    assert_eq!(
        call(200, "not json").await,
        json!({"error": "Invalid JSON response: not json"})
    );
}

#[tokio::test]
async fn transport_failures_redact_the_bot_token() {
    let mock =
        Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, &url("sendMessage")));
    let ctx = context(mock);
    let value = tool("telegram_send_message")
        .call(
            args(&[("chat_id", json!("42")), ("text", json!("hello"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Telegram request timed out"}));

    let message = format!("connection reset while calling {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        &url("sendMessage"),
        &message,
    ));
    let ctx = context(mock);
    let value = tool("telegram_send_message")
        .call(
            args(&[("chat_id", json!("42")), ("text", json!("hello"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: connection reset while calling [REDACTED]"})
    );
}

#[tokio::test]
async fn missing_required_arguments_return_upstream_style_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("telegram_send_message")
        .call(args(&[("chat_id", json!("42"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Missing required argument: 'text'"}));

    let value = tool("telegram_edit_message")
        .call(
            args(&[("chat_id", json!("42")), ("text", json!("x"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Missing required argument: 'message_id'"})
    );
    assert!(mock.requests().is_empty());
}
