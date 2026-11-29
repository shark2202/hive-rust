//! `hive session list|stop`.
//!
//! Trace: CLI-02. Parity: `framework/loader/cli.py` session handlers; reference
//! `go_hive/go-hive/internal/cli/loader.go`. `--cold` reads the on-disk
//! session tree (no server needed); the live form proxies the runtime's
//! `/api/sessions` endpoints.

use hive_home::Home;
use serde_json::Value;

use crate::CliError;
use crate::util::{
    Output, http_delete, http_get, json_pretty, pad_right, parse_json_object, py_repr, py_str,
    py_truthy,
};

/// Upstream's default runtime address.
pub const DEFAULT_SERVER: &str = "http://127.0.0.1:8787";

/// `hive session list [--cold] [--server URL] [--json]`.
pub fn list(home: &Home, cold: bool, server: &str, as_json: bool) -> Result<Output, CliError> {
    let rows: Value = if cold {
        let sessions = hive_session::list_cold_sessions(&home.queens_dir());
        Value::Array(
            sessions
                .into_iter()
                .map(|session| serde_json::to_value(session).unwrap_or(Value::Null))
                .collect(),
        )
    } else {
        let response = match http_get(&format!("{server}/api/sessions")) {
            Ok(response) => response,
            Err(error) => {
                return Ok(Output::error_stdout(
                    format!(
                        "Could not reach server at {server}: {error}\n\
                         Tip: pass --cold to read on-disk sessions, or start 'hive serve' first.\n"
                    ),
                    1,
                ));
            }
        };
        match parse_json_object(&response.body) {
            Ok(data) => data
                .get("sessions")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
            Err(error) => {
                return Ok(Output::error_stdout(
                    format!(
                        "Could not reach server at {server}: {error}\n\
                         Tip: pass --cold to read on-disk sessions, or start 'hive serve' first.\n"
                    ),
                    1,
                ));
            }
        }
    };

    if as_json {
        return Ok(Output::ok(format!("{}\n", json_pretty(&rows))));
    }
    let empty = rows.as_array().is_none_or(|items| items.is_empty());
    if empty {
        return Ok(Output::ok("No sessions.\n"));
    }
    let mut out = format!(
        "{}  {}  {}  WORKER\n",
        pad_right("SESSION", 40),
        pad_right("COLONY", 20),
        pad_right("PHASE", 12)
    );
    out.push_str(&format!("{}\n", "-".repeat(90)));
    for row in rows.as_array().into_iter().flatten() {
        // Python `row.get(key, default)` renders an absent key as the default
        // and a present `None` as "None"; keep both cases.
        let rendered = |key: &str, default: &str| match row.get(key) {
            None => default.to_string(),
            Some(Value::Null) => "None".to_string(),
            Some(value) => py_str(value),
        };
        let colony = {
            let value = row.get("colony_id").cloned().unwrap_or(Value::Null);
            if py_truthy(&value) {
                value
            } else {
                Value::String(String::new())
            }
        };
        let has_worker = if row.get("has_worker").is_some_and(py_truthy) {
            "yes"
        } else {
            "no"
        };
        out.push_str(&format!(
            "{}  {}  {}  {}\n",
            pad_right(&rendered("session_id", "?"), 40),
            pad_right(&py_str(&colony), 20),
            pad_right(&rendered("queen_phase", "?"), 12),
            has_worker
        ));
    }
    Ok(Output::ok(out))
}

/// `hive session stop <session_id> [--server URL]`.
pub fn stop(server: &str, session_id: &str) -> Result<Output, CliError> {
    let response = match http_delete(&format!("{server}/api/sessions/{session_id}")) {
        Ok(response) => response,
        Err(error) => {
            return Ok(Output::error_stdout(
                format!("Could not reach server at {server}: {error}\n"),
                1,
            ));
        }
    };
    let data = match parse_json_object(&response.body) {
        Ok(data) => data,
        Err(error) => {
            return Ok(Output::error_stdout(
                format!("Could not reach server at {server}: {error}\n"),
                1,
            ));
        }
    };
    if data.get("stopped").is_some_and(py_truthy) {
        return Ok(Output::ok(format!("Stopped session {session_id}\n")));
    }
    Ok(Output::error_stdout(
        format!(
            "Failed to stop session: {}\n",
            py_repr(&Value::Object(data))
        ),
        1,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            stream.write_all(response.as_bytes()).unwrap();
        });
        (format!("http://{address}"), handle)
    }

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.queens_dir()).unwrap();
        (dir, home)
    }

    #[test]
    fn cold_list_reads_disk_and_emits_json() {
        let (_dir, home) = home();
        let session_dir = home
            .queens_dir()
            .join("queen_technology")
            .join("sessions")
            .join("session_20260101_000000_abc");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(
            session_dir.join("meta.json"),
            r#"{"agent_name":"queen_technology","created_at":1.0,"title":"Hello"}"#,
        )
        .unwrap();
        let output = list(&home, true, DEFAULT_SERVER, true).unwrap();
        assert_eq!(output.code, 0);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed[0]["session_id"], "session_20260101_000000_abc");
        assert_eq!(parsed[0]["cold"], Value::Bool(true));
        assert_eq!(parsed[0]["live"], Value::Bool(false));
        assert_eq!(parsed[0]["title"], "Hello");
    }

    #[test]
    fn cold_list_empty_prints_no_sessions() {
        let (_dir, home) = home();
        let output = list(&home, true, DEFAULT_SERVER, false).unwrap();
        assert_eq!(output.stdout, "No sessions.\n");
    }

    #[test]
    fn live_list_uses_server_payload() {
        let (server, handle) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n\
             {\"sessions\":[{\"session_id\":\"s1\",\"colony_id\":\"acme\",\"queen_phase\":\"planning\",\"has_worker\":true}]}",
        );
        let (_dir, home) = home();
        let output = list(&home, false, &server, true).unwrap();
        handle.join().unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed[0]["session_id"], "s1");
    }

    #[test]
    fn live_list_unreachable_exits_one() {
        let (_dir, home) = home();
        let output = list(&home, false, "http://127.0.0.1:1", false).unwrap();
        assert_eq!(output.code, 1);
        assert!(
            output
                .stdout
                .starts_with("Could not reach server at http://127.0.0.1:1:")
        );
        assert!(output.stdout.contains("Tip: pass --cold"));
    }

    #[test]
    fn stop_reports_success_and_failure() {
        let (server, handle) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"stopped\": true}",
        );
        let output = stop(&server, "s1").unwrap();
        handle.join().unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, "Stopped session s1\n");

        let (server, handle) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"stopped\":false}",
        );
        let output = stop(&server, "s1").unwrap();
        handle.join().unwrap();
        assert_eq!(output.code, 1);
        assert_eq!(
            output.stdout,
            "Failed to stop session: {'stopped': False}\n"
        );
    }
}
