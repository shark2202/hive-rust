//! `hive janitor run|status`.
//!
//! Trace: CLI-06. Parity: `framework/maintenance/cli.py`.
//!
//! `status` is fully ported: it reads the last report written by the janitor.
//! `run` validates its arguments and performs the offline live-server safety
//! refusal exactly like upstream; the retention engine itself is RT-15 and is
//! not ported yet, so a run that would proceed returns an explicit
//! not-implemented error (exit 2) instead of fabricating a clean report
//! (R-021).

use std::path::PathBuf;

use chrono::{Local, TimeZone};
use hive_conf::retention::RetentionConfig;
use hive_home::Home;
use serde_json::Value;

use crate::CliError;
use crate::util::{Output, json_pretty, py_repr, py_str, py_truthy, read_json_object};

const REPORT_FILENAME: &str = "last_janitor_report.json";
const SERVER_MARKER_FILENAME: &str = "server.lock";

fn maintenance_dir(home: &Home) -> PathBuf {
    home.root.join("maintenance")
}

/// Python `_human(n)`.
fn human(n: i64) -> String {
    let mut value = n as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value.abs() < 1024.0 {
            return if unit == "B" {
                format!("{value:.0}{unit}")
            } else {
                format!("{value:.1}{unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1}TB")
}

fn int_field(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

fn float_field(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Python `time.ctime(seconds)` in local time.
fn ctime(seconds: f64) -> String {
    let whole = seconds.trunc() as i64;
    let nanos = ((seconds - seconds.trunc()) * 1e9) as u32;
    Local
        .timestamp_opt(whole, nanos)
        .single()
        .map(|time| time.format("%a %b %e %H:%M:%S %Y").to_string())
        .unwrap_or_else(|| "Thu Jan  1 00:00:00 1970".to_string())
}

fn render_report(report: &serde_json::Map<String, Value>, verbose: bool) -> String {
    let header = if report.get("dry_run").is_some_and(py_truthy) {
        "DRY-RUN (nothing deleted)".to_string()
    } else {
        format!(
            "EXECUTED (mode={})",
            report.get("mode").map(py_str).unwrap_or_default()
        )
    };
    let mut out = format!("janitor report — {header}\n");
    let tiers = report.get("tiers").cloned().unwrap_or(Value::Null);
    out.push_str(&format!(
        "  tiers: {}   started: {}\n",
        py_repr(&tiers),
        ctime(float_field(report.get("started_at")))
    ));

    if let Some(Value::Array(targets)) = report.get("targets") {
        for target in targets {
            let Some(target) = target.as_object() else {
                continue;
            };
            let files = int_field(target.get("files"));
            let bytes_freed = int_field(target.get("bytes_freed"));
            let skipped = int_field(target.get("skipped"));
            let errors = target.get("errors").and_then(Value::as_array);
            let error_count = errors.map(Vec::len).unwrap_or(0);
            if files == 0 && bytes_freed == 0 && skipped == 0 && error_count == 0 {
                continue;
            }
            let mut line = format!(
                "  {:<22} files={:<7} freed={:<10} skipped={}",
                target.get("name").map(py_str).unwrap_or_default(),
                files,
                human(bytes_freed),
                skipped
            );
            if error_count > 0 {
                line.push_str(&format!(" errors={error_count}"));
            }
            out.push_str(&format!("{line}\n"));
        }
    }

    out.push_str(&format!(
        "  TOTAL: {} across {} files\n",
        human(int_field(report.get("total_bytes"))),
        int_field(report.get("total_files"))
    ));
    if let Some(archive) = report.get("archive_path").and_then(Value::as_str)
        && !archive.is_empty()
    {
        out.push_str(&format!("  archive: {archive}\n"));
    }
    if let Some(manifest) = report.get("manifest_path").and_then(Value::as_str)
        && !manifest.is_empty()
    {
        out.push_str(&format!("  manifest: {manifest}\n"));
        if verbose && let Ok(text) = std::fs::read_to_string(manifest) {
            for line in text.lines() {
                let Ok(Value::Object(item)) = serde_json::from_str::<Value>(line) else {
                    break;
                };
                let (Some(outcome), Some(action), Some(path), Some(reason)) = (
                    item.get("outcome").and_then(Value::as_str),
                    item.get("action").and_then(Value::as_str),
                    item.get("path").and_then(Value::as_str),
                    item.get("reason").and_then(Value::as_str),
                ) else {
                    break;
                };
                out.push_str(&format!(
                    "    [{outcome:<9}] {action:<9} {:<10} {path}  ({reason})\n",
                    human(int_field(item.get("bytes")))
                ));
            }
        }
    }
    out
}

/// `hive janitor status`.
pub fn status(home: &Home) -> Result<Output, CliError> {
    let path = maintenance_dir(home).join(REPORT_FILENAME);
    let Some(report) = read_json_object(&path) else {
        return Ok(Output::error_stdout("no janitor run recorded\n", 1));
    };
    Ok(Output::ok(render_report(&report, false)))
}

fn parse_tiers(raw: &str) -> Result<Vec<i64>, String> {
    let mut tiers = Vec::new();
    for token in raw.split(',') {
        if token.trim().is_empty() {
            continue;
        }
        let Ok(value) = token.trim().parse::<i64>() else {
            return Err(format!("invalid --tiers value: {raw:?}\n"));
        };
        tiers.push(value);
    }
    if tiers.iter().any(|tier| !matches!(tier, 1..=3)) {
        return Err(format!("invalid --tiers value: {raw:?} (allowed: 1,2,3)\n"));
    }
    tiers.sort_unstable();
    tiers.dedup();
    Ok(tiers)
}

fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn server_is_up(home: &Home, port: i64) -> bool {
    let marker = read_json_object(&maintenance_dir(home).join(SERVER_MARKER_FILENAME));
    if let Some(marker) = marker {
        let pid = marker.get("pid").and_then(Value::as_i64).unwrap_or(-1);
        if pid != i64::from(std::process::id()) && pid_alive(pid) {
            return true;
        }
    }
    // Any HTTP response (including 401) proves a listener; a connection
    // error means nothing is serving this port.
    crate::util::block_on(async {
        let Ok(client) = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
        else {
            return false;
        };
        client
            .get(format!("http://127.0.0.1:{port}/api/health"))
            .send()
            .await
            .is_ok()
    })
}

/// `hive janitor run [--execute] [--tiers 1,2,3] [--legacy] [--junk]
/// [--no-archive] [--port 8787] [-v]`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    home: &Home,
    execute: bool,
    tiers_raw: &str,
    legacy: bool,
    junk: bool,
    no_archive: bool,
    port: i64,
) -> Result<Output, CliError> {
    let tiers = match parse_tiers(tiers_raw) {
        Ok(tiers) => tiers,
        Err(message) => return Ok(Output::error_stdout(message, 2)),
    };
    let mut config = RetentionConfig::load(home);
    if no_archive {
        config.mode = "delete".to_string();
    }

    let needs_session_safety =
        execute && (tiers.iter().any(|tier| *tier == 2 || *tier == 3) || legacy || junk);
    if needs_session_safety && server_is_up(home, port) {
        let execute_literal = if execute { "true" } else { "false" };
        let tiers_literal = py_repr(&Value::Array(
            tiers.iter().map(|tier| Value::from(*tier)).collect(),
        ));
        return Ok(Output::error_stdout(
            "A live Hive runtime owns this HIVE_HOME (server marker or port probe).\n\
             Tiers 2/3 and --legacy/--junk must run through the server so live sessions\n\
             are protected — POST /api/maintenance/janitor/run on the runtime's port, e.g.:\n\
             curl -X POST http://127.0.0.1:<port>/api/maintenance/janitor/run \
             -H \"Content-Type: application/json\" \
             -d '{\"execute\": "
                .to_string()
                + execute_literal
                + ", \"tiers\": "
                + &tiers_literal
                + "}'\n"
                + "Or stop the desktop app / server and re-run this command.\n",
            1,
        ));
    }

    // The retention engine (RT-15) is not ported in this build. Refuse rather
    // than emit a clean, fabricated report.
    let _ = config;
    Ok(Output::error_stdout(
        "hive janitor run: the retention engine (MAP.md RT-15) is not implemented in this build; \
         nothing was deleted.\n",
        2,
    ))
}

/// Test seam: pretty-print the last report as JSON (used by parity tests).
pub fn report_json(home: &Home) -> Option<String> {
    read_json_object(&maintenance_dir(home).join(REPORT_FILENAME))
        .map(|report| json_pretty(&Value::Object(report)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        (dir, home)
    }

    #[test]
    fn status_without_report_exits_one() {
        let (_dir, home) = home();
        let output = status(&home).unwrap();
        assert_eq!(output.code, 1);
        assert_eq!(output.stdout, "no janitor run recorded\n");
    }

    #[test]
    fn status_renders_recorded_report() {
        let (_dir, home) = home();
        let maintenance = home.root.join("maintenance");
        std::fs::create_dir_all(&maintenance).unwrap();
        std::fs::write(
            maintenance.join(REPORT_FILENAME),
            r#"{
              "started_at": 1767225600.0,
              "dry_run": true,
              "mode": "archive",
              "tiers": [1, 2],
              "total_bytes": 2048,
              "total_files": 2,
              "targets": [
                {"name": "event_logs", "files": 2, "bytes_freed": 2048, "skipped": 1, "errors": []},
                {"name": "empty", "files": 0, "bytes_freed": 0, "skipped": 0, "errors": []}
              ],
              "manifest_path": "",
              "archive_path": "",
              "error": ""
            }"#,
        )
        .unwrap();
        let output = status(&home).unwrap();
        assert_eq!(output.code, 0);
        assert!(
            output
                .stdout
                .contains("janitor report — DRY-RUN (nothing deleted)")
        );
        assert!(output.stdout.contains("tiers: [1, 2]"));
        assert!(output.stdout.contains("event_logs"));
        assert!(output.stdout.contains("freed=2.0KB"));
        assert!(output.stdout.contains("TOTAL: 2.0KB across 2 files"));
        assert!(!output.stdout.contains("empty"));
    }

    #[test]
    fn run_rejects_invalid_tiers_with_exit_two() {
        let (_dir, home) = home();
        let output = run(&home, false, "1,x", false, false, false, 8787).unwrap();
        assert_eq!(output.code, 2);
        assert!(output.stdout.starts_with("invalid --tiers value: \"1,x\""));
    }

    #[test]
    fn run_refuses_when_live_server_owns_home() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let (_dir, home) = home();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            );
        });
        let output = run(&home, true, "1,2,3", false, false, false, i64::from(port)).unwrap();
        handle.join().unwrap();
        assert_eq!(output.code, 1);
        assert!(
            output
                .stdout
                .contains("A live Hive runtime owns this HIVE_HOME")
        );
    }

    #[test]
    fn run_without_engine_is_explicitly_not_implemented() {
        let (_dir, home) = home();
        let output = run(&home, false, "1", false, false, false, 1).unwrap();
        assert_eq!(output.code, 2);
        assert!(output.stdout.contains("RT-15"));
        assert!(output.stdout.contains("nothing was deleted"));
    }
}
