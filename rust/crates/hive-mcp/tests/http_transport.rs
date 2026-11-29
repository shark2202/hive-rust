//! Native HTTP transport against a loopback fixture server (no public network).

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use hive_mcp::config::{McpServerConfig, McpTransport};
use hive_mcp::{ClientOptions, ConnectionManager, McpCallOutput, McpClient};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn start_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                serve_connection(&mut stream).await;
            });
        }
    });
    (format!("http://{address}"), handle)
}

async fn serve_connection(stream: &mut tokio::net::TcpStream) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    while buffer.len() < header_end + content_length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
    let body = &buffer[header_end..];
    let response = match (method, path) {
        ("GET", "/health") => http_response("200 OK", "text/plain", "ok"),
        ("GET", "/mcp/health") => http_response("200 OK", "text/plain", "ok"),
        ("POST", "/mcp/v1") => {
            let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let payload = match request.get("method").and_then(Value::as_str) {
                Some("tools/list") => json!({
                    "jsonrpc": "2.0",
                    "id": request.get("id").cloned().unwrap_or(Value::Null),
                    "result": {"tools": [
                        {
                            "name": "echo",
                            "description": "Echo over HTTP",
                            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
                        },
                        {
                            "name": "reject",
                            "description": "Always rejects",
                            "inputSchema": {"type": "object"}
                        }
                    ]},
                }),
                Some("tools/call") => {
                    let name = request
                        .get("params")
                        .and_then(|params| params.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if name == "reject" {
                        json!({
                            "jsonrpc": "2.0",
                            "id": request.get("id").cloned().unwrap_or(Value::Null),
                            "error": {"code": -32000, "message": "rejected by fixture"},
                        })
                    } else {
                        let text = request
                            .get("params")
                            .and_then(|params| params.get("arguments"))
                            .and_then(|arguments| arguments.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        json!({
                            "jsonrpc": "2.0",
                            "id": request.get("id").cloned().unwrap_or(Value::Null),
                            "result": {"content": [
                                {"type": "text", "text": format!("http-echo: {text}")}
                            ]},
                        })
                    }
                }
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": request.get("id").cloned().unwrap_or(Value::Null),
                    "error": {"code": -32601, "message": "Method not found"},
                }),
            };
            http_response(
                "200 OK",
                "application/json",
                &serde_json::to_string(&payload).expect("payload"),
            )
        }
        _ => http_response("404 Not Found", "text/plain", "not found"),
    };
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn http_response(status: &str, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn http_config(url: &str) -> McpServerConfig {
    let mut config = McpServerConfig::new("web", McpTransport::Http);
    config.url = Some(url.to_string());
    config.headers = BTreeMap::from([("X-Test".to_string(), "1".to_string())]);
    config
}

fn options() -> ClientOptions {
    ClientOptions {
        connect_timeout: std::time::Duration::from_secs(5),
        call_timeout: std::time::Duration::from_secs(5),
        reconnect_cooldown: std::time::Duration::from_millis(1),
    }
}

#[tokio::test]
async fn http_client_discovers_and_calls_tools() {
    let (url, server) = start_server().await;
    let client = McpClient::new(http_config(&url), options());
    client.connect().await.expect("connect");
    assert!(client.is_connected().await);
    let tools = client.list_tools().await.expect("tools");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "echo");
    assert_eq!(tools[0].server_name, "web");

    let output = client
        .call_tool("echo", json!({"text": "网络"}))
        .await
        .expect("call");
    assert_eq!(output, McpCallOutput::Text("http-echo: 网络".into()));
    assert!(client.health_check().await);

    let error = client.call_tool("reject", json!({})).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("[Server: web] [Transport: http] Tool 'reject' failed:"),
        "unexpected error: {error}"
    );
    assert!(error.to_string().contains("rejected by fixture"));

    let missing = client.call_tool("nope", json!({})).await.unwrap_err();
    assert!(missing.to_string().contains("MCP_TOOL_NOT_FOUND"));
    client.disconnect().await;
    server.abort();
}

#[tokio::test]
async fn http_pool_reuses_and_health_checks() {
    let (url, server) = start_server().await;
    let manager = Arc::new(ConnectionManager::with_options(options()));
    let config = http_config(&url);
    let first = manager.acquire(&config).await.expect("acquire");
    let second = manager.acquire(&config).await.expect("acquire");
    assert!(Arc::ptr_eq(&first, &second));
    assert!(manager.health_check("web").await);
    manager.release("web").await;
    assert_eq!(manager.refcount("web").await, 1);
    manager.release("web").await;
    assert!(!manager.has_connection("web").await);
    manager.cleanup_all().await;
    server.abort();
}

#[tokio::test]
async fn http_connect_rejects_missing_url_and_bad_headers() {
    let mut config = McpServerConfig::new("web", McpTransport::Http);
    let client = McpClient::new(config.clone(), options());
    assert!(
        client
            .connect()
            .await
            .unwrap_err()
            .to_string()
            .contains("url is required")
    );

    config.url = Some("http://127.0.0.1:1".into());
    config.headers.insert("bad header name".into(), "x".into());
    let client = McpClient::new(config, options());
    let error = client.connect().await.unwrap_err();
    assert!(error.to_string().contains("invalid header name"));
}
