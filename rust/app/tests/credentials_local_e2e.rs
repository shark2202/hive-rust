//! End-to-end: `POST`/`DELETE /api/credentials/local` against a real
//! `hive serve`, then read the same store through `hive-cred`.
//!
//! Trace: REG-137. The processes share a temporary `HIVE_HOME`; all traffic is
//! loopback-only (R-020) and every secret is a test fixture (R-018).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Kill the server on drop so a failed assertion cannot leave it running.
struct Server(Option<Child>);

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn command(program: &str, home: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env("HIVE_HOME", home)
        .env_remove("HIVE_CREDENTIAL_KEY")
        .env_remove("ADEN_API_KEY");
    command
}

/// One HTTP/1.1 request over a fresh loopback connection.
fn http(port: u16, method: &str, path: &str, body: Option<&str>) -> std::io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let body = body.unwrap_or("");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes())?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, response_body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Ok((status, response_body.to_string()))
}

/// Wait for the server marker (which carries the actual port for `--port 0`)
/// and then for `/api/health`.
fn wait_for_server(child: &mut Child, home: &Path) -> Result<u16, String> {
    let marker = home.join("maintenance").join("server.lock");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            return Err(format!("hive serve exited early ({status})"));
        }
        if let Ok(text) = std::fs::read_to_string(&marker)
            && let Ok(value) = serde_json::from_str::<Value>(&text)
            && let Some(port) = value["port"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
            && http(port, "GET", "/api/health", None).is_ok_and(|(status, _)| status == 200)
        {
            return Ok(port);
        }
        if Instant::now() >= deadline {
            return Err("hive serve did not become ready".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn hive_cred(home: &Path, args: &[&str]) -> Output {
    command(env!("CARGO_BIN_EXE_hive-cred"), home)
        .args(args)
        .output()
        .expect("run hive-cred")
}

#[test]
fn local_credential_round_trip_through_serve_and_cli() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let mut child = command(env!("CARGO_BIN_EXE_hive"), &home)
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hive serve");
    let port = match wait_for_server(&mut child, &home) {
        Ok(port) => port,
        Err(error) => {
            let output = child.wait_with_output().expect("collect hive serve output");
            panic!(
                "hive serve failed: {error}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    };
    let _server = Server(Some(child));

    // 1. Save a named local account over HTTP.
    let payload = r#"{"credential_id":"brave_search","account":"work","keys":{"api_key":"e2e-secret","cse_id":"cx-e2e"}}"#;
    let (status, body) = http(port, "POST", "/api/credentials/local", Some(payload)).unwrap();
    assert_eq!(status, 201, "body: {body}");
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["saved"], "brave_search/work");
    assert_eq!(saved["status"], "active");
    assert_eq!(saved["identity"], json!({}));
    assert_eq!(saved["valid"], Value::Null);
    assert_eq!(saved["message"], Value::Null);
    assert!(!body.contains("e2e-secret"));

    // 2. Upstream file layout: sanitized .enc + secret-free index.
    let encrypted = home
        .join("credentials")
        .join("credentials")
        .join("brave_search_work.enc");
    assert!(encrypted.is_file(), "missing {}", encrypted.display());
    let index =
        std::fs::read_to_string(home.join("credentials").join("metadata").join("index.json"))
            .unwrap();
    assert!(index.contains("brave_search/work"));
    assert!(!index.contains("e2e-secret"));

    // 3. `hive-cred inspect` reads the same credential.
    let inspect = hive_cred(&home, &["inspect", "brave_search", "--json"]);
    assert_eq!(
        inspect.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let inspected: Value =
        serde_json::from_str(String::from_utf8_lossy(&inspect.stdout).trim()).unwrap();
    assert_eq!(inspected["ok"], Value::Bool(true));
    assert_eq!(inspected["credential_id"], "brave_search");
    let accounts = inspected["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 1, "body: {inspected}");
    assert_eq!(accounts[0]["provider"], "brave_search");
    assert_eq!(accounts[0]["alias"], "work");
    assert_eq!(accounts[0]["source"], "local");
    assert_eq!(accounts[0]["status"], "active");
    assert!(!inspected.to_string().contains("e2e-secret"));

    // 4. `hive-cred token` decrypts the stored value.
    let token = hive_cred(
        &home,
        &["token", "brave_search", "--account", "work", "--json"],
    );
    assert_eq!(
        token.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&token.stderr)
    );
    let token: Value = serde_json::from_str(String::from_utf8_lossy(&token.stdout).trim()).unwrap();
    assert_eq!(token["value"], "e2e-secret");
    assert_eq!(token["key"], "api_key");

    // 5. Delete; inspect no longer lists the account and token is not found.
    let (status, body) = http(
        port,
        "DELETE",
        "/api/credentials/local/brave_search/work",
        None,
    )
    .unwrap();
    assert_eq!(status, 200, "body: {body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"deleted": true})
    );
    assert!(!encrypted.exists());

    let inspect = hive_cred(&home, &["inspect", "brave_search", "--json"]);
    let inspected: Value =
        serde_json::from_str(String::from_utf8_lossy(&inspect.stdout).trim()).unwrap();
    assert!(inspected["accounts"].as_array().unwrap().is_empty());

    let token = hive_cred(
        &home,
        &["token", "brave_search", "--account", "work", "--json"],
    );
    assert_eq!(token.status.code(), Some(4));
    let token: Value = serde_json::from_str(String::from_utf8_lossy(&token.stdout).trim()).unwrap();
    assert_eq!(token["error"]["code"], "not_found");

    let (status, body) = http(
        port,
        "DELETE",
        "/api/credentials/local/brave_search/work",
        None,
    )
    .unwrap();
    assert_eq!(status, 404);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"error": "Local account 'brave_search/work' not found"})
    );
}
