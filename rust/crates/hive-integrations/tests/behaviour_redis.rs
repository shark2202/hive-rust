//! Behaviour parity for the Redis module (TOOL-04).
//!
//! Tests run a local fake RESP2 server on `127.0.0.1:0` and assert the exact
//! command frames, so no test touches the public network (R-020). Each action
//! has a success case asserting the complete JSON and wire command, and an
//! error path (credential guard, argument guards, RESP error replies,
//! connection failures, the 10 s socket timeout and unsupported schemes).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::MockHttpClient;
use hive_integrations::tools::redis::{self, TIMEOUT};

fn tool(name: &str) -> RegisteredTool {
    redis::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(url: &str) -> ToolContext {
    ToolContext::new(
        Arc::new(MockHttpClient::new()),
        Arc::new(EnvCredentials::for_testing(&[("redis", url)])),
    )
}

fn no_url_context() -> ToolContext {
    ToolContext::new(
        Arc::new(MockHttpClient::new()),
        Arc::new(EnvCredentials::for_testing(&[("redis", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn bulk(text: &str) -> Vec<u8> {
    format!("${}\r\n{}\r\n", text.len(), text).into_bytes()
}

fn array_bulk(items: &[&str]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", items.len());
    for item in items {
        out.push_str(&format!("${}\r\n{}\r\n", item.len(), item));
    }
    out.into_bytes()
}

fn scan_reply(cursor: &str, keys: &[&str]) -> Vec<u8> {
    let mut out = "*2\r\n".to_string();
    out.push_str(&String::from_utf8_lossy(&bulk(cursor)));
    out.push_str(&String::from_utf8_lossy(&array_bulk(keys)));
    out.into_bytes()
}

async fn read_line(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        socket.read_exact(&mut byte).await.unwrap();
        match byte[0] {
            b'\n' => break,
            b'\r' => {}
            value => bytes.push(value),
        }
    }
    String::from_utf8(bytes).unwrap()
}

async fn read_command(socket: &mut TcpStream) -> Vec<String> {
    let line = read_line(socket).await;
    let count: usize = line
        .strip_prefix('*')
        .unwrap_or_else(|| panic!("expected RESP array, got {line}"))
        .parse()
        .unwrap();
    let mut items = Vec::new();
    for _ in 0..count {
        let line = read_line(socket).await;
        let length: usize = line
            .strip_prefix('$')
            .unwrap_or_else(|| panic!("expected RESP bulk, got {line}"))
            .parse()
            .unwrap();
        let mut data = vec![0u8; length];
        socket.read_exact(&mut data).await.unwrap();
        let mut terminator = [0u8; 2];
        socket.read_exact(&mut terminator).await.unwrap();
        assert_eq!(&terminator, b"\r\n");
        items.push(String::from_utf8(data).unwrap());
    }
    items
}

/// Start a fake Redis that accepts one connection, verifies each command and
/// writes the paired reply. Await the handle at the end of the test.
async fn serve(
    expect: Vec<Vec<&str>>,
    replies: Vec<Vec<u8>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let expected: Vec<Vec<String>> = expect
        .iter()
        .map(|command| command.iter().map(|part| (*part).to_string()).collect())
        .collect();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        for (command, reply) in expected.iter().zip(replies) {
            let received = read_command(&mut socket).await;
            assert_eq!(&received, command);
            socket.write_all(&reply).await.unwrap();
            socket.flush().await.unwrap();
        }
    });
    (format!("redis://{address}/0"), handle)
}

#[test]
fn every_action_requires_a_url() {
    for registered in redis::tools() {
        let ctx = no_url_context();
        let value = futures::executor::block_on(registered.call(Map::new(), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "REDIS_URL not set",
                "help": "Set REDIS_URL (e.g. redis://localhost:6379 or redis://:password@host:6379/0)",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn get_success_returns_value_and_null() {
    let (url, handle) = serve(vec![vec!["GET", "k"]], vec![bulk("v")]).await;
    let value = tool("redis_get")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"key": "k", "value": "v"}));
    handle.await.unwrap();

    let (url, handle) = serve(vec![vec!["GET", "k"]], vec![b"$-1\r\n".to_vec()]).await;
    let value = tool("redis_get")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"key": "k", "value": null}));
    handle.await.unwrap();
}

#[tokio::test]
async fn set_success_uses_set_and_setex() {
    let (url, handle) = serve(vec![vec!["SET", "k", "v"]], vec![b"+OK\r\n".to_vec()]).await;
    let value = tool("redis_set")
        .call(
            args(&[("key", json!("k")), ("value", json!("v"))]),
            &context(&url),
        )
        .await;
    assert_eq!(value, json!({"status": "ok", "key": "k"}));
    handle.await.unwrap();

    let (url, handle) = serve(
        vec![vec!["SETEX", "k", "60", "v"]],
        vec![b"+OK\r\n".to_vec()],
    )
    .await;
    let value = tool("redis_set")
        .call(
            args(&[
                ("key", json!("k")),
                ("value", json!("v")),
                ("ttl", json!(60)),
            ]),
            &context(&url),
        )
        .await;
    assert_eq!(value, json!({"status": "ok", "key": "k"}));
    handle.await.unwrap();
}

#[tokio::test]
async fn delete_success_splits_keys() {
    let (url, handle) = serve(vec![vec!["DEL", "a", "b"]], vec![b":2\r\n".to_vec()]).await;
    let value = tool("redis_delete")
        .call(args(&[("keys", json!("a, b"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"deleted": 2}));
    handle.await.unwrap();
}

#[tokio::test]
async fn keys_success_pages_with_scan_and_truncates() {
    let (url, handle) = serve(
        vec![
            vec!["SCAN", "0", "MATCH", "p*", "COUNT", "2"],
            vec!["SCAN", "5", "MATCH", "p*", "COUNT", "2"],
        ],
        vec![scan_reply("5", &["a"]), scan_reply("0", &["b", "c"])],
    )
    .await;
    let value = tool("redis_keys")
        .call(
            args(&[("pattern", json!("p*")), ("count", json!(2))]),
            &context(&url),
        )
        .await;
    assert_eq!(value, json!({"pattern": "p*", "keys": ["a", "b"]}));
    handle.await.unwrap();
}

#[tokio::test]
async fn hset_success_reports_creation() {
    let (url, handle) = serve(vec![vec!["HSET", "k", "f", "v"]], vec![b":1\r\n".to_vec()]).await;
    let value = tool("redis_hset")
        .call(
            args(&[
                ("key", json!("k")),
                ("field", json!("f")),
                ("value", json!("v")),
            ]),
            &context(&url),
        )
        .await;
    assert_eq!(
        value,
        json!({"status": "ok", "key": "k", "field": "f", "created": true})
    );
    handle.await.unwrap();
}

#[tokio::test]
async fn hgetall_success_builds_ordered_map() {
    let (url, handle) = serve(
        vec![vec!["HGETALL", "k"]],
        vec![array_bulk(&["f1", "v1", "f2", "v2"])],
    )
    .await;
    let value = tool("redis_hgetall")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"key": "k", "data": {"f1": "v1", "f2": "v2"}}));
    handle.await.unwrap();
}

#[tokio::test]
async fn lpush_success_splits_values() {
    let (url, handle) = serve(vec![vec!["LPUSH", "k", "a", "b"]], vec![b":2\r\n".to_vec()]).await;
    let value = tool("redis_lpush")
        .call(
            args(&[("key", json!("k")), ("values", json!("a, b, "))]),
            &context(&url),
        )
        .await;
    assert_eq!(value, json!({"key": "k", "length": 2}));
    handle.await.unwrap();
}

#[tokio::test]
async fn lrange_success_returns_items() {
    let (url, handle) = serve(
        vec![vec!["LRANGE", "k", "0", "-1"]],
        vec![array_bulk(&["a", "b"])],
    )
    .await;
    let value = tool("redis_lrange")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"key": "k", "items": ["a", "b"]}));
    handle.await.unwrap();
}

#[tokio::test]
async fn publish_success_returns_receivers() {
    let (url, handle) = serve(vec![vec!["PUBLISH", "ch", "msg"]], vec![b":3\r\n".to_vec()]).await;
    let value = tool("redis_publish")
        .call(
            args(&[("channel", json!("ch")), ("message", json!("msg"))]),
            &context(&url),
        )
        .await;
    assert_eq!(value, json!({"channel": "ch", "receivers": 3}));
    handle.await.unwrap();
}

#[tokio::test]
async fn info_success_parses_redis_py_values() {
    let info = "# Server\r\n\
                redis_version:7.2.0\r\n\
                connected_clients:2\r\n\
                used_memory_human:1.50M\r\n\
                total_connections_received:10\r\n\
                uptime_in_seconds:100\r\n\
                db0:keys=1,expires=0,avg_ttl=0\r\n";
    let (url, handle) = serve(vec![vec!["INFO"]], vec![bulk(info)]).await;
    let value = tool("redis_info").call(args(&[]), &context(&url)).await;
    assert_eq!(
        value,
        json!({
            "redis_version": "7.2.0",
            "connected_clients": 2,
            "used_memory_human": "1.50M",
            "total_connections_received": 10,
            "uptime_in_seconds": 100,
            "db0": {"keys": 1, "expires": 0, "avg_ttl": 0},
        })
    );
    handle.await.unwrap();
}

#[tokio::test]
async fn ttl_success_returns_upstream_sentinels() {
    let (url, handle) = serve(vec![vec!["TTL", "k"]], vec![b":-1\r\n".to_vec()]).await;
    let value = tool("redis_ttl")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"key": "k", "ttl": -1}));
    handle.await.unwrap();
}

#[tokio::test]
async fn auth_and_select_are_sent_from_the_url() {
    let (url, handle) = serve(
        vec![
            vec!["AUTH", "secret"],
            vec!["SELECT", "2"],
            vec!["GET", "k"],
        ],
        vec![b"+OK\r\n".to_vec(), b"+OK\r\n".to_vec(), bulk("v")],
    )
    .await;
    let url = url
        .replace("redis://", "redis://:secret@")
        .replace("/0", "/2");
    let value = tool("redis_get")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(value, json!({"key": "k", "value": "v"}));
    handle.await.unwrap();
}

#[tokio::test]
async fn validation_errors_make_no_connection() {
    let ctx = context("redis://127.0.0.1:1/0");

    assert_eq!(
        tool("redis_get")
            .call(args(&[("key", json!(""))]), &ctx)
            .await,
        json!({"error": "key is required"})
    );
    assert_eq!(
        tool("redis_set")
            .call(args(&[("key", json!("")), ("value", json!("v"))]), &ctx)
            .await,
        json!({"error": "key is required"})
    );
    assert_eq!(
        tool("redis_delete")
            .call(args(&[("keys", json!(""))]), &ctx)
            .await,
        json!({"error": "keys is required"})
    );
    assert_eq!(
        tool("redis_hset")
            .call(
                args(&[
                    ("key", json!("k")),
                    ("field", json!("")),
                    ("value", json!("v"))
                ]),
                &ctx,
            )
            .await,
        json!({"error": "key and field are required"})
    );
    assert_eq!(
        tool("redis_hgetall")
            .call(args(&[("key", json!(""))]), &ctx)
            .await,
        json!({"error": "key is required"})
    );
    assert_eq!(
        tool("redis_lpush")
            .call(args(&[("key", json!("k")), ("values", json!(""))]), &ctx)
            .await,
        json!({"error": "key and values are required"})
    );
    assert_eq!(
        tool("redis_lrange")
            .call(args(&[("key", json!(""))]), &ctx)
            .await,
        json!({"error": "key is required"})
    );
    assert_eq!(
        tool("redis_publish")
            .call(
                args(&[("channel", json!("ch")), ("message", json!(""))]),
                &ctx,
            )
            .await,
        json!({"error": "channel and message are required"})
    );
    assert_eq!(
        tool("redis_ttl")
            .call(args(&[("key", json!(""))]), &ctx)
            .await,
        json!({"error": "key is required"})
    );
}

#[tokio::test]
async fn resp_error_replies_are_wrapped() {
    let (url, handle) = serve(
        vec![vec!["GET", "k"]],
        vec![b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n".to_vec()],
    )
    .await;
    let value = tool("redis_get")
        .call(args(&[("key", json!("k"))]), &context(&url))
        .await;
    assert_eq!(
        value,
        json!({
            "error": "Redis GET failed: WRONGTYPE Operation against a key holding the wrong kind of value",
        })
    );
    handle.await.unwrap();

    let (url, handle) = serve(
        vec![vec!["INFO"]],
        vec![b"-ERR INFO is not allowed\r\n".to_vec()],
    )
    .await;
    let value = tool("redis_info").call(args(&[]), &context(&url)).await;
    assert_eq!(
        value,
        json!({"error": "Redis INFO failed: ERR INFO is not allowed"})
    );
    handle.await.unwrap();
}

#[tokio::test]
async fn connection_failures_are_wrapped() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let value = tool("redis_get")
        .call(
            args(&[("key", json!("k"))]),
            &context(&format!("redis://{address}/0")),
        )
        .await;
    let message = value["error"].as_str().expect("error text");
    assert!(
        message.starts_with("Redis GET failed: "),
        "unexpected message: {message}"
    );
}

#[tokio::test]
async fn unsupported_schemes_are_wrapped() {
    let value = tool("redis_get")
        .call(
            args(&[("key", json!("k"))]),
            &context("rediss://localhost:6379/0"),
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Redis GET failed: rediss:// (TLS) is not supported"})
    );
}

#[tokio::test]
async fn socket_timeout_is_ten_seconds() {
    assert_eq!(TIMEOUT, Duration::from_secs(10));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(socket);
    });
    let started = Instant::now();
    let value = tool("redis_get")
        .call(
            args(&[("key", json!("k"))]),
            &context(&format!("redis://{address}/0")),
        )
        .await;
    assert!(
        started.elapsed() >= Duration::from_secs(9),
        "returned before the socket timeout: {:?}",
        started.elapsed()
    );
    assert_eq!(value, json!({"error": "Redis GET failed: timed out"}));
    handle.abort();
}
