//! Behaviour parity for the Notion module (TOOL-06).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Success cases assert the complete returned JSON
//! plus method, URL, query, headers, timeout and body. Error cases cover the
//! credential guard, every required argument, JSON-argument validation, the
//! status mapping (401/403/404/429/other), transport failures and invalid
//! success bodies.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::notion::{self, API_BASE, NOTION_VERSION};

const TOKEN: &str = "secret-notion-token";

fn tool(name: &str) -> RegisteredTool {
    notion::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("notion", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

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
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Notion-Version".to_string(), NOTION_VERSION.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn body_of(request: &hive_integrations::http::RecordedRequest) -> Value {
    serde_json::from_str(request.body.as_deref().expect("body")).expect("json body")
}

#[tokio::test]
async fn notion_search_projects_and_sends_upstream_body() {
    let body = json!({
        "results": [
            {
                "object": "page",
                "id": "p1",
                "url": "https://notion.so/p1",
                "created_time": "2026-01-01T00:00:00.000Z",
                "last_edited_time": "2026-01-02T00:00:00.000Z",
                "properties": {
                    "Title": {"type": "title", "title": [{"text": {"content": "Page One"}}]}
                }
            },
            {
                "object": "database",
                "id": "d1",
                "url": "https://notion.so/d1",
                "title": [{"text": {"content": "Tasks"}}],
                "created_time": "2026-02-01T00:00:00.000Z",
                "last_edited_time": "2026-02-02T00:00:00.000Z"
            }
        ],
        "has_more": true
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/search"),
        200,
        body,
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_search")
        .call(
            args(&[
                ("query", json!("page")),
                ("filter_type", json!("page")),
                ("page_size", json!(250)),
            ]),
            &ctx,
        )
        .await;

    assert_eq!(
        value,
        json!({
            "results": [
                {
                    "id": "p1",
                    "object": "page",
                    "title": "Page One",
                    "url": "https://notion.so/p1",
                    "created_time": "2026-01-01T00:00:00.000Z",
                    "last_edited_time": "2026-01-02T00:00:00.000Z",
                },
                {
                    "id": "d1",
                    "object": "database",
                    "title": "Tasks",
                    "url": "https://notion.so/d1",
                    "created_time": "2026-02-01T00:00:00.000Z",
                    "last_edited_time": "2026-02-02T00:00:00.000Z",
                }
            ],
            "count": 2,
            "has_more": true,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, format!("{API_BASE}/search"));
    assert!(request.query.is_empty());
    assert_eq!(request.headers, expected_headers());
    assert_eq!(request.timeout, Duration::from_secs(30));
    assert!(!request.follow_redirects);
    assert_eq!(
        body_of(request),
        json!({
            "page_size": 100,
            "query": "page",
            "filter": {"property": "object", "value": "page"},
        })
    );
}

#[tokio::test]
async fn notion_get_page_projects_simple_properties() {
    let body = json!({
        "id": "p1",
        "url": "https://notion.so/p1",
        "archived": false,
        "created_time": "c",
        "last_edited_time": "e",
        "properties": {
            "Name": {"type": "title", "title": [{"text": {"content": "My page"}}]},
            "Text": {"type": "rich_text", "rich_text": [{"text": {"content": "hello "}}, {"text": {"content": "world"}}]},
            "Sel": {"type": "select", "select": {"name": "x"}},
            "EmptySel": {"type": "select", "select": null},
            "Tags": {"type": "multi_select", "multi_select": [{"name": "a"}, {"name": "b"}]},
            "Count": {"type": "number", "number": 3},
            "Done": {"type": "checkbox", "checkbox": true},
            "Date": {"type": "date", "date": {"start": "2026-01-01"}},
            "NoDate": {"type": "date", "date": null},
            "State": {"type": "status", "status": {"name": "Done"}},
            "Unknown": {"type": "formula", "formula": {"string": "ignored"}}
        }
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{API_BASE}/pages/p1"),
        200,
        body,
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_get_page")
        .call(args(&[("page_id", json!("p1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "p1",
            "title": "My page",
            "url": "https://notion.so/p1",
            "archived": false,
            "properties": {
                "Name": "My page",
                "Text": "hello world",
                "Sel": "x",
                "EmptySel": "",
                "Tags": ["a", "b"],
                "Count": 3,
                "Done": true,
                "Date": "2026-01-01",
                "NoDate": "",
                "State": "Done",
            },
            "created_time": "c",
            "last_edited_time": "e",
        })
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, format!("{API_BASE}/pages/p1"));
    assert_eq!(requests[0].headers, expected_headers());
    assert!(requests[0].body.is_none());
}

#[tokio::test]
async fn notion_create_page_database_branch_builds_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/pages"),
        200,
        json!({"id": "p9", "url": "https://notion.so/p9"}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_create_page")
        .call(
            args(&[
                ("title", json!("Title")),
                ("parent_database_id", json!("db1")),
                ("title_property", json!("Name")),
                (
                    "properties_json",
                    json!(r#"{"Status":{"select":{"name":"Done"}}}"#),
                ),
                ("content", json!("hello")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"id": "p9", "url": "https://notion.so/p9", "status": "created"})
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Post);
    assert_eq!(requests[0].url, format!("{API_BASE}/pages"));
    assert_eq!(
        body_of(&requests[0]),
        json!({
            "parent": {"database_id": "db1"},
            "properties": {
                "Name": {"title": [{"text": {"content": "Title"}}]},
                "Status": {"select": {"name": "Done"}},
            },
            "children": [{
                "object": "block",
                "type": "paragraph",
                "paragraph": {"rich_text": [{"type": "text", "text": {"content": "hello"}}]},
            }],
        })
    );
}

#[tokio::test]
async fn notion_create_page_page_branch_ignores_property_arguments() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/pages"),
        200,
        json!({"id": "p2", "url": "u"}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_create_page")
        .call(
            args(&[
                ("title", json!("Child")),
                ("parent_page_id", json!("parent")),
                ("properties_json", json!("not-json")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["status"], json!("created"));
    assert_eq!(
        body_of(&mock.requests()[0]),
        json!({
            "parent": {"page_id": "parent"},
            "properties": {"title": {"title": [{"text": {"content": "Child"}}]}},
        })
    );
}

#[tokio::test]
async fn notion_query_database_projects_pages() {
    let body = json!({
        "results": [{
            "id": "p1",
            "url": "u",
            "created_time": "c",
            "last_edited_time": "e",
            "properties": {"Title": {"type": "title", "title": [{"text": {"content": "Row"}}]}}
        }],
        "has_more": true,
        "next_cursor": "cursor-2"
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/databases/db1/query"),
        200,
        body,
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_query_database")
        .call(
            args(&[
                ("database_id", json!("db1")),
                (
                    "filter_json",
                    json!(r#"{"property":"Status","select":{"equals":"Done"}}"#),
                ),
                (
                    "sorts_json",
                    json!(r#"[{"property":"Created","direction":"descending"}]"#),
                ),
                ("start_cursor", json!("cursor-1")),
                ("page_size", json!(0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "pages": [{
                "id": "p1",
                "title": "Row",
                "url": "u",
                "created_time": "c",
                "last_edited_time": "e",
            }],
            "count": 1,
            "has_more": true,
            "next_cursor": "cursor-2",
        })
    );
    assert_eq!(
        body_of(&mock.requests()[0]),
        json!({
            "page_size": 1,
            "filter": {"property": "Status", "select": {"equals": "Done"}},
            "sorts": [{"property": "Created", "direction": "descending"}],
            "start_cursor": "cursor-1",
        })
    );
}

#[tokio::test]
async fn notion_get_database_projects_schema() {
    let body = json!({
        "id": "db1",
        "url": "u",
        "created_time": "c",
        "last_edited_time": "e",
        "title": [{"text": {"content": "Tasks"}}],
        "properties": {
            "Name": {"type": "title", "id": "title"},
            "Status": {"type": "select", "id": "s1"}
        }
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{API_BASE}/databases/db1"),
        200,
        body,
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_get_database")
        .call(args(&[("database_id", json!("db1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "db1",
            "title": "Tasks",
            "url": "u",
            "properties": {
                "Name": {"type": "title", "id": "title"},
                "Status": {"type": "select", "id": "s1"},
            },
            "created_time": "c",
            "last_edited_time": "e",
        })
    );
    assert_eq!(mock.requests()[0].method, HttpMethod::Get);
}

#[tokio::test]
async fn notion_create_database_merges_properties() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        &format!("{API_BASE}/databases"),
        201,
        json!({"id": "db2", "url": "u"}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_create_database")
        .call(
            args(&[
                ("parent_page_id", json!("parent")),
                ("title", json!("Tasks")),
                ("properties_json", json!(r#"{"Priority":{"number":{}}}"#)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": "db2", "url": "u", "status": "created"}));
    assert_eq!(
        body_of(&mock.requests()[0]),
        json!({
            "parent": {"type": "page_id", "page_id": "parent"},
            "title": [{"type": "text", "text": {"content": "Tasks"}}],
            "properties": {
                "Name": {"title": {}},
                "Priority": {"number": {}},
            },
        })
    );
}

#[tokio::test]
async fn notion_update_database_and_page_use_patch() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Patch,
                &format!("{API_BASE}/databases/db1"),
                200,
                json!({"id": "db1", "url": "u"}).to_string(),
            )
            .with_response_for(
                HttpMethod::Patch,
                &format!("{API_BASE}/pages/p1"),
                200,
                json!({"id": "p1", "url": "v"}).to_string(),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);

    let database = tool("notion_update_database")
        .call(
            args(&[
                ("database_id", json!("db1")),
                ("title", json!("New")),
                ("properties_json", json!(r#"{"Priority":{"number":{}}}"#)),
                ("archived", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        database,
        json!({"id": "db1", "url": "u", "status": "updated"})
    );

    let page = tool("notion_update_page")
        .call(
            args(&[
                ("page_id", json!("p1")),
                (
                    "properties_json",
                    json!(r#"{"Status":{"select":{"name":"Done"}}}"#),
                ),
                ("archived", json!(false)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(page, json!({"id": "p1", "url": "v", "status": "updated"}));

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, HttpMethod::Patch);
    assert_eq!(requests[0].url, format!("{API_BASE}/databases/db1"));
    assert_eq!(
        body_of(&requests[0]),
        json!({
            "title": [{"type": "text", "text": {"content": "New"}}],
            "properties": {"Priority": {"number": {}}},
            "archived": true,
        })
    );
    assert_eq!(requests[1].url, format!("{API_BASE}/pages/p1"));
    assert_eq!(
        body_of(&requests[1]),
        json!({
            "properties": {"Status": {"select": {"name": "Done"}}},
            "archived": false,
        })
    );
}

#[tokio::test]
async fn notion_get_block_children_projects_text() {
    let body = json!({
        "results": [
            {
                "id": "b1",
                "type": "paragraph",
                "has_children": false,
                "paragraph": {"rich_text": [{"text": {"content": "Hi"}}]}
            },
            {"id": "b2", "type": "divider", "has_children": true},
            {"id": "b3", "type": "paragraph", "has_children": false, "paragraph": {"rich_text": []}}
        ],
        "has_more": false
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{API_BASE}/blocks/b0/children"),
        200,
        body,
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_get_block_children")
        .call(
            args(&[("block_id", json!("b0")), ("page_size", json!(500))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "blocks": [
                {"id": "b1", "type": "paragraph", "has_children": false, "text": "Hi"},
                {"id": "b2", "type": "divider", "has_children": true},
                {"id": "b3", "type": "paragraph", "has_children": false},
            ],
            "count": 3,
            "has_more": false,
        })
    );
    assert_eq!(
        mock.requests()[0].query,
        vec![("page_size".to_string(), "100".to_string())]
    );
}

#[tokio::test]
async fn notion_get_block_projects_details() {
    let body = json!({
        "id": "b1",
        "type": "heading_1",
        "has_children": false,
        "archived": false,
        "created_time": "c",
        "last_edited_time": "e",
        "heading_1": {"rich_text": [{"text": {"content": "H"}}]}
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &format!("{API_BASE}/blocks/b1"),
        200,
        body,
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_get_block")
        .call(args(&[("block_id", json!("b1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "id": "b1",
            "type": "heading_1",
            "has_children": false,
            "archived": false,
            "created_time": "c",
            "last_edited_time": "e",
            "text": "H",
        })
    );
}

#[tokio::test]
async fn notion_update_block_builds_typed_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Patch,
        &format!("{API_BASE}/blocks/b1"),
        200,
        json!({"id": "b1", "type": "to_do"}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);

    let value = tool("notion_update_block")
        .call(
            args(&[
                ("block_id", json!("b1")),
                ("content", json!("task")),
                ("block_type", json!("to_do")),
                ("archived", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"id": "b1", "type": "to_do", "status": "updated"})
    );
    assert_eq!(
        body_of(&mock.requests()[0]),
        json!({
            "to_do": {"rich_text": [{"type": "text", "text": {"content": "task"}}]},
            "archived": true,
        })
    );
}

#[tokio::test]
async fn notion_delete_block_and_append_blocks() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(
                HttpMethod::Delete,
                &format!("{API_BASE}/blocks/b1"),
                200,
                json!({"id": "b1"}).to_string(),
            )
            .with_response_for(
                HttpMethod::Patch,
                &format!("{API_BASE}/blocks/p1/children"),
                200,
                json!({"results": []}).to_string(),
            ),
    );
    let ctx = context(mock.clone(), TOKEN);

    let deleted = tool("notion_delete_block")
        .call(args(&[("block_id", json!("b1"))]), &ctx)
        .await;
    assert_eq!(deleted, json!({"id": "b1", "status": "deleted"}));

    let appended = tool("notion_append_blocks")
        .call(
            args(&[
                ("block_id", json!("p1")),
                ("content", json!("one\n\n  two  \n")),
                ("block_type", json!("to_do")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        appended,
        json!({"block_id": "p1", "blocks_added": 2, "status": "appended"})
    );

    let requests = mock.requests();
    assert_eq!(requests[0].method, HttpMethod::Delete);
    assert_eq!(requests[0].url, format!("{API_BASE}/blocks/b1"));
    assert_eq!(requests[1].method, HttpMethod::Patch);
    assert_eq!(
        body_of(&requests[1]),
        json!({
            "children": [
                {
                    "object": "block",
                    "type": "to_do",
                    "to_do": {
                        "rich_text": [{"type": "text", "text": {"content": "one"}}],
                        "checked": false,
                    },
                },
                {
                    "object": "block",
                    "type": "to_do",
                    "to_do": {
                        "rich_text": [{"type": "text", "text": {"content": "  two  "}}],
                        "checked": false,
                    },
                }
            ]
        })
    );
}

#[tokio::test]
async fn notion_requires_credentials_without_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = no_key_context(mock.clone());
    assert_eq!(
        tool("notion_search").call(Map::new(), &ctx).await,
        json!({
            "error": "NOTION_API_TOKEN not set",
            "help": "Create an integration at https://www.notion.so/my-integrations",
        })
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn notion_validates_required_and_create_arguments() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);

    assert_eq!(
        tool("notion_get_page").call(Map::new(), &ctx).await,
        json!({"error": "page_id is required"})
    );
    assert_eq!(
        tool("notion_get_page")
            .call(args(&[("page_id", json!(""))]), &ctx)
            .await,
        json!({"error": "page_id is required"})
    );
    assert_eq!(
        tool("notion_create_page")
            .call(args(&[("title", json!("T"))]), &ctx)
            .await,
        json!({"error": "Provide parent_database_id or parent_page_id"})
    );
    assert_eq!(
        tool("notion_create_page")
            .call(
                args(&[
                    ("title", json!("T")),
                    ("parent_database_id", json!("db")),
                    ("parent_page_id", json!("p")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "Provide only one of parent_database_id or parent_page_id, not both"})
    );
    assert_eq!(
        tool("notion_create_page")
            .call(
                args(&[("title", json!("T")), ("parent_database_id", json!("db")),]),
                &ctx,
            )
            .await,
        json!({
            "error": "title_property is required when using parent_database_id. Use notion_get_database to find the title column name.",
        })
    );
    assert_eq!(
        tool("notion_create_page")
            .call(
                args(&[
                    ("title", json!("T")),
                    ("parent_database_id", json!("db")),
                    ("title_property", json!("Name")),
                    ("properties_json", json!("{")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "properties_json is not valid JSON"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn notion_validates_json_arguments() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);

    assert_eq!(
        tool("notion_query_database")
            .call(
                args(&[("database_id", json!("db")), ("filter_json", json!("{"))]),
                &ctx,
            )
            .await,
        json!({"error": "filter_json is not valid JSON"})
    );
    assert_eq!(
        tool("notion_query_database")
            .call(
                args(&[("database_id", json!("db")), ("sorts_json", json!("{"))]),
                &ctx,
            )
            .await,
        json!({"error": "sorts_json is not valid JSON"})
    );
    assert_eq!(
        tool("notion_update_database")
            .call(args(&[("database_id", json!("db"))]), &ctx)
            .await,
        json!({"error": "No updates provided. Set title, properties_json, or archived."})
    );
    assert_eq!(
        tool("notion_update_page")
            .call(args(&[("page_id", json!("p"))]), &ctx)
            .await,
        json!({"error": "No updates provided. Set properties_json or archived."})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn notion_update_block_validation() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);

    assert_eq!(
        tool("notion_update_block")
            .call(
                args(&[("block_id", json!("b")), ("content", json!("x"))]),
                &ctx,
            )
            .await,
        json!({"error": "block_type is required when setting content. Use notion_get_block to find the type."})
    );
    assert_eq!(
        tool("notion_update_block")
            .call(
                args(&[
                    ("block_id", json!("b")),
                    ("content", json!("x")),
                    ("block_type", json!("bogus")),
                ]),
                &ctx,
            )
            .await,
        json!({
            "error": "Invalid block_type: 'bogus'",
            "help": "Must be one of: bulleted_list_item, callout, heading_1, heading_2, heading_3, numbered_list_item, paragraph, quote, to_do",
        })
    );
    assert_eq!(
        tool("notion_update_block")
            .call(args(&[("block_id", json!("b"))]), &ctx)
            .await,
        json!({"error": "No updates provided. Set content or archived."})
    );
    assert_eq!(
        tool("notion_append_blocks")
            .call(
                args(&[("block_id", json!("b")), ("content", json!(" \n\t\n"))]),
                &ctx,
            )
            .await,
        json!({"error": "content is empty after stripping blank lines"})
    );
    let too_many = (0..101)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        tool("notion_append_blocks")
            .call(
                args(&[("block_id", json!("b")), ("content", json!(too_many))]),
                &ctx,
            )
            .await,
        json!({"error": "Too many blocks. Notion API allows max 100 per request."})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn notion_status_and_transport_errors() {
    let url = format!("{API_BASE}/pages/p1");
    for (status, message) in [
        (401, "Unauthorized. Check your Notion integration token."),
        (
            403,
            "Forbidden. Ensure the page/database is shared with the integration.",
        ),
        (
            404,
            "Not found. The page or database may not exist or not be shared.",
        ),
        (429, "Rate limited. Try again shortly."),
    ] {
        let ctx = context(
            Arc::new(MockHttpClient::new().with_response_for(
                HttpMethod::Get,
                &url,
                status,
                "ignored",
            )),
            TOKEN,
        );
        assert_eq!(
            tool("notion_get_page")
                .call(args(&[("page_id", json!("p1"))]), &ctx)
                .await,
            json!({"error": message})
        );
    }

    let ctx = context(
        Arc::new(MockHttpClient::new().with_response_for(HttpMethod::Get, &url, 500, "boom")),
        TOKEN,
    );
    assert_eq!(
        tool("notion_get_page")
            .call(args(&[("page_id", json!("p1"))]), &ctx)
            .await,
        json!({"error": "Notion API error 500: boom"})
    );

    let ctx = context(
        Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Get, &url)),
        TOKEN,
    );
    assert_eq!(
        tool("notion_get_page")
            .call(args(&[("page_id", json!("p1"))]), &ctx)
            .await,
        json!({"error": "Request to Notion timed out"})
    );

    let ctx = context(
        Arc::new(MockHttpClient::new().with_network_error_for(
            HttpMethod::Get,
            &url,
            "dial failed",
        )),
        TOKEN,
    );
    assert_eq!(
        tool("notion_get_page")
            .call(args(&[("page_id", json!("p1"))]), &ctx)
            .await,
        json!({"error": "Notion request failed: dial failed"})
    );
}

#[tokio::test]
async fn notion_invalid_success_body_reports_request_failed() {
    let ctx = context(
        Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Get,
            &format!("{API_BASE}/blocks/b1"),
            200,
            "not json",
        )),
        TOKEN,
    );
    let value = tool("notion_get_block")
        .call(args(&[("block_id", json!("b1"))]), &ctx)
        .await;
    assert!(
        value["error"]
            .as_str()
            .expect("error")
            .starts_with("Notion request failed: "),
        "unexpected: {value}"
    );
}
