//! STDIO client behaviour against the fixture MCP server.

mod common;

use std::time::Duration;

use common::{fake_config, last_pid, logging_config, short_call_options};
#[cfg(unix)]
use common::{process_alive, wait_until_gone};
use hive_mcp::{ClientOptions, McpCallOutput, McpClient};
use serde_json::json;

#[tokio::test]
async fn handshake_discovers_every_fixture_tool() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");
    assert!(client.is_connected().await);
    let tools = client.list_tools().await.expect("tools");
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    for expected in [
        "echo",
        "add",
        "boom",
        "image",
        "pdf",
        "slow",
        "exit",
        "empty",
        "structured",
        "nonascii",
        "cwd",
        "emit_ping",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }
    assert_eq!(tools.len(), 12);
    let echo = tools.iter().find(|tool| tool.name == "echo").expect("echo");
    assert_eq!(echo.server_name, "fixture");
    assert_eq!(echo.description, "fixture tool echo");
    assert_eq!(echo.input_schema["properties"]["text"]["type"], "string");
    client.disconnect().await;
}

#[tokio::test]
async fn text_and_non_ascii_results_round_trip() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");
    let output = client
        .call_tool("echo", json!({"text": "héllo 世界 🚀"}))
        .await
        .expect("echo");
    assert_eq!(output, McpCallOutput::Text("echo: héllo 世界 🚀".into()));
    let output = client
        .call_tool("nonascii", json!({}))
        .await
        .expect("nonascii");
    assert_eq!(output, McpCallOutput::Text("héllo 世界 🚀".into()));
    let output = client
        .call_tool("add", json!({"a": 2, "b": 40}))
        .await
        .expect("add");
    assert_eq!(output, McpCallOutput::Text("42".into()));
    client.disconnect().await;
}

#[tokio::test]
async fn command_cwd_and_env_reach_the_child() {
    let dir = tempfile::tempdir().expect("dir");
    let log = dir.path().join("spawn.log");
    let workdir = dir.path().join("work");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let mut config = logging_config("fixture", &[], &log);
    config.cwd = Some(workdir.to_string_lossy().into_owned());
    let client = McpClient::new(config, common::fast_options());
    client.connect().await.expect("connect");
    let output = client.call_tool("cwd", json!({})).await.expect("cwd");
    let reported = match output {
        McpCallOutput::Text(text) => text,
        other => panic!("unexpected cwd output: {other:?}"),
    };
    assert_eq!(
        std::fs::canonicalize(reported).expect("reported path"),
        std::fs::canonicalize(&workdir).expect("workdir")
    );
    // The configured env reached the child: it wrote its pid to the log.
    assert!(last_pid(&log).is_some());
    client.disconnect().await;
}

#[tokio::test]
async fn image_and_pdf_content_become_openai_blocks() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");

    let image = client.call_tool("image", json!({})).await.expect("image");
    match image {
        McpCallOutput::Content { text, images } => {
            assert!(text.is_empty());
            assert_eq!(images[0]["type"], "image_url");
            assert_eq!(
                images[0]["image_url"]["url"],
                "data:image/png;base64,aGVsbG8="
            );
        }
        other => panic!("unexpected image output: {other:?}"),
    }

    let pdf = client.call_tool("pdf", json!({})).await.expect("pdf");
    match pdf {
        McpCallOutput::Content { images, .. } => {
            assert_eq!(images[0]["type"], "file");
            assert_eq!(images[0]["file"]["filename"], "документ.pdf");
            assert_eq!(
                images[0]["file"]["file_data"],
                "data:application/pdf;base64,JVBERi0="
            );
        }
        other => panic!("unexpected pdf output: {other:?}"),
    }
    client.disconnect().await;
}

#[tokio::test]
async fn empty_and_structured_results_are_empty() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");
    assert_eq!(
        client.call_tool("empty", json!({})).await.expect("empty"),
        McpCallOutput::Empty
    );
    assert_eq!(
        client
            .call_tool("structured", json!({}))
            .await
            .expect("structured"),
        McpCallOutput::Empty
    );
    client.disconnect().await;
}

#[tokio::test]
async fn server_is_error_and_unknown_tool_are_errors() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");

    let error = client.call_tool("boom", json!({})).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "[Server: fixture] [Transport: stdio] Tool 'boom' failed: boom failed"
    );

    let missing = client
        .call_tool("no-such-tool", json!({}))
        .await
        .unwrap_err();
    assert!(missing.to_string().contains("MCP_TOOL_NOT_FOUND"));
    assert!(missing.to_string().contains("'no-such-tool'"));
    client.disconnect().await;
}

#[tokio::test]
async fn lsp_content_length_framing_is_adopted() {
    let client = McpClient::new(
        fake_config("lsp", &["--framing", "lsp"]),
        common::fast_options(),
    );
    client.connect().await.expect("connect via LSP framing");
    let output = client
        .call_tool("echo", json!({"text": "framed"}))
        .await
        .expect("echo over LSP");
    assert_eq!(output, McpCallOutput::Text("echo: framed".into()));
    client.disconnect().await;
}

#[tokio::test]
async fn tools_list_follows_next_cursor() {
    let client = McpClient::new(
        fake_config("paged", &["--mode", "paginate"]),
        common::fast_options(),
    );
    client.connect().await.expect("connect");
    let tools = client.list_tools().await.expect("tools");
    assert_eq!(tools.len(), 12);
    client.disconnect().await;
}

#[tokio::test]
async fn no_tools_mode_discovers_an_empty_list() {
    let client = McpClient::new(
        fake_config("empty", &["--mode", "no-tools"]),
        common::fast_options(),
    );
    client.connect().await.expect("connect");
    assert!(client.list_tools().await.expect("tools").is_empty());
    client.disconnect().await;
}

#[tokio::test]
async fn server_initiated_ping_is_answered_mid_call() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");
    let output = client
        .call_tool("emit_ping", json!({}))
        .await
        .expect("emit_ping");
    assert_eq!(output, McpCallOutput::Text("pong-answered".into()));
    client.disconnect().await;
}

#[tokio::test]
async fn call_timeout_abandons_the_call() {
    let log = tempfile::NamedTempFile::new().expect("log");
    let log_path = log.path().to_path_buf();
    let client = McpClient::new(
        logging_config("fixture", &[], &log_path),
        short_call_options(),
    );
    client.connect().await.expect("connect");
    let error = client
        .call_tool("slow", json!({"ms": 5000}))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("exceeded"),
        "unexpected timeout error: {error}"
    );
    // The wedged transport is reclaimed by disconnect; the server dies.
    let pid = last_pid(&log_path).expect("spawned pid");
    client.disconnect().await;
    assert!(wait_until_gone(pid, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn process_death_reconnects_and_retries() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");
    let first_generation = client.generation().await;

    let error = client.call_tool("exit", json!({})).await.unwrap_err();
    assert!(
        error.is_dead_session(),
        "exit should look like a dead session: {error}"
    );
    // The follow-up call reconnects and succeeds.
    let output = client
        .call_tool("echo", json!({"text": "after-death"}))
        .await
        .expect("recovered call");
    assert_eq!(output, McpCallOutput::Text("echo: after-death".into()));
    assert!(client.generation().await > first_generation);
    client.disconnect().await;
}

#[tokio::test]
async fn probe_liveness_reports_a_dead_server() {
    let client = McpClient::new(fake_config("fixture", &[]), common::fast_options());
    client.connect().await.expect("connect");
    assert!(client.probe_liveness(Duration::from_secs(2)).await);
    assert_eq!(client.consecutive_probe_failures(), 0);
    // exit kills the child; the retry spawns a new one and kills it again, so
    // the published session is dead.
    let _ = client.call_tool("exit", json!({})).await;
    assert!(!client.probe_liveness(Duration::from_millis(300)).await);
    assert!(client.consecutive_probe_failures() >= 1);
    client.disconnect().await;
}

#[tokio::test]
async fn failed_reconnect_arms_a_cooldown() {
    let options = ClientOptions {
        connect_timeout: Duration::from_millis(500),
        call_timeout: Duration::from_millis(500),
        reconnect_cooldown: Duration::from_secs(10),
    };
    let client = McpClient::new(fake_config("gone", &["--mode", "exit-early"]), options);
    let first = client.reconnect().await.unwrap_err();
    assert!(first.to_string().contains("Failed to connect"));
    // The failed reconnect armed the cooldown: fail fast, do not stampede.
    let second = client.reconnect().await.unwrap_err();
    assert!(
        second.to_string().contains("cooldown"),
        "unexpected error: {second}"
    );
}

#[tokio::test]
async fn early_exit_fails_connect() {
    let client = McpClient::new(
        fake_config("gone", &["--mode", "exit-early"]),
        common::fast_options(),
    );
    let error = client.connect().await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Failed to connect to MCP server"),
        "unexpected error: {error}"
    );
    assert!(!client.is_connected().await);
}

#[tokio::test]
async fn hung_handshake_fails_within_the_connect_timeout() {
    let options = ClientOptions {
        connect_timeout: Duration::from_millis(250),
        call_timeout: Duration::from_secs(1),
        reconnect_cooldown: Duration::from_millis(1),
    };
    let client = McpClient::new(fake_config("hung", &["--mode", "hang-init"]), options);
    let started = std::time::Instant::now();
    let error = client.connect().await.unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "connect should fail fast"
    );
    assert!(
        error.to_string().to_lowercase().contains("timed out"),
        "unexpected error: {error}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn disconnect_terminates_the_child() {
    let log = tempfile::NamedTempFile::new().expect("log");
    let log_path = log.path().to_path_buf();
    let client = McpClient::new(
        logging_config("fixture", &[], &log_path),
        common::fast_options(),
    );
    client.connect().await.expect("connect");
    let pid = last_pid(&log_path).expect("spawned pid");
    assert!(process_alive(pid));
    client.disconnect().await;
    assert!(wait_until_gone(pid, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn unsupported_transport_fails_loudly() {
    let mut config = fake_config("sse", &[]);
    config.transport = hive_mcp::McpTransport::Sse;
    let client = McpClient::new(config, common::fast_options());
    let error = client.connect().await.unwrap_err();
    assert!(
        error.to_string().contains("Unsupported transport: sse"),
        "unexpected error: {error}"
    );
}
