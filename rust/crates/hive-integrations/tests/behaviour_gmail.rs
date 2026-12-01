//! Behaviour parity for the Gmail module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query, headers, body and timeout, and an error path
//! (credential guard, argument/path guards, the status table, transport
//! failures with token redaction, R-018). Draft bodies assert Python's
//! `email` serialisation byte for byte (single-part ASCII) and the fixed
//! multipart boundary (a documented difference from Python's random one).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::gmail::{self, GMAIL_API_BASE, MULTIPART_BOUNDARY};

const TOKEN: &str = "google-token";
const TIMEOUT: Duration = Duration::from_secs(30);
const SCOPE_HELP: &str = "Reading Gmail signatures requires the gmail.settings.basic scope. Reconnect Gmail via hive.adenhq.com to grant it, or pass the signature directly to gmail_create_draft.";

fn tool(name: &str) -> RegisteredTool {
    gmail::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google", TOKEN)])),
    )
}

fn no_token_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn b64url(text: &str) -> String {
    base64::engine::general_purpose::URL_SAFE.encode(text.as_bytes())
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
                "array" => {
                    if param.name == "message_ids" {
                        json!(["m1"])
                    } else {
                        json!([])
                    }
                }
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[test]
fn every_action_requires_credentials() {
    for registered in gmail::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_token_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "Gmail credentials not configured",
                "help": "Connect Gmail via hive.adenhq.com",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_messages_success_projects_and_paginates() {
    let response = json!({
        "messages": [{"id": "m1", "threadId": "t1"}],
        "resultSizeEstimate": 1,
        "nextPageToken": "next",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_list_messages")
        .call(
            args(&[
                ("query", json!("label:INBOX")),
                ("max_results", json!(500)),
                ("page_token", json!("tok")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "messages": [{"id": "m1", "threadId": "t1"}],
            "result_size_estimate": 1,
            "next_page_token": "next",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages"),
        q(&[
            ("q", "label:INBOX"),
            ("maxResults", "500"),
            ("pageToken", "tok"),
        ]),
        None,
    );
}

#[tokio::test]
async fn get_message_metadata_projects_headers() {
    let response = json!({
        "id": "m1",
        "threadId": "t1",
        "labelIds": ["INBOX", "UNREAD"],
        "snippet": "hello",
        "payload": {
            "headers": [
                {"name": "Subject", "value": "Hi"},
                {"name": "From", "value": "a@example.com"},
                {"name": "To", "value": "b@example.com"},
                {"name": "Date", "value": "Tue"},
                {"name": "Cc", "value": "c@example.com"},
                {"name": "X-Other", "value": "ignored"},
            ],
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/m1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_get_message")
        .call(args(&[("message_id", json!("m1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "m1",
            "threadId": "t1",
            "labels": ["INBOX", "UNREAD"],
            "snippet": "hello",
            "subject": "Hi",
            "from": "a@example.com",
            "to": "b@example.com",
            "date": "Tue",
            "cc": "c@example.com",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/m1"),
        q(&[("format", "metadata")]),
        None,
    );
}

#[tokio::test]
async fn get_message_full_prefers_text_plain_parts() {
    let response = json!({
        "id": "m1",
        "threadId": "t1",
        "labelIds": [],
        "snippet": "",
        "payload": {
            "headers": [],
            "parts": [
                {"mimeType": "text/html", "body": {"data": b64url("<p>HTML</p>")}},
                {"mimeType": "text/plain", "body": {"data": b64url("TEXT")}},
            ],
        },
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/m1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_get_message")
        .call(
            args(&[("message_id", json!("m1")), ("format", json!("full"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": "m1",
            "threadId": "t1",
            "labels": [],
            "snippet": "",
            "body": "TEXT",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/m1"),
        q(&[("format", "full")]),
        None,
    );
}

#[tokio::test]
async fn get_message_rejects_path_traversal() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("gmail_get_message")
        .call(args(&[("message_id", json!("a/b"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Invalid message_id: cannot contain '/' or '..'"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn trash_message_success_posts_without_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/messages/m1/trash"),
        200,
        "{}",
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_trash_message")
        .call(args(&[("message_id", json!("m1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"success": true, "message_id": "m1"}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/messages/m1/trash"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn modify_message_success_sends_label_ids() {
    let response = json!({"labelIds": ["STARRED", "INBOX"]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/messages/m1/modify"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_modify_message")
        .call(
            args(&[
                ("message_id", json!("m1")),
                ("add_labels", json!("STARRED")),
                ("remove_labels", json!(["UNREAD", "IMPORTANT"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "message_id": "m1",
            "labels": ["STARRED", "INBOX"],
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/messages/m1/modify"),
        Vec::new(),
        Some(json!({
            "addLabelIds": ["STARRED"],
            "removeLabelIds": ["UNREAD", "IMPORTANT"],
        })),
    );
}

#[tokio::test]
async fn modify_message_requires_labels_with_python_repr() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let value = tool("gmail_modify_message")
        .call(args(&[("message_id", json!("m1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "error": "At least one of add_labels or remove_labels is required. Received \
                      add_labels=None, remove_labels=None. Pass label IDs like \
                      add_labels=[\"STARRED\"] or remove_labels=[\"INBOX\"].",
        })
    );

    let value = tool("gmail_modify_message")
        .call(
            args(&[("message_id", json!("m1")), ("add_labels", json!([]))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "error": "At least one of add_labels or remove_labels is required. Received \
                      add_labels=[], remove_labels=None. Pass label IDs like \
                      add_labels=[\"STARRED\"] or remove_labels=[\"INBOX\"].",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn batch_modify_messages_success_accepts_204() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/messages/batchModify"),
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_batch_modify_messages")
        .call(
            args(&[
                ("message_ids", json!(["m1", "m2"])),
                ("remove_labels", json!(["UNREAD"])),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"success": true, "count": 2}));
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/messages/batchModify"),
        Vec::new(),
        Some(json!({
            "ids": ["m1", "m2"],
            "removeLabelIds": ["UNREAD"],
        })),
    );
}

#[tokio::test]
async fn batch_get_messages_collects_messages_and_errors() {
    let message = json!({
        "id": "m1",
        "threadId": "t1",
        "labelIds": [],
        "snippet": "hello",
        "payload": {"headers": [{"name": "Subject", "value": "Hi"}]},
    });
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &format!("{GMAIL_API_BASE}/messages/m1"),
                200,
                message.to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &format!("{GMAIL_API_BASE}/messages/m2"),
                404,
                "{}",
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("gmail_batch_get_messages")
        .call(
            args(&[("message_ids", json!(["m1", "m2", "bad/id"]))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "messages": [{
                "id": "m1",
                "threadId": "t1",
                "labels": [],
                "snippet": "hello",
                "subject": "Hi",
            }],
            "count": 1,
            "errors": [
                {"message_id": "m2", "error": "Message not found"},
                {"message_id": "bad/id", "error": "Invalid message_id: cannot contain '/' or '..'"},
            ],
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/m1"),
        q(&[("format", "metadata")]),
        None,
    );
}

#[tokio::test]
async fn create_draft_success_matches_python_mime_bytes() {
    // Python: MIMEText("<p>Hi</p>", "html") + To + Subject.
    let expected_raw = "Q29udGVudC1UeXBlOiB0ZXh0L2h0bWw7IGNoYXJzZXQ9InVzLWFzY2lpIgpNSU1FLVZlcnNpb246IDEuMApDb250ZW50LVRyYW5zZmVyLUVuY29kaW5nOiA3Yml0ClRvOiBhQGV4YW1wbGUuY29tClN1YmplY3Q6IEhlbGxvCgo8cD5IaTwvcD4=";
    let response = json!({"id": "d1", "message": {"id": "m1"}});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/drafts"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_create_draft")
        .call(
            args(&[
                ("html", json!("<p>Hi</p>")),
                ("to", json!("a@example.com")),
                ("subject", json!("Hello")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"success": true, "draft_id": "d1", "message_id": "m1"})
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/drafts"),
        Vec::new(),
        Some(json!({"message": {"raw": expected_raw}})),
    );
}

#[tokio::test]
async fn create_draft_reply_threads_and_quotes() {
    let original = json!({
        "id": "orig",
        "threadId": "t1",
        "payload": {
            "headers": [
                {"name": "Message-ID", "value": "<m1@x>"},
                {"name": "Subject", "value": "Original"},
                {"name": "From", "value": "orig@example.com"},
                {"name": "Date", "value": "Tue"},
            ],
            "parts": [
                {"mimeType": "text/html", "body": {"data": b64url("<p>Old</p>")}},
            ],
        },
    });
    let response = json!({"id": "d1", "message": {"id": "m1"}});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &format!("{GMAIL_API_BASE}/messages/orig"),
                200,
                original.to_string(),
            )
            .with_response_for(
                HttpMethod::Post,
                &format!("{GMAIL_API_BASE}/drafts"),
                200,
                response.to_string(),
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("gmail_create_draft")
        .call(
            args(&[
                ("html", json!("Hi")),
                ("reply_to_message_id", json!("orig")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "draft_id": "d1",
            "message_id": "m1",
            "thread_id": "t1",
        })
    );

    let full_html = "Hi<br><br><div class=\"gmail_quote\"><div>On Tue, orig@example.com \
                     wrote:</div><blockquote style=\"margin:0 0 0 .8ex;border-left:1px #ccc \
                     solid;padding-left:1ex\"><p>Old</p></blockquote></div>";
    let expected_raw = format!(
        "Content-Type: multipart/alternative;\n boundary=\"{MULTIPART_BOUNDARY}\"\n\
         MIME-Version: 1.0\n\
         To: orig@example.com\n\
         Subject: Re: Original\n\
         In-Reply-To: <m1@x>\n\
         References: <m1@x>\n\n\
         --{MULTIPART_BOUNDARY}\n\
         Content-Type: text/html; charset=\"us-ascii\"\n\
         MIME-Version: 1.0\n\
         Content-Transfer-Encoding: 7bit\n\n\
         {full_html}\n\
         --{MULTIPART_BOUNDARY}--\n"
    );
    let expected_raw = base64::engine::general_purpose::URL_SAFE.encode(expected_raw.as_bytes());

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_request(
        &requests[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/orig"),
        q(&[("format", "full")]),
        None,
    );
    assert_request(
        &requests[1],
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/drafts"),
        Vec::new(),
        Some(json!({"message": {"raw": expected_raw, "threadId": "t1"}})),
    );
}

#[tokio::test]
async fn create_draft_validation_errors() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let value = tool("gmail_create_draft")
        .call(args(&[("html", json!(""))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Email body (html) is required"}));

    let value = tool("gmail_create_draft")
        .call(
            args(&[
                ("html", json!("Hi")),
                ("to", json!(" ")),
                ("subject", json!("x")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Recipient email (to) is required"}));

    let value = tool("gmail_create_draft")
        .call(
            args(&[
                ("html", json!("Hi")),
                ("to", json!("a@b.c")),
                ("subject", json!(" ")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "Subject is required"}));
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn get_signature_selects_primary_alias() {
    let response = json!({
        "sendAs": [
            {"sendAsEmail": "a@example.com", "signature": "A", "displayName": "A", "isPrimary": false},
            {"sendAsEmail": "b@example.com", "signature": "B", "displayName": "B", "isPrimary": true},
        ],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/settings/sendAs"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_get_signature").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "signature": "B",
            "send_as_email": "b@example.com",
            "display_name": "B",
            "is_primary": true,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/settings/sendAs"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn get_signature_specific_alias_and_scope_error() {
    let response = json!({
        "sendAsEmail": "a@example.com",
        "signature": null,
        "displayName": "A",
        "isPrimary": false,
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/settings/sendAs/a@example.com"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("gmail_get_signature")
        .call(args(&[("send_as_email", json!("a@example.com"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "signature": "",
            "send_as_email": "a@example.com",
            "display_name": "A",
            "is_primary": false,
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/settings/sendAs/a@example.com"),
        Vec::new(),
        None,
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/settings/sendAs"),
        403,
        "{}",
    ));
    let ctx = context(mock);
    let value = tool("gmail_get_signature").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Missing OAuth scope: gmail.settings.basic", "help": SCOPE_HELP})
    );
}

#[tokio::test]
async fn list_labels_success_returns_labels() {
    let response = json!({"labels": [{"id": "INBOX", "name": "Inbox", "type": "system"}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/labels"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_list_labels").call(args(&[]), &ctx).await;
    assert_eq!(value, response);
    assert_request(
        &mock.requests()[0],
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/labels"),
        Vec::new(),
        None,
    );
}

#[tokio::test]
async fn create_label_success_orders_body_and_defaults_type() {
    let response = json!({"id": "Label_1", "name": "Agent/Important"});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/labels"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("gmail_create_label")
        .call(args(&[("name", json!("Agent/Important"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "success": true,
            "id": "Label_1",
            "name": "Agent/Important",
            "type": "user",
        })
    );
    assert_request(
        &mock.requests()[0],
        HttpMethod::Post,
        &format!("{GMAIL_API_BASE}/labels"),
        Vec::new(),
        Some(json!({
            "name": "Agent/Important",
            "labelListVisibility": "labelShow",
            "messageListVisibility": "show",
        })),
    );
}

#[tokio::test]
async fn empty_label_name_is_rejected() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock);
    let value = tool("gmail_create_label")
        .call(args(&[("name", json!("  "))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Label name is required"}));
}

#[tokio::test]
async fn status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &format!("{GMAIL_API_BASE}/messages/m1"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("gmail_get_message")
            .call(args(&[("message_id", json!("m1"))]), &ctx)
            .await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({
            "error": "Gmail token expired or invalid",
            "help": "Re-authorize via hive.adenhq.com",
        })
    );
    assert_eq!(call(404, "{}").await, json!({"error": "Message not found"}));
    assert_eq!(
        call(500, "boom").await,
        json!({"error": "Gmail API error (HTTP 500): boom"})
    );
}

#[tokio::test]
async fn transport_failures_redact_the_token() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_timeout_for(HttpMethod::Get, &format!("{GMAIL_API_BASE}/messages/m1")),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("gmail_get_message")
            .call(args(&[("message_id", json!("m1"))]), &ctx)
            .await,
        json!({"error": "Request failed: timed out"})
    );

    let message = format!("dns failure for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &format!("{GMAIL_API_BASE}/messages/m1"),
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("gmail_get_message")
            .call(args(&[("message_id", json!("m1"))]), &ctx)
            .await,
        json!({"error": "Request failed: dns failure for [REDACTED]"})
    );
}
