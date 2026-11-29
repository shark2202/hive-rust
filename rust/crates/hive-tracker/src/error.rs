//! The tracker CLI error taxonomy and dispatch harness.
//!
//! Trace: DATA-05. Parity: `framework/trackerdb/errors.py`. Exit codes are a
//! stable agent contract: agents invoke the CLI through `terminal_exec`, always
//! pass `--json`, and branch on the exit status.

use std::io::{self, Write};

use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;

/// Success.
pub const EXIT_OK: i32 = 0;
/// SQLite error, or any unclassified domain failure.
pub const EXIT_DOMAIN: i32 = 1;
/// No colony context — not running inside a colony.
pub const EXIT_NO_COLONY: i32 = 2;
/// Worker attempted a queen-only command.
pub const EXIT_PERMISSION: i32 = 3;
/// Table / column does not exist.
pub const EXIT_NOT_FOUND: i32 = 4;
/// Table exists but is not whitelisted for worker writes.
pub const EXIT_NOT_REGISTERED: i32 = 5;
/// Bad args, malformed JSON/CSV.
pub const EXIT_VALIDATION: i32 = 6;
/// SQL rejected by the tracker denylist.
pub const EXIT_DENIED: i32 = 7;
/// Some rows written, some rejected — inspect `failed`.
pub const EXIT_PARTIAL: i32 = 9;
/// Another writer holds the DB — retry.
pub const EXIT_BUSY: i32 = 10;

/// A classified CLI failure carrying its exit code and JSON error body.
#[derive(Clone, Debug, Error)]
#[error("{message}")]
pub struct TrackerError {
    /// Stable machine-readable code (`validation`, `not_found`, ...).
    pub code: String,
    /// Human-readable message (kept byte-identical to upstream).
    pub message: String,
    /// Stable process exit code.
    pub exit_code: i32,
    /// Extra envelope keys.
    pub details: Map<String, Value>,
}

impl TrackerError {
    /// Build a classified failure.
    pub fn new(code: impl Into<String>, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            details: Map::new(),
        }
    }

    /// Add one envelope key.
    pub fn with_detail(mut self, key: impl Into<String>, value: Value) -> Self {
        self.details.insert(key.into(), value);
        self
    }

    /// The `{"ok": false, "error": {...}}` body.
    pub fn envelope(&self) -> Value {
        let mut body = Map::new();
        body.insert("code".to_string(), Value::String(self.code.clone()));
        body.insert("message".to_string(), Value::String(self.message.clone()));
        for (key, value) in &self.details {
            body.insert(key.clone(), value.clone());
        }
        let mut envelope = Map::new();
        envelope.insert("ok".to_string(), Value::Bool(false));
        envelope.insert("error".to_string(), Value::Object(body));
        Value::Object(envelope)
    }
}

/// `validation`.
pub fn validation(message: impl Into<String>) -> TrackerError {
    TrackerError::new("validation", message, EXIT_VALIDATION)
}

/// `not_found`.
pub fn not_found(message: impl Into<String>) -> TrackerError {
    TrackerError::new("not_found", message, EXIT_NOT_FOUND)
}

/// `not_registered` (keeps Python's `repr(table)` in the message).
pub fn not_registered(table: &str) -> TrackerError {
    let message = format!(
        "table {} is not registered for worker writes. The queen must run \
         `hive-tracker register {table} --write-columns ... --key-columns ...` first.",
        crate::pyjson::repr_string(table)
    );
    TrackerError::new("not_registered", message, EXIT_NOT_REGISTERED)
        .with_detail("table", Value::String(table.to_string()))
}

/// `permission_denied`.
pub fn permission(message: impl Into<String>) -> TrackerError {
    TrackerError::new("permission_denied", message, EXIT_PERMISSION)
}

/// `denied` (the SQL denylist).
pub fn denied(message: impl Into<String>) -> TrackerError {
    TrackerError::new("denied", message, EXIT_DENIED)
}

/// `domain_error`.
pub fn domain(message: impl Into<String>) -> TrackerError {
    TrackerError::new("domain_error", message, EXIT_DOMAIN)
}

/// `busy` — another process holds the write lock; retry the same command.
pub fn busy(message: impl Into<String>) -> TrackerError {
    TrackerError::new("busy", message, EXIT_BUSY)
}

/// Classify a raw SQLite failure. Lock/busy text becomes `busy`; everything
/// else is a `domain_error`.
pub fn from_sqlite(error: &dyn std::error::Error, what: &str) -> TrackerError {
    let text = error.to_string();
    let lower = text.to_lowercase();
    if lower.contains("locked") || lower.contains("busy") {
        return busy(format!(
            "{what}: {text}. Another worker or the queen is writing to this tracker right now — \
             wait a moment and re-run the same command."
        ));
    }
    domain(format!("{what}: {text}"))
}

/// `no_colony` — the process cannot tell which colony it belongs to.
pub fn no_colony() -> TrackerError {
    TrackerError::new(
        "no_colony",
        "no colony context — the tracker only exists inside a colony. The queen \
         reaches colony mode by calling suggest_colony and waiting for the user to \
         confirm the Create Colony popup; workers inherit it automatically. \
         (Debug: pass --colony <name>.)",
        EXIT_NO_COLONY,
    )
}

/// Invoke a command, print its result, and translate failures to exit codes.
///
/// `as_json` writes the pretty JSON envelope/result (Python `indent=2` plus a
/// trailing newline from `print`); otherwise `render` prints to `stdout` and a
/// classified failure writes `error: <message>` to `stderr`.
pub fn run<T: Serialize>(
    func: impl FnOnce() -> Result<T, TrackerError>,
    as_json: bool,
    render: impl FnOnce(&T, &mut dyn Write),
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    match func() {
        Ok(result) => {
            if as_json {
                match serde_json::to_value(&result) {
                    Ok(value) => {
                        let _ = writeln!(stdout, "{}", crate::pyjson::pretty(&value));
                    }
                    Err(error) => {
                        // Python's `json.dumps(default=str)` only rescues known
                        // scalar types; a broken serializer is a bug, and the
                        // harness must not launder it into a success.
                        write_crash(stderr, "TypeError", &error.to_string());
                        return EXIT_DOMAIN;
                    }
                }
            } else {
                render(&result, stdout);
            }
            EXIT_OK
        }
        Err(error) => {
            if as_json {
                let _ = writeln!(stdout, "{}", crate::pyjson::pretty(&error.envelope()));
            } else {
                let _ = writeln!(stderr, "error: {}", error.message);
            }
            error.exit_code
        }
    }
}

/// Render an unclassified failure the way Python's uncaught path does: a
/// traceback header, then `<type>: <message>`, with empty stdout.
///
/// Parity-exempt: Python/Go print interpreter/goroutine frames; Rust has no
/// portable frame walk here, so only the stable header and tail are emitted
/// (the observable contract is "no JSON envelope, exit 1, traceback on
/// stderr").
pub fn write_crash(stderr: &mut dyn Write, type_name: &str, message: &str) {
    let _ = writeln!(stderr, "Traceback (most recent call last):");
    let _ = writeln!(stderr, "{type_name}: {message}");
}

/// Write a JSON document plus a newline (the CLI's `print(json.dumps(...))`).
pub fn write_json_line(stdout: &mut dyn Write, value: &Value) -> io::Result<()> {
    writeln!(stdout, "{}", crate::pyjson::pretty(value))
}

#[cfg(test)]
mod tests {
    // Tests drive the generic harness with the concrete classified error type,
    // which is intentionally rich (code/message/exit/details).
    #![allow(clippy::result_large_err)]

    use super::*;

    // Parity: framework/trackerdb/errors.py::TrackerError.envelope
    #[test]
    fn envelope_carries_code_message_and_details() {
        let error = not_registered("leads");
        let envelope = error.envelope();
        assert_eq!(envelope["ok"], Value::Bool(false));
        assert_eq!(
            envelope["error"]["code"],
            Value::String("not_registered".into())
        );
        assert_eq!(envelope["error"]["table"], Value::String("leads".into()));
        assert!(
            envelope["error"]["message"]
                .as_str()
                .is_some_and(|text| text.contains("'leads' is not registered"))
        );
        assert_eq!(error.exit_code, EXIT_NOT_REGISTERED);
    }

    // Parity: framework/trackerdb/errors.py::from_sqlite
    #[test]
    fn sqlite_locked_text_becomes_busy() {
        let error = std::io::Error::other("database table is locked");
        let classified = from_sqlite(&error, "upsert");
        assert_eq!(classified.code, "busy");
        assert_eq!(classified.exit_code, EXIT_BUSY);
        assert!(classified.message.contains("re-run the same command"));
    }

    // Parity: framework/trackerdb/errors.py::from_sqlite
    #[test]
    fn sqlite_other_text_becomes_domain() {
        let error = std::io::Error::other("no such table: nope");
        let classified = from_sqlite(&error, "query");
        assert_eq!(classified.code, "domain_error");
        assert_eq!(classified.exit_code, EXIT_DOMAIN);
        assert_eq!(classified.message, "query: no such table: nope");
    }

    // Parity: framework/trackerdb/errors.py::run
    #[test]
    fn classified_json_run_writes_envelope_and_exit_code() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run(
            || -> Result<Value, TrackerError> { Err(validation("bad args")) },
            true,
            |_, _| {},
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, EXIT_VALIDATION);
        let text = String::from_utf8_lossy(&stdout);
        assert!(text.contains("\"code\": \"validation\""), "{text}");
        assert!(stderr.is_empty());
    }

    // Parity: framework/trackerdb/errors.py::run
    #[test]
    fn classified_plain_run_writes_error_line_and_exit_code() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run(
            || -> Result<Value, TrackerError> { Err(denied("forbidden statement: ATTACH")) },
            false,
            |_, _| {},
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, EXIT_DENIED);
        assert!(stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&stderr),
            "error: forbidden statement: ATTACH\n"
        );
    }

    // Parity: framework/trackerdb/errors.py::run
    #[test]
    fn successful_plain_run_uses_renderer() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run(
            || Ok(Value::String("rows".into())),
            false,
            |value, out| {
                let _ = writeln!(out, "rendered {value}");
            },
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, EXIT_OK);
        assert_eq!(String::from_utf8_lossy(&stdout), "rendered \"rows\"\n");
    }

    // Parity-exempt: uncaught path shape (no upstream unit test).
    #[test]
    fn crash_has_traceback_header_and_no_stdout() {
        let mut stderr = Vec::new();
        write_crash(&mut stderr, "OSError", "mkdir /tmp/x: not a directory");
        let text = String::from_utf8_lossy(&stderr);
        assert!(text.starts_with("Traceback (most recent call last):\n"));
        assert!(text.ends_with("OSError: mkdir /tmp/x: not a directory\n"));
    }
}
