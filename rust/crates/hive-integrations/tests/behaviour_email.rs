//! Behaviour parity for the email tools (TOOL-04): Resend and Gmail sending,
//! Gmail threaded replies, recipient/credential validation and the upstream
//! error dictionaries. No test touches the public network (R-020) — every
//! request is served by `MockHttpClient` — and credentials are fake.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::email;

const RESEND: &str = "https://api.resend.com/emails";
const GMAIL_SEND: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/send";
const GMAIL_MESSAGE: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/abc";

fn tool(name: &str) -> RegisteredTool {
    email::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, resend: &str, google: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("resend", resend), ("google", google)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn request_body(request: &hive_integrations::http::RecordedRequest) -> Value {
    serde_json::from_str(request.body.as_deref().expect("request body")).expect("JSON body")
}

fn decode_raw(request: &hive_integrations::http::RecordedRequest) -> String {
    let body = request_body(request);
    let raw = body["raw"].as_str().expect("raw field");
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(raw)
        .expect("url-safe base64");
    String::from_utf8(bytes).expect("MIME is UTF-8")
}

fn json_headers() -> Vec<(String, String)> {
    vec![(
        "Content-Type".to_string(),
        "application/json; charset=utf-8".to_string(),
    )]
}

fn original_message(html: Option<&str>, text: Option<&str>) -> Value {
    let mut parts = Vec::new();
    if let Some(html) = html {
        parts.push(json!({
            "mimeType": "text/html",
            "body": {"data": base64::engine::general_purpose::URL_SAFE.encode(html.as_bytes())},
        }));
    }
    if let Some(text) = text {
        parts.push(json!({
            "mimeType": "text/plain",
            "body": {"data": base64::engine::general_purpose::URL_SAFE.encode(text.as_bytes())},
        }));
    }
    json!({
        "threadId": "thread-1",
        "payload": {
            "mimeType": "multipart/alternative",
            "headers": [
                {"name": "Message-ID", "value": "<orig@x>"},
                {"name": "Subject", "value": "Hello"},
                {"name": "From", "value": "alice@x.com"},
                {"name": "Date", "value": "Mon, 1 Dec 2026 10:00:00 +0000"},
            ],
            "parts": parts,
        }
    })
}

// ------------------------------------------------------------------ Resend ---

#[tokio::test]
async fn resend_send_success_matches_upstream_request_and_result() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        RESEND,
        200,
        json_headers(),
        r#"{"id":"em_123"}"#,
    ));
    let ctx = context(mock.clone(), "re_test_key", "");

    let value = tool("send_email")
        .call(
            args(&[
                ("to", json!("a@x.com")),
                ("subject", json!("<hi> & bye")),
                ("html", json!("<p>hello</p>")),
                ("provider", json!("resend")),
                ("from_email", json!("Sender <s@x.com>")),
                ("cc", json!("c@x.com")),
                ("bcc", json!(["d@x.com"])),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "success": true,
            "provider": "resend",
            "id": "em_123",
            "to": ["a@x.com"],
            "subject": "<hi> & bye",
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, RESEND);
    assert_eq!(
        request.headers,
        vec![
            ("Accept".to_string(), "application/json".to_string()),
            (
                "Authorization".to_string(),
                "Bearer re_test_key".to_string()
            ),
            (
                "User-Agent".to_string(),
                email::RESEND_USER_AGENT.to_string()
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]
    );
    assert_eq!(request.timeout, Duration::from_secs(30));
    assert_eq!(
        request.body.as_deref(),
        Some(
            "{\"from\": \"Sender <s@x.com>\", \"to\": [\"a@x.com\"], \"subject\": \"<hi> & bye\", \"html\": \"<p>hello</p>\", \"cc\": [\"c@x.com\"], \"bcc\": [\"d@x.com\"]}"
        )
    );
}

#[tokio::test]
async fn resend_recipient_lists_and_omitted_cc_bcc() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        RESEND,
        200,
        json_headers(),
        r#"{"id":"em_456"}"#,
    ));
    let ctx = context(mock.clone(), "re_test_key", "");

    let value = tool("send_email")
        .call(
            args(&[
                ("to", json!(["a@x.com", "  ", 7])),
                ("subject", json!("Hi")),
                ("html", json!("<p>x</p>")),
                ("provider", json!("resend")),
                ("from_email", json!("s@x.com")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["id"], "em_456");
    assert_eq!(value["to"], json!(["a@x.com"]));

    assert_eq!(
        mock.requests()[0].body.as_deref(),
        Some(
            "{\"from\": \"s@x.com\", \"to\": [\"a@x.com\"], \"subject\": \"Hi\", \"html\": \"<p>x</p>\"}"
        )
    );
}

#[tokio::test]
async fn resend_errors_match_the_sdk_surface() {
    let base = args(&[
        ("to", json!("a@x.com")),
        ("subject", json!("Hi")),
        ("html", json!("<p>x</p>")),
        ("provider", json!("resend")),
        ("from_email", json!("s@x.com")),
    ]);

    let wrong_type = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        RESEND,
        200,
        vec![("Content-Type".to_string(), "text/plain".to_string())],
        "{}",
    ));
    let value = tool("send_email")
        .call(base.clone(), &context(wrong_type, "re_test_key", ""))
        .await;
    assert_eq!(
        value,
        json!({"error": "Resend API error: Expected JSON response but got: text/plain"})
    );

    let bad_json = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        RESEND,
        200,
        json_headers(),
        "{",
    ));
    let value = tool("send_email")
        .call(base.clone(), &context(bad_json, "re_test_key", ""))
        .await;
    assert_eq!(
        value,
        json!({"error": "Resend API error: Failed to decode JSON response"})
    );

    let status_code = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Post,
        RESEND,
        200,
        json_headers(),
        r#"{"statusCode":422,"message":"invalid from"}"#,
    ));
    let value = tool("send_email")
        .call(base.clone(), &context(status_code, "re_test_key", ""))
        .await;
    assert_eq!(value, json!({"error": "Resend API error: invalid from"}));

    let timeout = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, RESEND));
    let value = tool("send_email")
        .call(base.clone(), &context(timeout, "re_test_key", ""))
        .await;
    assert_eq!(
        value,
        json!({"error": "Resend API error: Request failed: timed out"})
    );

    let network = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        RESEND,
        "connection refused",
    ));
    let value = tool("send_email")
        .call(base, &context(network, "re_test_key", ""))
        .await;
    assert_eq!(
        value,
        json!({"error": "Resend API error: Request failed: connection refused"})
    );
}

// ------------------------------------------------------------------- Gmail ---

#[tokio::test]
async fn gmail_send_success_builds_mime_and_posts() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        GMAIL_SEND,
        200,
        r#"{"id":"msg_1"}"#,
    ));
    let ctx = context(mock.clone(), "", "google_token");

    let value = tool("send_email")
        .call(
            args(&[
                ("to", json!(["a@x.com", "b@x.com"])),
                ("subject", json!("Hi")),
                ("html", json!("<p>hello</p>")),
                ("provider", json!("gmail")),
                ("from_email", json!("me@x.com")),
                ("cc", json!("c@x.com")),
                ("bcc", json!("d@x.com")),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "success": true,
            "provider": "gmail",
            "id": "msg_1",
            "to": ["a@x.com", "b@x.com"],
            "subject": "Hi",
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.url, GMAIL_SEND);
    assert_eq!(
        request.headers,
        vec![
            (
                "Authorization".to_string(),
                "Bearer google_token".to_string()
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]
    );
    assert_eq!(request.timeout, Duration::from_secs(30));

    let body = request_body(request);
    assert_eq!(body.as_object().expect("object").len(), 1);
    let raw = decode_raw(request);
    assert!(raw.starts_with("Content-Type: multipart/alternative;\n boundary=\"==============="));
    assert!(raw.contains(
        "MIME-Version: 1.0\nTo: a@x.com, b@x.com\nSubject: Hi\nFrom: me@x.com\nCc: c@x.com\nBcc: d@x.com\n\n"
    ));
    assert!(raw.contains(
        "Content-Type: text/html; charset=\"us-ascii\"\nMIME-Version: 1.0\nContent-Transfer-Encoding: 7bit\n\n<p>hello</p>\n"
    ));
}

#[tokio::test]
async fn gmail_send_errors_match_upstream() {
    let base = args(&[
        ("to", json!("a@x.com")),
        ("subject", json!("Hi")),
        ("html", json!("<p>x</p>")),
        ("provider", json!("gmail")),
    ]);

    let unauthorized =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Post, GMAIL_SEND, 401, ""));
    let value = tool("send_email")
        .call(base.clone(), &context(unauthorized, "", "t"))
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Gmail token expired or invalid",
            "help": "Re-authorize via hive.adenhq.com",
        })
    );

    let failed = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        GMAIL_SEND,
        500,
        "boom",
    ));
    let value = tool("send_email")
        .call(base.clone(), &context(failed, "", "t"))
        .await;
    assert_eq!(value, json!({"error": "Gmail API error (HTTP 500): boom"}));

    let timeout = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, GMAIL_SEND));
    let value = tool("send_email")
        .call(base, &context(timeout, "", "t"))
        .await;
    assert_eq!(value, json!({"error": "Email send failed: timed out"}));
}

#[tokio::test]
async fn gmail_reply_success_keeps_thread_and_quotes_original() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                GMAIL_MESSAGE,
                200,
                original_message(Some("<p>original</p>"), None).to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                GMAIL_SEND,
                200,
                r#"{"id":"reply_1","threadId":"thread-1"}"#,
            ),
    );
    let ctx = context(mock.clone(), "", "google_token");

    let value = tool("gmail_reply_email")
        .call(
            args(&[
                ("message_id", json!("abc")),
                ("html", json!("<p>reply</p>")),
                ("cc", json!("c@x.com")),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "success": true,
            "provider": "gmail",
            "id": "reply_1",
            "threadId": "thread-1",
            "to": "alice@x.com",
            "subject": "Re: Hello",
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    let fetch = &requests[0];
    assert_eq!(fetch.method, HttpMethod::Get);
    assert_eq!(fetch.url, GMAIL_MESSAGE);
    assert_eq!(
        fetch.query,
        vec![("format".to_string(), "full".to_string())]
    );
    assert_eq!(
        fetch.headers,
        vec![
            (
                "Authorization".to_string(),
                "Bearer google_token".to_string()
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]
    );
    assert_eq!(fetch.timeout, Duration::from_secs(30));

    let send = &requests[1];
    assert_eq!(send.method, HttpMethod::Post);
    assert_eq!(send.url, GMAIL_SEND);
    assert_eq!(send.timeout, Duration::from_secs(30));
    let posted = request_body(send);
    assert_eq!(posted["threadId"], "thread-1");
    let raw = decode_raw(send);
    assert!(raw.contains("To: alice@x.com\n"));
    assert!(raw.contains("Subject: Re: Hello\n"));
    assert!(raw.contains("In-Reply-To: <orig@x>\nReferences: <orig@x>\n"));
    assert!(raw.contains("Cc: c@x.com\n"));
    assert!(raw.contains("<p>reply</p><br><br><div class=\"gmail_quote\">"));
    assert!(raw.contains("On Mon, 1 Dec 2026 10:00:00 +0000, alice@x.com wrote:"));
    assert!(raw.contains(
        "<blockquote style=\"margin:0 0 0 .8ex;border-left:1px #ccc solid;padding-left:1ex\"><p>original</p></blockquote>"
    ));
}

#[tokio::test]
async fn gmail_reply_plain_text_fallback_and_existing_re_subject() {
    let mut original = original_message(None, Some("<b>plain & done</b>"));
    original["payload"]["headers"][1]["value"] = json!("Re: Hi");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Get, GMAIL_MESSAGE, 200, original.to_string())
            .with_response_for(
                HttpMethod::Post,
                GMAIL_SEND,
                200,
                r#"{"id":"reply_2","threadId":"thread-1"}"#,
            ),
    );
    let ctx = context(mock.clone(), "", "t");

    let value = tool("gmail_reply_email")
        .call(
            args(&[("message_id", json!("abc")), ("html", json!("<p>ok</p>"))]),
            &ctx,
        )
        .await;
    assert_eq!(value["subject"], "Re: Hi");

    let raw = decode_raw(&mock.requests()[1]);
    assert!(raw.contains("Subject: Re: Hi\n"));
    assert!(raw.contains("<pre>&lt;b&gt;plain &amp; done&lt;/b&gt;</pre>"));
}

#[tokio::test]
async fn gmail_reply_validation_and_credential_errors() {
    let ctx = context(Arc::new(MockHttpClient::new()), "", "");
    let missing_id = tool("gmail_reply_email")
        .call(
            args(&[("message_id", json!("  ")), ("html", json!("x"))]),
            &ctx,
        )
        .await;
    assert_eq!(missing_id, json!({"error": "message_id is required"}));

    let missing_body = tool("gmail_reply_email")
        .call(
            args(&[("message_id", json!("abc")), ("html", json!(""))]),
            &ctx,
        )
        .await;
    assert_eq!(
        missing_body,
        json!({"error": "Reply body (html) is required"})
    );

    let no_credential = tool("gmail_reply_email")
        .call(
            args(&[("message_id", json!("abc")), ("html", json!("<p>x</p>"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        no_credential,
        json!({
            "error": "Gmail credentials not configured",
            "help": "Connect Gmail via hive.adenhq.com",
        })
    );
}

#[tokio::test]
async fn gmail_reply_fetch_and_send_errors_match_upstream() {
    let base = args(&[("message_id", json!("abc")), ("html", json!("<p>x</p>"))]);

    let unauthorized =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Get, GMAIL_MESSAGE, 401, ""));
    let value = tool("gmail_reply_email")
        .call(base.clone(), &context(unauthorized, "", "t"))
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Gmail token expired or invalid",
            "help": "Re-authorize via hive.adenhq.com",
        })
    );

    let not_found =
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Get, GMAIL_MESSAGE, 404, ""));
    let value = tool("gmail_reply_email")
        .call(base.clone(), &context(not_found, "", "t"))
        .await;
    assert_eq!(value, json!({"error": "Original message not found: abc"}));

    let fetch_failed = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        GMAIL_MESSAGE,
        500,
        "boom",
    ));
    let value = tool("gmail_reply_email")
        .call(base.clone(), &context(fetch_failed, "", "t"))
        .await;
    assert_eq!(value, json!({"error": "Gmail API error (HTTP 500): boom"}));

    let fetch_timeout =
        Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, GMAIL_MESSAGE));
    let value = tool("gmail_reply_email")
        .call(base.clone(), &context(fetch_timeout, "", "t"))
        .await;
    assert_eq!(
        value,
        json!({"error": "Failed to fetch original message: timed out"})
    );

    let send_unauthorized = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                GMAIL_MESSAGE,
                200,
                original_message(Some("<p>x</p>"), None).to_string(),
            )
            .with_response_for(HttpMethod::Post, GMAIL_SEND, 401, ""),
    );
    let value = tool("gmail_reply_email")
        .call(base.clone(), &context(send_unauthorized, "", "t"))
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Gmail token expired or invalid",
            "help": "Re-authorize via hive.adenhq.com",
        })
    );

    let send_failed = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                GMAIL_MESSAGE,
                200,
                original_message(Some("<p>x</p>"), None).to_string(),
            )
            .with_response_for(HttpMethod::Post, GMAIL_SEND, 500, "boom"),
    );
    let value = tool("gmail_reply_email")
        .call(base.clone(), &context(send_failed, "", "t"))
        .await;
    assert_eq!(value, json!({"error": "Gmail API error (HTTP 500): boom"}));

    let send_timeout = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                GMAIL_MESSAGE,
                200,
                original_message(Some("<p>x</p>"), None).to_string(),
            )
            .with_timeout_for(HttpMethod::Post, GMAIL_SEND),
    );
    let value = tool("gmail_reply_email")
        .call(base, &context(send_timeout, "", "t"))
        .await;
    assert_eq!(value, json!({"error": "Failed to send reply: timed out"}));
}

#[tokio::test]
async fn send_email_validation_and_credential_errors() {
    let ctx = context(Arc::new(MockHttpClient::new()), "", "");
    let base = [
        ("subject", json!("Hi")),
        ("html", json!("<p>x</p>")),
        ("provider", json!("resend")),
        ("from_email", json!("s@x.com")),
    ];

    let mut missing_to = args(&base);
    missing_to.insert("to".into(), json!("   "));
    assert_eq!(
        tool("send_email").call(missing_to, &ctx).await,
        json!({"error": "At least one recipient email is required"})
    );

    let mut bad_subject = args(&base);
    bad_subject.insert("to".into(), json!("a@x.com"));
    bad_subject.insert("subject".into(), json!(""));
    assert_eq!(
        tool("send_email").call(bad_subject, &ctx).await,
        json!({"error": "Subject must be 1-998 characters"})
    );

    let mut long_subject = args(&base);
    long_subject.insert("to".into(), json!("a@x.com"));
    long_subject.insert("subject".into(), json!("x".repeat(999)));
    assert_eq!(
        tool("send_email").call(long_subject, &ctx).await,
        json!({"error": "Subject must be 1-998 characters"})
    );

    let mut no_html = args(&base);
    no_html.insert("to".into(), json!("a@x.com"));
    no_html.insert("html".into(), json!(""));
    assert_eq!(
        tool("send_email").call(no_html, &ctx).await,
        json!({"error": "Email body (html) is required"})
    );

    let mut resend_no_credential = args(&base);
    resend_no_credential.insert("to".into(), json!("a@x.com"));
    assert_eq!(
        tool("send_email").call(resend_no_credential, &ctx).await,
        json!({
            "error": "Resend credentials not configured",
            "help": "Set RESEND_API_KEY environment variable. Get a key at https://resend.com/api-keys",
        })
    );

    let mut gmail_no_credential = args(&base);
    gmail_no_credential.insert("to".into(), json!("a@x.com"));
    gmail_no_credential.insert("provider".into(), json!("gmail"));
    assert_eq!(
        tool("send_email").call(gmail_no_credential, &ctx).await,
        json!({
            "error": "Gmail credentials not configured",
            "help": "Connect Gmail via hive.adenhq.com",
        })
    );
}
