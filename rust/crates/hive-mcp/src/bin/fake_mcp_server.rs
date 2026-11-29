//! Deterministic stdio MCP server used by `hive-mcp`'s integration tests.
//!
//! This is a test fixture, not runtime code. It speaks newline-delimited or
//! `Content-Length` framed JSON-RPC, supports the handshake, tool discovery
//! (including cursor pagination) and a few canned tools that exercise text,
//! image, PDF, error, timeout, unicode, server-request and process-death
//! paths. It never opens a socket.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::ExitCode;

use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq)]
enum Framing {
    Newline,
    Lsp,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    ExitEarly,
    HangInit,
    NoTools,
    Paginate,
}

struct Server {
    framing: Framing,
    mode: Mode,
    init_delay_ms: u64,
}

fn main() -> ExitCode {
    let mut framing = Framing::Newline;
    let mut mode = Mode::Normal;
    let mut init_delay_ms = 0u64;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--framing" => {
                framing = match args.next().as_deref() {
                    Some("lsp") => Framing::Lsp,
                    _ => Framing::Newline,
                };
            }
            "--mode" => {
                mode = match args.next().as_deref() {
                    Some("exit-early") => Mode::ExitEarly,
                    Some("hang-init") => Mode::HangInit,
                    Some("no-tools") => Mode::NoTools,
                    Some("paginate") => Mode::Paginate,
                    _ => Mode::Normal,
                };
            }
            "--init-delay-ms" => {
                init_delay_ms = args.next().and_then(|raw| raw.parse().ok()).unwrap_or(0);
            }
            _ => {}
        }
    }
    if let Ok(path) = std::env::var("FAKE_MCP_SPAWN_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(file, "{}", std::process::id());
    }

    let server = Server {
        framing,
        mode,
        init_delay_ms,
    };
    match server.mode {
        Mode::ExitEarly => return ExitCode::from(3),
        Mode::HangInit => loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        },
        _ => {}
    }
    server.serve();
    ExitCode::SUCCESS
}

impl Server {
    fn serve(&self) {
        let stdin = std::io::stdin();
        let mut input = BufReader::new(stdin.lock());
        let mut output = std::io::stdout();
        while let Some(message) = read_message(&mut input) {
            let Some(method) = message.get("method").and_then(Value::as_str) else {
                continue;
            };
            let id = message.get("id").cloned();
            if id.is_none() {
                // Notification: nothing to answer.
                continue;
            }
            let id = id.expect("checked");
            match method {
                "initialize" => {
                    if self.init_delay_ms > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(self.init_delay_ms));
                    }
                    let version = message
                        .get("params")
                        .and_then(|params| params.get("protocolVersion"))
                        .and_then(Value::as_str)
                        .unwrap_or("2025-11-25");
                    self.respond(
                        &mut output,
                        &id,
                        json!({
                            "protocolVersion": version,
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "fake-mcp", "version": "0.1.0"},
                        }),
                    );
                }
                "ping" => self.respond(&mut output, &id, json!({})),
                "tools/list" => {
                    if self.mode == Mode::NoTools {
                        self.respond(&mut output, &id, json!({"tools": []}));
                        continue;
                    }
                    let cursor = message
                        .get("params")
                        .and_then(|params| params.get("cursor"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let (tools, next) = if self.mode == Mode::Paginate {
                        let all = tool_list();
                        if cursor.is_empty() {
                            (all[..2].to_vec(), Some("page-2"))
                        } else {
                            (all[2..].to_vec(), None)
                        }
                    } else {
                        (tool_list(), None)
                    };
                    let mut result = Map::new();
                    result.insert("tools".into(), Value::Array(tools));
                    if let Some(next) = next {
                        result.insert("nextCursor".into(), Value::String(next.into()));
                    }
                    self.respond(&mut output, &id, Value::Object(result));
                }
                "tools/call" => self.call_tool(&mut input, &mut output, &id, &message),
                other => self.respond_error(
                    &mut output,
                    &id,
                    -32601,
                    &format!("Method not found: {other}"),
                ),
            }
        }
    }

    fn call_tool(
        &self,
        input: &mut BufReader<std::io::StdinLock<'_>>,
        output: &mut std::io::Stdout,
        id: &Value,
        message: &Value,
    ) {
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        match name.as_str() {
            "echo" => {
                let text = arguments
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                self.text(output, id, &format!("echo: {text}"));
            }
            "add" => {
                let a = arguments.get("a").and_then(Value::as_i64).unwrap_or(0);
                let b = arguments.get("b").and_then(Value::as_i64).unwrap_or(0);
                self.text(output, id, &(a + b).to_string());
            }
            "boom" => self.respond(
                output,
                id,
                json!({
                    "content": [{"type": "text", "text": "boom failed"}],
                    "isError": true,
                }),
            ),
            "image" => self.respond(
                output,
                id,
                json!({
                    "content": [{
                        "type": "image",
                        "data": "aGVsbG8=",
                        "mimeType": "image/png",
                    }],
                }),
            ),
            "pdf" => self.respond(
                output,
                id,
                json!({
                    "content": [{
                        "type": "image",
                        "data": "JVBERi0=",
                        "mimeType": "application/pdf",
                        "_meta": {"filename": "документ.pdf"},
                    }],
                }),
            ),
            "slow" => {
                let millis = arguments.get("ms").and_then(Value::as_u64).unwrap_or(0);
                std::thread::sleep(std::time::Duration::from_millis(millis));
                self.text(output, id, &format!("slept {millis}"));
            }
            "exit" => std::process::exit(3),
            "empty" => self.respond(output, id, json!({"content": []})),
            "structured" => self.respond(
                output,
                id,
                json!({"content": [], "structuredContent": {"ok": true}}),
            ),
            "nonascii" => self.text(output, id, "héllo 世界 🚀"),
            "cwd" => {
                let directory = std::env::current_dir()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                self.text(output, id, &directory);
            }
            "emit_ping" => {
                // Server-initiated request: the client must answer it while
                // waiting for this call's result.
                let ping = json!({"jsonrpc": "2.0", "id": 777, "method": "ping"});
                write_message(output, self.framing, &ping);
                while let Some(reply) = read_message(input) {
                    if reply.get("id").and_then(Value::as_i64) == Some(777)
                        && reply.get("method").is_none()
                    {
                        break;
                    }
                }
                self.text(output, id, "pong-answered");
            }
            other => self.respond_error(output, id, -32602, &format!("Unknown tool: {other}")),
        }
    }

    fn text(&self, output: &mut std::io::Stdout, id: &Value, text: &str) {
        self.respond(
            output,
            id,
            json!({"content": [{"type": "text", "text": text}]}),
        );
    }

    fn respond(&self, output: &mut std::io::Stdout, id: &Value, result: Value) {
        let message = json!({"jsonrpc": "2.0", "id": id, "result": result});
        write_message(output, self.framing, &message);
    }

    fn respond_error(&self, output: &mut std::io::Stdout, id: &Value, code: i64, message: &str) {
        let error = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message},
        });
        write_message(output, self.framing, &error);
    }
}

fn tool_list() -> Vec<Value> {
    let mut tools = Vec::new();
    let mut schema = |name: &str, properties: Value| {
        tools.push(json!({
            "name": name,
            "description": format!("fixture tool {name}"),
            "inputSchema": {"type": "object", "properties": properties},
        }));
    };
    schema("echo", json!({"text": {"type": "string"}}));
    schema(
        "add",
        json!({"a": {"type": "integer"}, "b": {"type": "integer"}}),
    );
    schema("boom", json!({}));
    schema("image", json!({}));
    schema("pdf", json!({}));
    schema("slow", json!({"ms": {"type": "integer"}}));
    schema("exit", json!({}));
    schema("empty", json!({}));
    schema("structured", json!({}));
    schema("nonascii", json!({}));
    schema("cwd", json!({}));
    schema("emit_ping", json!({}));
    tools
}

fn read_message(input: &mut BufReader<std::io::StdinLock<'_>>) -> Option<Value> {
    loop {
        let mut line = String::new();
        let read = input.read_line(&mut line).ok()?;
        if read == 0 {
            return None;
        }
        let trimmed = line.trim_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        if let Some(length) = content_length(trimmed) {
            let mut header = String::new();
            loop {
                header.clear();
                input.read_line(&mut header).ok()?;
                if header.trim().is_empty() {
                    break;
                }
            }
            let mut payload = vec![0u8; length];
            input.read_exact(&mut payload).ok()?;
            return serde_json::from_slice(&payload).ok();
        }
        return serde_json::from_str(trimmed).ok();
    }
}

fn content_length(line: &str) -> Option<usize> {
    let (name, value) = line.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("content-length") {
        return None;
    }
    value.trim().parse().ok()
}

fn write_message(output: &mut std::io::Stdout, framing: Framing, message: &Value) {
    let body = serde_json::to_vec(message).unwrap_or_default();
    match framing {
        Framing::Newline => {
            let _ = output.write_all(&body);
            let _ = output.write_all(b"\n");
        }
        Framing::Lsp => {
            let _ = output.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
            let _ = output.write_all(&body);
        }
    }
    let _ = output.flush();
}
