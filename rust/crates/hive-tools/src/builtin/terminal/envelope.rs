//! The `terminal_exec` result envelope, semantic exit classification and the
//! advisory destructive-command warning.
//!
//! Trace: RT-07. Parity: `tools/src/terminal_tools/common/truncation.py::
//! build_exec_envelope` / `_err_envelope`,
//! `common/semantic_exit.py::classify`,
//! `common/destructive_warning.py`, via
//! `go_hive/internal/tools/builtin/{terminal_exec_envelope,terminal_semantics}.go`.
//!
//! Field order, null-vs-value semantics and the truncation counters are part of
//! the model-visible contract.

use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use super::BuiltinResult;

/// A completed (or pre-spawn failed) `terminal_exec` result.
///
/// `error` is present only on pre-spawn failures; `shell_kind` is `bash` for a
/// launched command.
#[derive(Clone, Debug, Serialize)]
pub struct ExecEnvelope {
    /// Exit status, negative when the child was killed by a signal.
    pub exit_code: Option<i64>,
    /// Captured stdout (capped).
    pub stdout: String,
    /// Captured stderr (capped).
    pub stderr: String,
    /// Bytes dropped from the end of stdout.
    pub stdout_truncated_bytes: usize,
    /// Bytes dropped from the end of stderr.
    pub stderr_truncated_bytes: usize,
    /// Wall-clock runtime in milliseconds.
    pub runtime_ms: u64,
    /// Child pid while it was running.
    pub pid: Option<u32>,
    /// Spillover handle (not produced by this build; always null).
    pub output_handle: Option<String>,
    /// Whether the deadline expired.
    pub timed_out: bool,
    /// `ok` / `error` / `signal`.
    pub semantic_status: String,
    /// Explanation when the status needs one.
    pub semantic_message: Option<String>,
    /// Advisory warning for a destructive command.
    pub warning: Option<String>,
    /// Whether the call was promoted to a background job (always false here).
    pub auto_backgrounded: bool,
    /// Background job id (always null here).
    pub job_id: Option<String>,
    /// Whether the command was auto-routed through the shell (always false:
    /// this build always uses `bash -lc`).
    pub auto_shell: bool,
    /// `bash` for a launched command, null before spawn.
    pub shell_kind: Option<String>,
    /// Pre-spawn failure message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ExecEnvelope {
    /// A pre-spawn failure: the upstream tool returns this dict as a normal
    /// result (the loop does not prefix "ERROR: ").
    pub fn error(message: &str) -> BuiltinResult {
        let envelope = Self {
            exit_code: None,
            stdout: String::new(),
            stderr: message.to_string(),
            stdout_truncated_bytes: 0,
            stderr_truncated_bytes: 0,
            runtime_ms: 0,
            pid: None,
            output_handle: None,
            timed_out: false,
            semantic_status: "error".to_string(),
            semantic_message: Some(message.to_string()),
            warning: None,
            auto_backgrounded: false,
            job_id: None,
            auto_shell: false,
            shell_kind: None,
            error: Some(message.to_string()),
        };
        BuiltinResult::text(envelope.to_json())
    }

    fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Inputs for a completed command envelope.
pub struct EnvelopeInput {
    /// The command string the model supplied.
    pub command: String,
    /// Exit status, negative when killed by a signal.
    pub exit_code: Option<i64>,
    /// Whether the child was signaled.
    pub signaled: bool,
    /// Full captured stdout (already bounded by the reader).
    pub stdout: Vec<u8>,
    /// Full captured stderr.
    pub stderr: Vec<u8>,
    /// Bytes produced by the child before the per-stream cap.
    pub stdout_total: usize,
    /// Bytes produced on stderr before the per-stream cap.
    pub stderr_total: usize,
    /// Wall-clock runtime.
    pub runtime_ms: u64,
    /// Child pid.
    pub pid: Option<u32>,
    /// Whether the deadline expired.
    pub timed_out: bool,
    /// Per-stream inline cap.
    pub max_bytes: usize,
}

/// Build the success/failure envelope with semantic classification.
pub fn completed_envelope(input: EnvelopeInput) -> BuiltinResult {
    let max_bytes = input.max_bytes;
    let stdout = truncate(&input.stdout, max_bytes);
    let stderr = truncate(&input.stderr, max_bytes);
    let stdout_truncated = input.stdout_total.saturating_sub(stdout.len());
    let stderr_truncated = input.stderr_total.saturating_sub(stderr.len());
    let (status, message) = classify_exit(
        &input.command,
        input.exit_code,
        input.timed_out,
        input.signaled,
    );
    let envelope = ExecEnvelope {
        exit_code: input.exit_code,
        stdout: String::from_utf8_lossy(stdout).into_owned(),
        stderr: String::from_utf8_lossy(stderr).into_owned(),
        stdout_truncated_bytes: stdout_truncated,
        stderr_truncated_bytes: stderr_truncated,
        runtime_ms: input.runtime_ms,
        pid: input.pid,
        output_handle: None,
        timed_out: input.timed_out,
        semantic_status: status,
        semantic_message: message,
        warning: destructive_warning(&input.command),
        auto_backgrounded: false,
        job_id: None,
        auto_shell: false,
        shell_kind: Some("bash".to_string()),
        error: None,
    };
    BuiltinResult::text(envelope.to_json())
}

fn truncate(data: &[u8], max_bytes: usize) -> &[u8] {
    &data[..data.len().min(max_bytes)]
}

fn semantics_table(base: &str, exit_code: i64) -> Option<(&'static str, Option<String>)> {
    let message = match (base, exit_code) {
        ("grep" | "rg" | "ripgrep", 1) => Some("No matches found".to_string()),
        ("find", 1) => Some("Some directories were inaccessible".to_string()),
        ("diff", 1) => Some("Files differ".to_string()),
        ("test" | "[", 1) => Some("Condition is false".to_string()),
        ("grep" | "rg" | "ripgrep" | "find" | "diff" | "test" | "[", 0) => {
            return Some(("ok", None));
        }
        ("grep" | "rg" | "ripgrep" | "find" | "diff" | "test" | "[", _) => {
            return Some((
                "error",
                Some(format!("Command failed with exit code {exit_code}")),
            ));
        }
        _ => return None,
    };
    Some(("ok", message))
}

/// Classify a command's exit code. `grep`/`rg`/`find`/`diff`/`test` exit 1
/// carries information rather than failure.
pub fn classify_exit(
    command: &str,
    exit_code: Option<i64>,
    timed_out: bool,
    signaled: bool,
) -> (String, Option<String>) {
    if timed_out {
        return ("error".to_string(), Some("Command timed out".to_string()));
    }
    if signaled {
        let message = match exit_code {
            Some(code) => format!("Killed by signal (exit {code})"),
            None => "Killed by signal (exit <nil>)".to_string(),
        };
        return ("signal".to_string(), Some(message));
    }
    let Some(code) = exit_code else {
        return ("ok".to_string(), Some("Still running".to_string()));
    };
    let base = base_command(command);
    if let Some((status, message)) = semantics_table(&base, code) {
        return (status.to_string(), message);
    }
    if code == 0 {
        return ("ok".to_string(), None);
    }
    (
        "error".to_string(),
        Some(format!("Command failed with exit code {code}")),
    )
}

/// The command whose exit code the shell propagates: the segment after the
/// last unquoted pipe/`&&`/`||`/`;`, first word, basename.
fn base_command(command: &str) -> String {
    let mut text = command;
    for separator in ["||", "&&", "|", ";"] {
        if let Some(index) = text.rfind(separator) {
            text = &text[index + separator.len()..];
        }
    }
    let first = text.split_whitespace().next().unwrap_or_default();
    first.rsplit('/').next().unwrap_or(first).to_string()
}

/// Advisory destructive-command patterns, in upstream order (first match wins).
fn destructive_patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let raw: &[(&str, &str)] = &[
            (r"\bgit\s+reset\s+--hard\b", "may discard uncommitted changes"),
            (
                r"\bgit\s+push\b[^;&|\n]*[ \t](--force|--force-with-lease|-f)\b",
                "may overwrite remote history",
            ),
            (
                r"\bgit\s+checkout\s+(--\s+)?\.[ \t]*($|[;&|\n])",
                "may discard all working tree changes",
            ),
            (
                r"\bgit\s+restore\s+(--\s+)?\.[ \t]*($|[;&|\n])",
                "may discard all working tree changes",
            ),
            (
                r"\bgit\s+stash[ \t]+(drop|clear)\b",
                "may permanently remove stashed changes",
            ),
            (
                r"\bgit\s+branch\s+(-D[ \t]|--delete\s+--force|--force\s+--delete)\b",
                "may force-delete a branch",
            ),
            (
                r"\bgit\s+(commit|push|merge)\b[^;&|\n]*--no-verify\b",
                "may skip safety hooks",
            ),
            (r"\bgit\s+commit\b[^;&|\n]*--amend\b", "may rewrite the last commit"),
            (
                r"(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*[rR][a-zA-Z]*f|(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*f[a-zA-Z]*[rR]",
                "may recursively force-remove files",
            ),
            (r"(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*[rR]", "may recursively remove files"),
            (r"(^|[;&|\n]\s*)rm\s+-[a-zA-Z]*f", "may force-remove files"),
            (
                r"(?i)\b(DROP|TRUNCATE)\s+(TABLE|DATABASE|SCHEMA)\b",
                "may drop or truncate database objects",
            ),
            (
                r#"(?i)\bDELETE\s+FROM\s+\w+[ \t]*(;|"|'|\n|$)"#,
                "may delete rows from a database table",
            ),
            (r"\bkubectl\s+delete\b", "may delete Kubernetes resources"),
            (r"\bterraform\s+destroy\b", "may destroy Terraform infrastructure"),
        ];
        raw.iter()
            .filter_map(|(pattern, message)| Regex::new(pattern).ok().map(|regex| (regex, *message)))
            .collect()
    })
}

fn git_clean_warning(command: &str) -> Option<&'static str> {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    static FORCE: OnceLock<Regex> = OnceLock::new();
    static DRY: OnceLock<Regex> = OnceLock::new();
    let prefix = PREFIX.get_or_init(|| Regex::new(r"\bgit\s+clean\b").expect("constant regex"));
    let force = FORCE.get_or_init(|| Regex::new(r"^[^;&|\n]*-[a-zA-Z]*f").expect("constant regex"));
    let dry = DRY.get_or_init(|| Regex::new(r"-[a-zA-Z]*n|--dry-run").expect("constant regex"));
    for location in prefix.find_iter(command) {
        let rest = &command[location.end()..];
        let rest = match rest.find([';', '&', '|', '\n']) {
            Some(index) => &rest[..index],
            None => rest,
        };
        if dry.is_match(rest) {
            continue;
        }
        if force.is_match(rest) {
            return Some("may permanently delete untracked files");
        }
    }
    None
}

/// The advisory warning for `command`, or `None`.
pub fn destructive_warning(command: &str) -> Option<String> {
    if let Some(warning) = git_clean_warning(command) {
        return Some(warning.to_string());
    }
    destructive_patterns()
        .iter()
        .find(|(pattern, _)| pattern.is_match(command))
        .map(|(_, message)| (*message).to_string())
}

#[cfg(test)]
mod tests {
    // Parity: terminal_tools/common/truncation.py, semantic_exit.py and
    // destructive_warning.py (go terminal_exec_envelope_test.go).
    use super::*;
    use serde_json::Value;

    fn parse(result: &BuiltinResult) -> Value {
        serde_json::from_str(&result.content).expect("json envelope")
    }

    #[test]
    fn classify_grep_exit_one_is_ok() {
        let (status, message) = classify_exit("grep zzz /dev/null", Some(1), false, false);
        assert_eq!(status, "ok");
        assert_eq!(message.as_deref(), Some("No matches found"));
    }

    #[test]
    fn classify_signal_and_timeout() {
        assert_eq!(
            classify_exit("sleep 5", Some(-15), false, true),
            (
                "signal".to_string(),
                Some("Killed by signal (exit -15)".to_string())
            )
        );
        assert_eq!(
            classify_exit("sleep 5", Some(-9), true, true),
            ("error".to_string(), Some("Command timed out".to_string()))
        );
    }

    #[test]
    fn classify_uses_the_last_pipeline_segment() {
        assert_eq!(base_command("echo a | tr a b"), "tr");
        assert_eq!(base_command("/usr/bin/grep x f"), "grep");
        assert_eq!(base_command("a && b; c"), "c");
    }

    #[test]
    fn destructive_warning_catalog_matches() {
        assert_eq!(
            destructive_warning("git reset --hard").as_deref(),
            Some("may discard uncommitted changes")
        );
        assert_eq!(
            destructive_warning("rm -rf build").as_deref(),
            Some("may recursively force-remove files")
        );
        assert_eq!(
            destructive_warning("git clean -fd").as_deref(),
            Some("may permanently delete untracked files")
        );
        assert!(destructive_warning("git clean -nd").is_none());
        assert!(destructive_warning("echo hello").is_none());
    }

    #[test]
    fn completed_envelope_caps_and_counts_truncation() {
        let result = completed_envelope(EnvelopeInput {
            command: "echo hi".to_string(),
            exit_code: Some(0),
            signaled: false,
            stdout: b"0123456789".to_vec(),
            stderr: Vec::new(),
            stdout_total: 25,
            stderr_total: 0,
            runtime_ms: 3,
            pid: Some(7),
            timed_out: false,
            max_bytes: 4,
        });
        let payload = parse(&result);
        assert!(!result.is_error);
        assert_eq!(payload["stdout"], "0123");
        assert_eq!(payload["stdout_truncated_bytes"], 21);
        assert_eq!(payload["semantic_status"], "ok");
        assert_eq!(payload["output_handle"], Value::Null);
        assert_eq!(payload["shell_kind"], "bash");
        assert!(payload.get("error").is_none());
    }

    #[test]
    fn error_envelope_has_all_keys_plus_error() {
        let result = ExecEnvelope::error("terminal_exec: command is required");
        let payload = parse(&result);
        assert!(!result.is_error, "pre-spawn failures are normal results");
        assert_eq!(payload["error"], "terminal_exec: command is required");
        assert_eq!(payload["semantic_status"], "error");
        assert_eq!(payload["stderr"], "terminal_exec: command is required");
        assert_eq!(payload["exit_code"], Value::Null);
    }
}
