//! Behaviour parity for the Microsoft Graph module (TOOL-08).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete
//! JSON plus method, URL, query, headers, body and timeout, and an error path
//! (credential guard, GET/POST status tables, download/upload failures and
//! transport failures with token redaction R-018).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::microsoft_graph::{self, API_BASE};

const TOKEN: &str = "graph-token";
const SELECT: &str = "id,subject,from,receivedDateTime,isRead,hasAttachments,bodyPreview";

fn tool(name: &str) -> RegisteredTool {
    microsoft_graph::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("microsoft_graph", TOKEN)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("microsoft_graph", "")]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn url(endpoint: &str) -> String {
    format!("{API_BASE}/{endpoint}")
}

fn headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn auth_only_headers() -> Vec<(String, String)> {
    vec![("Authorization".to_string(), format!("Bearer {TOKEN}"))]
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

struct Expected<'a> {
    method: HttpMethod,
    target: &'a str,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    timeout: Duration,
    follow_redirects: bool,
}

fn assert_request(request: &RecordedRequest, expected: Expected<'_>) {
    let Expected {
        method,
        target,
        query,
        headers,
        body,
        timeout,
        follow_redirects,
    } = expected;
    assert_eq!(request.method, method, "method for {target}");
    assert_eq!(request.url, target, "url");
    assert_eq!(request.query, query, "query for {target}");
    assert_eq!(request.headers, headers, "headers for {target}");
    assert_eq!(request.body, body, "body for {target}");
    assert_eq!(request.timeout, timeout, "timeout for {target}");
    assert_eq!(
        request.follow_redirects, follow_redirects,
        "redirects for {target}"
    );
}

fn assert_get(request: &RecordedRequest, endpoint: &str, query: Vec<(String, String)>) {
    assert_request(
        request,
        Expected {
            method: HttpMethod::Get,
            target: &url(endpoint),
            query,
            headers: headers(),
            body: None,
            timeout: Duration::from_secs(30),
            follow_redirects: false,
        },
    );
}

fn assert_post(request: &RecordedRequest, endpoint: &str, body: &Value) {
    assert_request(
        request,
        Expected {
            method: HttpMethod::Post,
            target: &url(endpoint),
            query: Vec::new(),
            headers: headers(),
            body: Some(body.to_string()),
            timeout: Duration::from_secs(30),
            follow_redirects: false,
        },
    );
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
    for registered in microsoft_graph::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "MICROSOFT_GRAPH_ACCESS_TOKEN not set",
                "help": "Register an app at https://portal.azure.com/#blade/Microsoft_AAD_RegisteredApps/ApplicationsListBlade",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn outlook_list_messages_success_projects_rows() {
    let response = json!({
        "value": [{
            "id": "m1",
            "subject": "Hi",
            "from": {"emailAddress": {"name": "Ada", "address": "a@b.c"}},
            "receivedDateTime": "2026-01-01T00:00:00Z",
            "isRead": false,
            "hasAttachments": true,
            "bodyPreview": "preview",
        }]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("me/mailFolders/inbox/messages"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("outlook_list_messages")
        .call(
            args(&[("filter_unread", json!(true)), ("search", json!("hello"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "folder": "inbox",
            "messages": [{
                "id": "m1",
                "subject": "Hi",
                "from_name": "Ada",
                "from_email": "a@b.c",
                "receivedDateTime": "2026-01-01T00:00:00Z",
                "isRead": false,
                "hasAttachments": true,
                "bodyPreview": "preview",
            }],
        })
    );
    assert_get(
        &mock.requests()[0],
        "me/mailFolders/inbox/messages",
        q(&[
            ("$top", "20"),
            ("$select", SELECT),
            ("$orderby", "receivedDateTime desc"),
            ("$filter", "isRead eq false"),
            ("$search", "\"hello\""),
        ]),
    );
}

#[tokio::test]
async fn outlook_get_message_success_projects_full_message() {
    let response = json!({
        "id": "m1",
        "subject": "Hi",
        "from": {"emailAddress": {"name": "Ada", "address": "a@b.c"}},
        "toRecipients": [
            {"emailAddress": {"name": "Bob", "address": "b@c.d"}},
            {"emailAddress": {"address": "e@f.g"}},
        ],
        "body": {"content": "<p>Hello</p>", "contentType": "html"},
        "receivedDateTime": "2026-01-01T00:00:00Z",
        "hasAttachments": true,
        "importance": "high",
        "categories": ["Work"],
        "isRead": true,
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("me/messages/m1"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("outlook_get_message")
        .call(args(&[("message_id", json!("m1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "m1",
            "subject": "Hi",
            "from_name": "Ada",
            "from_email": "a@b.c",
            "to": [
                {"name": "Bob", "email": "b@c.d"},
                {"name": "", "email": "e@f.g"},
            ],
            "body": "<p>Hello</p>",
            "bodyContentType": "html",
            "receivedDateTime": "2026-01-01T00:00:00Z",
            "hasAttachments": true,
            "importance": "high",
            "categories": ["Work"],
            "isRead": true,
        })
    );
    assert_get(&mock.requests()[0], "me/messages/m1", Vec::new());
}

#[tokio::test]
async fn outlook_send_mail_success_builds_payload() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("me/sendMail"),
        200,
        "{}",
    ));
    let ctx = context(mock.clone());

    let value = tool("outlook_send_mail")
        .call(
            args(&[
                ("to", json!("a@b.c, b@d.e")),
                ("subject", json!("Hi")),
                ("body", json!("Hello")),
                ("body_type", json!("HTML")),
                ("cc", json!("c@d.e")),
                ("save_to_sent", json!(false)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"status": "sent", "to": "a@b.c, b@d.e", "subject": "Hi"})
    );
    assert_post(
        &mock.requests()[0],
        "me/sendMail",
        &json!({
            "message": {
                "subject": "Hi",
                "body": {"contentType": "HTML", "content": "Hello"},
                "toRecipients": [
                    {"emailAddress": {"address": "a@b.c"}},
                    {"emailAddress": {"address": "b@d.e"}},
                ],
                "ccRecipients": [{"emailAddress": {"address": "c@d.e"}}],
            },
            "saveToSentItems": false,
        }),
    );
}

#[tokio::test]
async fn teams_list_teams_success() {
    let response = json!({
        "value": [{"id": "t1", "displayName": "Team", "description": "desc"}]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("me/joinedTeams"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("teams_list_teams").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"teams": [{"id": "t1", "displayName": "Team", "description": "desc"}]})
    );
    assert_get(&mock.requests()[0], "me/joinedTeams", Vec::new());
}

#[tokio::test]
async fn teams_list_channels_success() {
    let response = json!({
        "value": [{
            "id": "c1",
            "displayName": "General",
            "description": "",
            "membershipType": "standard",
        }]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("teams/t1/channels"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("teams_list_channels")
        .call(args(&[("team_id", json!("t1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "team_id": "t1",
            "channels": [{
                "id": "c1",
                "displayName": "General",
                "description": "",
                "membershipType": "standard",
            }],
        })
    );
    assert_get(&mock.requests()[0], "teams/t1/channels", Vec::new());
}

#[tokio::test]
async fn teams_send_channel_message_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &url("teams/t1/channels/c1/messages"),
        200,
        json!({"id": "msg1"}).to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("teams_send_channel_message")
        .call(
            args(&[
                ("team_id", json!("t1")),
                ("channel_id", json!("c1")),
                ("message", json!("hi")),
                ("content_type", json!("html")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "status": "sent",
            "messageId": "msg1",
            "team_id": "t1",
            "channel_id": "c1",
        })
    );
    assert_post(
        &mock.requests()[0],
        "teams/t1/channels/c1/messages",
        &json!({"body": {"contentType": "html", "content": "hi"}}),
    );
}

#[tokio::test]
async fn teams_get_channel_messages_success() {
    let response = json!({
        "value": [{
            "id": "msg1",
            "from": {"user": {"displayName": "Ada"}},
            "body": {"content": "hi", "contentType": "text"},
            "createdDateTime": "2026-01-01T00:00:00Z",
        }]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("teams/t1/channels/c1/messages"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("teams_get_channel_messages")
        .call(
            args(&[
                ("team_id", json!("t1")),
                ("channel_id", json!("c1")),
                ("max_results", json!(500)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "team_id": "t1",
            "channel_id": "c1",
            "messages": [{
                "id": "msg1",
                "from_name": "Ada",
                "body": "hi",
                "contentType": "text",
                "createdDateTime": "2026-01-01T00:00:00Z",
            }],
        })
    );
    assert_get(
        &mock.requests()[0],
        "teams/t1/channels/c1/messages",
        q(&[("$top", "50")]),
    );
}

#[tokio::test]
async fn onedrive_search_files_success() {
    let response = json!({
        "value": [{
            "id": "i1",
            "name": "report.txt",
            "size": 12,
            "lastModifiedDateTime": "2026-01-01T00:00:00Z",
            "webUrl": "https://onedrive/report",
            "file": {"mimeType": "text/plain"},
            "parentReference": {"path": "/drive/root:/Docs"},
        }]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("me/drive/root/search(q='report')"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("onedrive_search_files")
        .call(args(&[("query", json!("report"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "query": "report",
            "files": [{
                "id": "i1",
                "name": "report.txt",
                "size": 12,
                "lastModifiedDateTime": "2026-01-01T00:00:00Z",
                "webUrl": "https://onedrive/report",
                "mimeType": "text/plain",
                "path": "/drive/root:/Docs",
            }],
        })
    );
    assert_get(
        &mock.requests()[0],
        "me/drive/root/search(q='report')",
        q(&[("$top", "20")]),
    );
}

#[tokio::test]
async fn onedrive_list_files_success_detects_folders() {
    let response = json!({
        "value": [
            {"id": "f1", "name": "Docs", "folder": {"childCount": 1}, "webUrl": "u1"},
            {"id": "i1", "name": "a.txt", "size": 3, "webUrl": "u2"},
        ]
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("me/drive/root/children"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("onedrive_list_files").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({
            "path": "/",
            "items": [
                {
                    "id": "f1",
                    "name": "Docs",
                    "size": 0,
                    "type": "folder",
                    "lastModifiedDateTime": "",
                    "webUrl": "u1",
                },
                {
                    "id": "i1",
                    "name": "a.txt",
                    "size": 3,
                    "type": "file",
                    "lastModifiedDateTime": "",
                    "webUrl": "u2",
                },
            ],
        })
    );
    assert_get(
        &mock.requests()[0],
        "me/drive/root/children",
        q(&[("$top", "50")]),
    );
}

#[tokio::test]
async fn onedrive_download_text_file_uses_download_url() {
    let meta = json!({
        "name": "notes.txt",
        "size": 5,
        "file": {"mimeType": "text/plain"},
        "@microsoft.graph.downloadUrl": "https://download.example/notes",
    });
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i1"),
                200,
                meta.to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                "https://download.example/notes",
                200,
                "hello",
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("onedrive_download_file")
        .call(args(&[("item_id", json!("i1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "name": "notes.txt",
            "size": 5,
            "content_type": "text/plain",
            "content": "hello",
            "encoding": "text",
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_get(&requests[0], "me/drive/items/i1", Vec::new());
    assert_request(
        &requests[1],
        Expected {
            method: HttpMethod::Get,
            target: "https://download.example/notes",
            query: Vec::new(),
            headers: auth_only_headers(),
            body: None,
            timeout: Duration::from_secs(60),
            follow_redirects: true,
        },
    );
}

#[tokio::test]
async fn onedrive_download_binary_falls_back_to_content_endpoint() {
    let meta = json!({
        "name": "a.pdf",
        "size": 3,
        "file": {"mimeType": "application/pdf"},
    });
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i2"),
                200,
                meta.to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i2/content"),
                200,
                "PDF",
            ),
    );
    let ctx = context(mock.clone());

    let value = tool("onedrive_download_file")
        .call(args(&[("item_id", json!("i2"))]), &ctx)
        .await;
    let expected = base64::engine::general_purpose::STANDARD.encode(b"PDF");
    assert_eq!(
        value,
        json!({
            "name": "a.pdf",
            "size": 3,
            "content_type": "application/pdf",
            "content": expected,
            "encoding": "base64",
        })
    );
    let requests = mock.requests();
    assert_request(
        &requests[1],
        Expected {
            method: HttpMethod::Get,
            target: &url("me/drive/items/i2/content"),
            query: Vec::new(),
            headers: auth_only_headers(),
            body: None,
            timeout: Duration::from_secs(60),
            follow_redirects: true,
        },
    );
}

#[tokio::test]
async fn onedrive_upload_file_success() {
    let response = json!({
        "name": "a.txt",
        "id": "i1",
        "size": 5,
        "webUrl": "https://onedrive/a.txt",
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("me/drive/root:/Docs/a.txt:/content"),
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("onedrive_upload_file")
        .call(
            args(&[
                ("file_path", json!("Docs/a.txt")),
                ("content", json!("hello")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "status": "uploaded",
            "name": "a.txt",
            "id": "i1",
            "size": 5,
            "webUrl": "https://onedrive/a.txt",
        })
    );
    assert_request(
        &mock.requests()[0],
        Expected {
            method: HttpMethod::Put,
            target: &url("me/drive/root:/Docs/a.txt:/content"),
            query: Vec::new(),
            headers: vec![
                ("Authorization".to_string(), format!("Bearer {TOKEN}")),
                ("Content-Type".to_string(), "text/plain".to_string()),
            ],
            body: Some("hello".to_string()),
            timeout: Duration::from_secs(60),
            follow_redirects: false,
        },
    );
}

#[tokio::test]
async fn get_status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &url("me/joinedTeams"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("teams_list_teams").call(Map::new(), &ctx).await
    }

    assert_eq!(
        call(401, "{}").await,
        json!({"error": "Unauthorized. Access token may be expired or invalid."})
    );
    assert_eq!(
        call(403, "forbidden").await,
        json!({"error": "Forbidden. Missing required permission scope. Details: forbidden"})
    );
    assert_eq!(
        call(500, "boom").await,
        json!({"error": "Microsoft Graph API error 500: boom"})
    );
    let value = call(200, "not json").await;
    let message = value["error"].as_str().expect("error string");
    assert!(
        message.starts_with("Microsoft Graph API request failed: "),
        "unexpected message: {message}"
    );
}

#[tokio::test]
async fn post_status_table_matches_upstream() {
    async fn call(status: u16, body: &str) -> Value {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &url("me/sendMail"),
            status,
            body,
        ));
        let ctx = context(mock);
        tool("outlook_send_mail")
            .call(
                args(&[
                    ("to", json!("a@b.c")),
                    ("subject", json!("s")),
                    ("body", json!("b")),
                ]),
                &ctx,
            )
            .await
    }

    // 202 and empty 2xx bodies are accepted by `_post` before the projection.
    assert_eq!(
        call(202, "").await,
        json!({"status": "sent", "to": "a@b.c", "subject": "s"})
    );
    assert_eq!(
        call(200, "").await,
        json!({"status": "sent", "to": "a@b.c", "subject": "s"})
    );
    assert_eq!(
        call(400, "bad").await,
        json!({"error": "Microsoft Graph API error 400: bad"})
    );
    assert_eq!(
        call(403, "no").await,
        json!({"error": "Forbidden. Missing required permission scope. Details: no"})
    );
}

#[tokio::test]
async fn required_argument_guards_match_upstream() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    for name in [
        "outlook_get_message",
        "teams_list_channels",
        "onedrive_search_files",
        "teams_send_channel_message",
        "onedrive_upload_file",
    ] {
        let value = tool(name).call(Map::new(), &ctx).await;
        assert!(
            value.get("error").is_some(),
            "{name} should reject missing arguments"
        );
    }

    let value = tool("outlook_get_message")
        .call(args(&[("message_id", json!(""))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "message_id is required"}));

    let value = tool("onedrive_download_file").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Provide one of: item_id or file_path"})
    );

    let value = tool("onedrive_upload_file")
        .call(
            args(&[("file_path", json!("a.txt")), ("content", json!(""))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "file_path and content are required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn download_failures_match_upstream() {
    // Metadata success, download status is not 200.
    let meta = json!({"name": "a", "size": 1, "file": {"mimeType": "text/plain"}});
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i1"),
                200,
                meta.to_string(),
            )
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i1/content"),
                500,
                "boom",
            ),
    );
    let ctx = context(mock);
    let value = tool("onedrive_download_file")
        .call(args(&[("item_id", json!("i1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Download failed with status 500"}));

    // Metadata failure is returned before any download.
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("me/drive/items/i1"),
        404,
        "missing",
    ));
    let ctx = context(mock.clone());
    let value = tool("onedrive_download_file")
        .call(args(&[("item_id", json!("i1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Microsoft Graph API error 404: missing"})
    );
    assert_eq!(mock.requests().len(), 1);

    // Download timeout and transport failure.
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i1"),
                200,
                meta.to_string(),
            )
            .with_timeout_for(HttpMethod::Get, &url("me/drive/items/i1/content")),
    );
    let ctx = context(mock);
    let value = tool("onedrive_download_file")
        .call(args(&[("item_id", json!("i1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "File download timed out"}));
}

#[tokio::test]
async fn upload_failures_match_upstream() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("me/drive/root:/a.txt:/content"),
        400,
        "bad upload",
    ));
    let ctx = context(mock);
    let value = tool("onedrive_upload_file")
        .call(
            args(&[("file_path", json!("a.txt")), ("content", json!("x"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Upload failed with status 400: bad upload"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        &url("me/drive/root:/a.txt:/content"),
        200,
        "not json",
    ));
    let ctx = context(mock);
    let value = tool("onedrive_upload_file")
        .call(
            args(&[("file_path", json!("a.txt")), ("content", json!("x"))]),
            &ctx,
        )
        .await;
    let message = value["error"].as_str().expect("error string");
    assert!(
        message.starts_with("Upload failed: "),
        "unexpected message: {message}"
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_timeout_for(HttpMethod::Put, &url("me/drive/root:/a.txt:/content")),
    );
    let ctx = context(mock);
    let value = tool("onedrive_upload_file")
        .call(
            args(&[("file_path", json!("a.txt")), ("content", json!("x"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "File upload timed out"}));
}

#[tokio::test]
async fn transport_failures_redact_the_token() {
    let message = format!("tls failure for {TOKEN}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("me/joinedTeams"),
        &message,
    ));
    let ctx = context(mock);
    let value = tool("teams_list_teams").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Microsoft Graph API request failed: tls failure for [REDACTED]"})
    );

    let meta = json!({"name": "a", "size": 1, "file": {"mimeType": "application/pdf"}});
    let message = format!("reset for {TOKEN}");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Get,
                &url("me/drive/items/i1"),
                200,
                meta.to_string(),
            )
            .with_network_error_for(HttpMethod::Get, &url("me/drive/items/i1/content"), &message),
    );
    let ctx = context(mock);
    let value = tool("onedrive_download_file")
        .call(args(&[("item_id", json!("i1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Download failed: reset for [REDACTED]"})
    );
}
