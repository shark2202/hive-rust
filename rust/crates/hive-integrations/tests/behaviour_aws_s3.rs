//! Behaviour parity for the AWS S3 module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, query order, body, the SigV4 header layout and the 30 s
//! timeout, and an error path (credential guard, argument guards, status table,
//! timeouts and secret redaction, R-018). The exact SigV4 vector is asserted in
//! the module's unit test with a fixed clock.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::aws_s3;

const ACCESS_KEY: &str = "test-access-key";
const SECRET_KEY: &str = "test-secret-key";
const TIMEOUT: Duration = Duration::from_secs(30);
const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const HELLO_SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

fn tool(name: &str) -> RegisteredTool {
    aws_s3::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("aws_access_key", ACCESS_KEY),
            ("aws_secret_key", SECRET_KEY),
        ])),
    )
}

fn no_credentials_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[
            ("aws_access_key", ""),
            ("aws_secret_key", ""),
        ])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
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
                "array" => json!(["x"]),
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)] // Mirrors the request parts being asserted.
fn assert_signed(
    request: &RecordedRequest,
    method: HttpMethod,
    url: &str,
    query: Vec<(String, String)>,
    extra: &[(&str, &str)],
    body: Option<&str>,
    signed_headers: &str,
    payload_hash: &str,
) {
    assert_eq!(request.method, method, "method for {url}");
    assert_eq!(request.url, url, "url");
    assert_eq!(request.query, query, "query for {url}");
    assert_eq!(request.timeout, TIMEOUT, "timeout for {url}");
    assert!(!request.follow_redirects);
    assert_eq!(request.body.as_deref(), body, "body for {url}");

    let headers = &request.headers;
    assert_eq!(headers.len(), extra.len() + 4, "header count for {url}");
    for (index, (name, value)) in extra.iter().enumerate() {
        assert_eq!(headers[index], (name.to_string(), value.to_string()));
    }
    let host = &headers[extra.len()];
    assert_eq!(host.0, "host");
    assert!(
        url.starts_with(&format!("https://{}", host.1)),
        "host {} for {}",
        host.1,
        url
    );

    let amz_date = &headers[extra.len() + 1];
    assert_eq!(amz_date.0, "x-amz-date");
    assert_eq!(amz_date.1.len(), 16, "amz date {}", amz_date.1);
    assert!(amz_date.1.ends_with('Z') && amz_date.1.as_bytes()[8] == b'T');

    assert_eq!(headers[extra.len() + 2].0, "x-amz-content-sha256");
    assert_eq!(headers[extra.len() + 2].1, payload_hash);

    let datestamp = &amz_date.1[..8];
    let authorization = &headers[extra.len() + 3];
    assert_eq!(authorization.0, "Authorization");
    let prefix = format!(
        "AWS4-HMAC-SHA256 Credential={ACCESS_KEY}/{datestamp}/us-east-1/s3/aws4_request,SignedHeaders={signed_headers},Signature="
    );
    assert!(
        authorization.1.starts_with(&prefix),
        "authorization {}",
        authorization.1
    );
    let signature = &authorization.1[prefix.len()..];
    assert_eq!(signature.len(), 64);
    assert!(
        signature
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );
}

#[test]
fn every_action_requires_credentials() {
    for registered in aws_s3::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_credentials_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY are required",
                "help": "Set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment variables",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn list_buckets_success_parses_xml() {
    let body = r#"<?xml version="1.0" encoding="UTF-8"?>
        <ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
          <Buckets>
            <Bucket><Name>alpha</Name><CreationDate>2024-01-01T00:00:00.000Z</CreationDate></Bucket>
            <Bucket><Name>beta</Name><CreationDate>2024-02-02T00:00:00.000Z</CreationDate></Bucket>
          </Buckets>
        </ListAllMyBucketsResult>"#;
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        "https://s3.amazonaws.com/",
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_list_buckets").call(args(&[]), &ctx).await;
    assert_eq!(
        value,
        json!({
            "count": 2,
            "buckets": [
                {"name": "alpha", "creation_date": "2024-01-01T00:00:00.000Z"},
                {"name": "beta", "creation_date": "2024-02-02T00:00:00.000Z"},
            ],
        })
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Get,
        "https://s3.amazonaws.com/",
        query(&[]),
        &[],
        None,
        "host;x-amz-content-sha256;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn list_objects_success_parses_prefixes_and_truncation() {
    let body = r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
          <Contents>
            <Key>photos/a &amp; b.jpg</Key>
            <Size>10</Size>
            <LastModified>2024-01-01T00:00:00.000Z</LastModified>
          </Contents>
          <CommonPrefixes><Prefix>photos/</Prefix></CommonPrefixes>
          <IsTruncated>true</IsTruncated>
          <NextContinuationToken>tok</NextContinuationToken>
        </ListBucketResult>"#;
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        "https://bucket.s3.us-east-1.amazonaws.com/",
        200,
        body,
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_list_objects")
        .call(
            args(&[
                ("bucket", json!("bucket")),
                ("prefix", json!("photos/")),
                ("delimiter", json!("/")),
                ("max_keys", json!(50)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "objects": [{
                "key": "photos/a & b.jpg",
                "size": 10,
                "last_modified": "2024-01-01T00:00:00.000Z",
            }],
            "common_prefixes": ["photos/"],
            "next_continuation_token": "tok",
        })
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Get,
        "https://bucket.s3.us-east-1.amazonaws.com/",
        query(&[
            ("list-type", "2"),
            ("max-keys", "50"),
            ("prefix", "photos/"),
            ("delimiter", "/"),
        ]),
        &[],
        None,
        "host;x-amz-content-sha256;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn get_object_success_ranges_and_projects_text() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        206,
        vec![
            ("content-type".to_string(), "text/plain".to_string()),
            ("content-length".to_string(), "5".to_string()),
            (
                "last-modified".to_string(),
                "Mon, 01 Jan 2024 00:00:00 GMT".to_string(),
            ),
            ("etag".to_string(), "\"abc\"".to_string()),
        ],
        "hello",
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_get_object")
        .call(
            args(&[("bucket", json!("bucket")), ("key", json!("key.txt"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "key": "key.txt",
            "content_type": "text/plain",
            "size": "5",
            "last_modified": "Mon, 01 Jan 2024 00:00:00 GMT",
            "etag": "\"abc\"",
            "content": "hello",
        })
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Get,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        query(&[]),
        &[("Range", "bytes=0-9999")],
        None,
        "Range;host;x-amz-content-sha256;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn get_object_binary_response_returns_a_preview() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        "https://bucket.s3.us-east-1.amazonaws.com/blob",
        200,
        vec![(
            "content-type".to_string(),
            "application/octet-stream".to_string(),
        )],
        "abcde",
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_get_object")
        .call(
            args(&[("bucket", json!("bucket")), ("key", json!("blob"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "key": "blob",
            "content_type": "application/octet-stream",
            "size": null,
            "last_modified": null,
            "etag": null,
            "content_preview": "[binary data, 5 bytes]",
        })
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Get,
        "https://bucket.s3.us-east-1.amazonaws.com/blob",
        query(&[]),
        &[("Range", "bytes=0-9999")],
        None,
        "Range;host;x-amz-content-sha256;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn put_object_success_signs_the_body() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Put,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        200,
        vec![("etag".to_string(), "\"abc\"".to_string())],
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_put_object")
        .call(
            args(&[
                ("bucket", json!("bucket")),
                ("key", json!("key.txt")),
                ("content", json!("hello")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"result": "uploaded", "key": "key.txt", "etag": "\"abc\"", "size": 5})
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Put,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        query(&[]),
        &[("content-type", "text/plain")],
        Some("hello"),
        "content-type;host;x-amz-content-sha256;x-amz-date",
        HELLO_SHA,
    );
}

#[tokio::test]
async fn delete_object_success() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Delete,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        204,
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_delete_object")
        .call(
            args(&[("bucket", json!("bucket")), ("key", json!("key.txt"))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"result": "deleted", "key": "key.txt"}));
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Delete,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        query(&[]),
        &[],
        None,
        "host;x-amz-content-sha256;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn copy_object_success_sends_the_copy_source() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Put,
        "https://dest.s3.us-east-1.amazonaws.com/copied.txt",
        200,
        "<CopyObjectResult/>",
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_copy_object")
        .call(
            args(&[
                ("source_bucket", json!("src")),
                ("source_key", json!("k")),
                ("dest_bucket", json!("dest")),
                ("dest_key", json!("copied.txt")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "result": "copied",
            "source": "src/k",
            "destination": "dest/copied.txt",
        })
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Put,
        "https://dest.s3.us-east-1.amazonaws.com/copied.txt",
        query(&[]),
        &[("x-amz-copy-source", "/src/k")],
        None,
        "host;x-amz-content-sha256;x-amz-copy-source;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn get_object_metadata_success_uses_head() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Head,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        200,
        vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("content-length".to_string(), "12".to_string()),
            (
                "last-modified".to_string(),
                "Mon, 01 Jan 2024 00:00:00 GMT".to_string(),
            ),
            ("etag".to_string(), "\"abc\"".to_string()),
            ("x-amz-storage-class".to_string(), "GLACIER".to_string()),
            ("x-amz-meta-owner".to_string(), "ada".to_string()),
        ],
        "",
    ));
    let ctx = context(mock.clone());

    let value = tool("s3_get_object_metadata")
        .call(
            args(&[("bucket", json!("bucket")), ("key", json!("key.txt"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "key": "key.txt",
            "content_type": "application/json",
            "content_length": "12",
            "last_modified": "Mon, 01 Jan 2024 00:00:00 GMT",
            "etag": "\"abc\"",
            "storage_class": "GLACIER",
            "meta_owner": "ada",
        })
    );
    assert_signed(
        &mock.requests()[0],
        HttpMethod::Head,
        "https://bucket.s3.us-east-1.amazonaws.com/key.txt",
        query(&[]),
        &[],
        None,
        "host;x-amz-content-sha256;x-amz-date",
        EMPTY_SHA,
    );
}

#[tokio::test]
async fn generate_presigned_url_success() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    let value = tool("s3_generate_presigned_url")
        .call(
            args(&[("bucket", json!("bucket")), ("key", json!("key.txt"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value.get("expires_in").cloned().unwrap_or_default(),
        json!(3600)
    );
    assert_eq!(
        value.get("key").cloned().unwrap_or_default(),
        json!("key.txt")
    );
    assert_eq!(
        value.get("bucket").cloned().unwrap_or_default(),
        json!("bucket")
    );
    let url = value.get("url").and_then(Value::as_str).unwrap_or_default();
    let prefix = "https://bucket.s3.us-east-1.amazonaws.com/key.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=";
    assert!(url.starts_with(prefix), "url {url}");
    assert!(
        url.contains("%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date="),
        "url {url}"
    );
    assert!(url.contains("&X-Amz-Expires=3600&"), "url {url}");
    assert!(
        url.contains("&X-Amz-SignedHeaders=host&X-Amz-Signature="),
        "url {url}"
    );
    let signature = url.rsplit("X-Amz-Signature=").next().unwrap_or_default();
    assert_eq!(signature.len(), 64);
    assert!(
        signature
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );
    assert!(mock.requests().is_empty());

    let value = tool("s3_generate_presigned_url")
        .call(
            args(&[
                ("bucket", json!("bucket")),
                ("key", json!("key.txt")),
                ("expires_in", json!(0)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value.get("expires_in").cloned().unwrap_or_default(),
        json!(1)
    );

    let value = tool("s3_generate_presigned_url")
        .call(
            args(&[
                ("bucket", json!("bucket")),
                ("key", json!("key.txt")),
                ("expires_in", json!(999_999)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value.get("expires_in").cloned().unwrap_or_default(),
        json!(604_800)
    );
}

#[tokio::test]
async fn validation_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());

    assert_eq!(
        tool("s3_list_objects")
            .call(args(&[("bucket", json!(""))]), &ctx)
            .await,
        json!({"error": "bucket is required"})
    );
    assert_eq!(
        tool("s3_get_object")
            .call(args(&[("bucket", json!("b"))]), &ctx)
            .await,
        json!({"error": "bucket and key are required"})
    );
    assert_eq!(
        tool("s3_put_object")
            .call(
                args(&[
                    ("bucket", json!("b")),
                    ("key", json!("k")),
                    ("content", json!(""))
                ]),
                &ctx
            )
            .await,
        json!({"error": "content is required"})
    );
    assert_eq!(
        tool("s3_delete_object")
            .call(args(&[("bucket", json!(""))]), &ctx)
            .await,
        json!({"error": "bucket and key are required"})
    );
    assert_eq!(
        tool("s3_copy_object")
            .call(
                args(&[
                    ("source_bucket", json!("s")),
                    ("source_key", json!("k")),
                    ("dest_bucket", json!("")),
                    ("dest_key", json!("d")),
                ]),
                &ctx,
            )
            .await,
        json!({"error": "source_bucket, source_key, dest_bucket, and dest_key are required"})
    );
    assert_eq!(
        tool("s3_get_object_metadata")
            .call(args(&[("bucket", json!("b"))]), &ctx)
            .await,
        json!({"error": "bucket and key are required"})
    );
    assert_eq!(
        tool("s3_generate_presigned_url")
            .call(args(&[("bucket", json!("b"))]), &ctx)
            .await,
        json!({"error": "bucket and key are required"})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_table_matches_upstream() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        "https://s3.amazonaws.com/",
        500,
        "boom",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("s3_list_buckets").call(args(&[]), &ctx).await,
        json!({"error": "HTTP 500: boom"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Head,
        "https://bucket.s3.us-east-1.amazonaws.com/missing",
        404,
        "",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("s3_get_object_metadata")
            .call(
                args(&[("bucket", json!("bucket")), ("key", json!("missing"))]),
                &ctx
            )
            .await,
        json!({"error": "Object not found"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Head,
        "https://bucket.s3.us-east-1.amazonaws.com/forbidden",
        403,
        "",
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("s3_get_object_metadata")
            .call(
                args(&[("bucket", json!("bucket")), ("key", json!("forbidden"))]),
                &ctx
            )
            .await,
        json!({"error": "HTTP 403"})
    );
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_secret() {
    let mock = Arc::new(
        MockHttpClient::new().with_timeout_for(HttpMethod::Get, "https://s3.amazonaws.com/"),
    );
    let ctx = context(mock);
    assert_eq!(
        tool("s3_list_buckets").call(args(&[]), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {SECRET_KEY}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        "https://s3.amazonaws.com/",
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("s3_list_buckets").call(args(&[]), &ctx).await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
