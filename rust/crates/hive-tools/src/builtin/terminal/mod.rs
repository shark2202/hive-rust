//! `terminal_exec`: shell command execution with bounded output.
//!
//! Trace: RT-07. Parity: `tools/src/terminal_tools/exec.py`, via
//! `go_hive/internal/tools/builtin/{exec,terminal_guard,terminal_ring}.go`.
//!
//! This build implements the foreground path:
//!
//! * POSIX runs `/bin/bash -lc <command>` in its own process group.
//! * The deadline defaults to 60 s and is clamped to 600 s; on expiry the
//!   whole process group receives SIGTERM, then SIGKILL after a 2 s grace.
//! * stdout/stderr are captured concurrently, each capped at 256 KiB
//!   (`max_output_kb` overrides it, minimum 1 KiB); dropped bytes are reported.
//! * `cwd`, `env` (sanitized of zsh startup vars), `stdin`, `crm_principal`
//!   and `limits` (ulimit) are honored.
//!
//! Parity-exempt / not ported (Go-only P1): background job auto-promotion,
//! `output_handle` spillover, PTY/job/search families, and `shell=false`
//! direct-exec optimization (the Python tool always invokes the shell). An
//! explicit `timeout_sec=0` (unlimited upstream, requiring promotion) uses the
//! 60 s default here because promotion is absent.

pub mod envelope;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use super::args::{int_arg, string_arg};
use super::{BuiltinResult, BuiltinToolbox};
use crate::error::ToolError;
use crate::tool::Tool;
use envelope::{EnvelopeInput, ExecEnvelope};

/// Default deadline when `timeout_sec` is omitted.
pub const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest accepted deadline.
pub const MAX_COMMAND_TIMEOUT: Duration = Duration::from_secs(600);
/// Per-stream capture cap.
pub const MAX_COMMAND_OUTPUT_BYTES: usize = 256 * 1024;
/// `timeout_sec` / `auto_background_after_sec` validation error (verbatim).
const TIMEOUT_MESSAGE: &str =
    "timeout_sec and auto_background_after_sec must be finite and non-negative";
/// Grace period between SIGTERM and SIGKILL for a timed-out group.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// `terminal_exec` definition (raw: declares `session_cwd` for injection).
pub fn terminal_exec_definition() -> Tool {
    Tool::new(
        "terminal_exec",
        "Run a shell command and capture its output.\n\nPast auto_background_after_sec, the call auto-promotes to a background\njob and returns immediately with `auto_backgrounded=True, job_id=...`\n\
— poll with terminal_job_logs(job_id, since_offset=...) \
to read the rest.\nSet auto_background_after_sec=0 to force pure foreground (kill on\ntimeout_sec).\n\nThe agent loop may first \
return a bg_* handle; use collect_result for\nthat handle, then terminal_job_logs for any job_id in the result.\nPOSIX uses bash \
when shell=True; Windows selects Git Bash, PowerShell,\nthen cmd. Read shell_kind before choosing platform-specific syntax.\n\n\
Args:\n    command: The command. With shell=False POSIX uses shlex splitting;\n        shell syntax is detected automatically. Use \
shell=True for scripts.\n    cwd: Working directory. Defaults to the session workdir when\n        omitted; pass an absolute path \
to override (loose default,\n        not a sandbox — you can point anywhere).\n    env: Environment override (merged into a \
sanitized base — zsh\n        dotfile vars are stripped).\n    timeout_sec: Total deadline from command start, including \
background\n        execution. Expiry terminates the process tree and reports\n        timed_out=True. 0 means unlimited, \
requiring auto-promotion.\n    auto_background_after_sec: Inline budget. Past this, promote to\n        a background job and \
return. 0 disables auto-promotion. The\n        foreground wait must be finite and at most 220 seconds.\n    shell: True to use \
the platform shell. zsh refused.\n    stdin: Optional stdin payload (string).\n    limits: Optional setrlimit caps. Keys: \
cpu_sec, rss_mb,\n        fsize_mb, nofile.\n    max_output_kb: Inline output cap. Overflow stashes to an\n        output_handle \
for retrieval via terminal_output_get.\n\nReturns the standard envelope: see `terminal-tools-foundations` skill.",
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "cwd": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                "env": {
                    "anyOf": [
                        {"type": "object", "additionalProperties": {"type": "string"}},
                        {"type": "null"},
                    ],
                    "default": null,
                },
                "timeout_sec": {"type": "integer", "default": 60},
                "auto_background_after_sec": {"type": "integer", "default": 30},
                "shell": {"type": "boolean", "default": false},
                "stdin": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                "limits": {
                    "anyOf": [
                        {"type": "object", "additionalProperties": {"type": "integer"}},
                        {"type": "null"},
                    ],
                    "default": null,
                },
                "max_output_kb": {"type": "integer", "default": 256},
                "crm_principal": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
                "session_cwd": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null},
            },
            "required": ["command"],
        }),
    )
}

struct TerminalArgs {
    command: String,
    timeout: Duration,
    cwd: PathBuf,
    env: Vec<(OsString, OsString)>,
    stdin: Option<String>,
    max_output_bytes: usize,
    limits: BTreeMap<String, i64>,
}

/// Run `terminal_exec`.
pub async fn terminal_exec(
    toolbox: &BuiltinToolbox,
    input: &Map<String, Value>,
) -> Result<BuiltinResult, ToolError> {
    let command = match string_arg(input, "command").filter(|command| !command.trim().is_empty()) {
        Some(command) => command.to_string(),
        None => return Ok(ExecEnvelope::error("terminal_exec: command is required")),
    };

    let timeout = match effective_timeout(toolbox, input) {
        Ok(timeout) => timeout,
        Err(message) => return Ok(ExecEnvelope::error(&message)),
    };

    // auto_background_after_sec is validated for parity but has no effect in
    // this build (no background promotion).
    match number_present(input, &["auto_background_after_sec"]) {
        Err(()) => return Ok(ExecEnvelope::error(TIMEOUT_MESSAGE)),
        Ok(Some(value)) if !value.is_finite() || value < 0.0 => {
            return Ok(ExecEnvelope::error(TIMEOUT_MESSAGE));
        }
        _ => {}
    }

    let env = match env_map(input) {
        Ok(Some(env)) => env,
        Ok(None) => BTreeMap::new(),
        Err(()) => {
            return Ok(ExecEnvelope::error(
                "terminal_exec: env must map names to strings",
            ));
        }
    };
    let mut env = env;
    if let Some(principal) =
        string_arg(input, "crm_principal").filter(|value| !value.trim().is_empty())
    {
        env.insert("HIVE_CRM_PRINCIPAL".to_string(), principal.to_string());
    }

    let stdin = match input.get("stdin") {
        None | Some(Value::Null) => None,
        Some(Value::String(payload)) => Some(payload.clone()),
        Some(_) => return Ok(ExecEnvelope::error("terminal_exec: stdin must be a string")),
    };

    let max_output_bytes = match input.get("max_output_kb").filter(|value| !value.is_null()) {
        Some(_) => match int_arg(input, "max_output_kb") {
            Some(kb) => (kb.max(1) as usize).saturating_mul(1024),
            None => {
                return Ok(ExecEnvelope::error(
                    "terminal_exec: max_output_kb must be an integer",
                ));
            }
        },
        None => toolbox.output_limit(),
    };

    let limits = coerce_limits(input);
    let cwd = match workdir(toolbox, input) {
        Ok(cwd) => cwd,
        Err(error) => return Err(error),
    };

    run_command(TerminalArgs {
        command,
        timeout,
        cwd,
        env: sanitized_env(&env),
        stdin,
        max_output_bytes,
        limits,
    })
    .await
}

/// Effective deadline: default 60 s, clamped to [`MAX_COMMAND_TIMEOUT`].
///
/// Negative or non-finite values are the upstream validation error; zero uses
/// the default (see the module note on auto-promotion).
pub fn effective_timeout(
    toolbox: &BuiltinToolbox,
    input: &Map<String, Value>,
) -> Result<Duration, String> {
    let max = toolbox.max_timeout();
    let seconds = match number_present(input, &["timeout_sec", "timeout_seconds"]) {
        Err(()) => return Err(TIMEOUT_MESSAGE.to_string()),
        Ok(None) => DEFAULT_COMMAND_TIMEOUT.as_secs_f64(),
        Ok(Some(value)) => {
            if !value.is_finite() || value < 0.0 {
                return Err(TIMEOUT_MESSAGE.to_string());
            }
            if value == 0.0 {
                DEFAULT_COMMAND_TIMEOUT.as_secs_f64()
            } else {
                value
            }
        }
    };
    let duration = Duration::from_secs_f64(seconds);
    Ok(duration.min(max))
}

/// Read the first present numeric key as `(present, valid)`.
fn number_present(input: &Map<String, Value>, keys: &[&str]) -> Result<Option<f64>, ()> {
    for key in keys {
        if input.get(*key).is_some_and(|value| !value.is_null()) {
            return match super::args::number_arg(input, key) {
                Some(value) => Ok(Some(value)),
                None => Err(()),
            };
        }
    }
    Ok(None)
}

fn env_map(input: &Map<String, Value>) -> Result<Option<BTreeMap<String, String>>, ()> {
    let Some(value) = input.get("env") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(object) = value.as_object() else {
        return Err(());
    };
    let mut out = BTreeMap::new();
    for (name, value) in object {
        let Some(text) = value.as_str() else {
            return Err(());
        };
        out.insert(name.clone(), text.to_string());
    }
    Ok(Some(out))
}

fn sanitized_env(extra: &BTreeMap<String, String>) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            name != "ZDOTDIR" && !name.starts_with("ZSH_")
        })
        .collect();
    for (name, value) in extra {
        env.push((OsString::from(name), OsString::from(value)));
    }
    env
}

/// Coerce `limits` the way upstream's `coerce_limits` does: only the four
/// known keys survive, and negative/non-integer values are dropped.
fn coerce_limits(input: &Map<String, Value>) -> BTreeMap<String, i64> {
    let Some(Value::Object(values)) = input.get("limits") else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for key in ["cpu_sec", "rss_mb", "fsize_mb", "nofile"] {
        if let Some(value) = values.get(key)
            && let Some(number) = value.as_i64()
            && number > 0
        {
            out.insert(key.to_string(), number);
        }
    }
    out
}

fn ulimit_prefix(limits: &BTreeMap<String, i64>) -> String {
    let mut parts = Vec::new();
    if let Some(value) = limits.get("cpu_sec") {
        parts.push(format!("ulimit -t {value} 2>/dev/null || true"));
    }
    if let Some(value) = limits.get("rss_mb") {
        parts.push(format!(
            "ulimit -v {} 2>/dev/null || true",
            value.saturating_mul(1024)
        ));
    }
    if let Some(value) = limits.get("fsize_mb") {
        parts.push(format!(
            "ulimit -f {} 2>/dev/null || true",
            value.saturating_mul(1024)
        ));
    }
    if let Some(value) = limits.get("nofile") {
        parts.push(format!("ulimit -n {value} 2>/dev/null || true"));
    }
    parts.join("; ")
}

#[cfg(unix)]
fn limited_command(command: &str, limits: &BTreeMap<String, i64>) -> String {
    if limits.is_empty() {
        return command.to_string();
    }
    let prefix = ulimit_prefix(limits);
    if prefix.is_empty() {
        command.to_string()
    } else {
        format!("{prefix}; {command}")
    }
}

#[cfg(not(unix))]
fn limited_command(command: &str, _limits: &BTreeMap<String, i64>) -> String {
    command.to_string()
}

fn session_base(
    toolbox: &BuiltinToolbox,
    input: &Map<String, Value>,
) -> Result<PathBuf, ToolError> {
    if let Some(session_cwd) = string_arg(input, "session_cwd").filter(|cwd| !cwd.trim().is_empty())
    {
        let path = PathBuf::from(session_cwd);
        if path.is_absolute() {
            return Ok(path);
        }
    }
    toolbox.root_path()
}

fn workdir(toolbox: &BuiltinToolbox, input: &Map<String, Value>) -> Result<PathBuf, ToolError> {
    let Some(cwd) = string_arg(input, "cwd").filter(|cwd| !cwd.trim().is_empty()) else {
        return session_base(toolbox, input);
    };
    let path = PathBuf::from(cwd);
    if path.is_absolute() {
        return Ok(path);
    }
    Ok(session_base(toolbox, input)?.join(path))
}

#[cfg(unix)]
fn build_command(args: &TerminalArgs) -> Command {
    let mut command = Command::new("/bin/bash");
    command
        .arg("-lc")
        .arg(limited_command(&args.command, &args.limits));
    command.current_dir(&args.cwd);
    command.env_clear();
    command.envs(
        args.env
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if args.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.process_group(0);
    command.kill_on_drop(true);
    command
}

#[cfg(not(unix))]
fn build_command(args: &TerminalArgs) -> Command {
    let shell = std::env::var_os("ComSpec").unwrap_or_else(|| OsString::from("cmd.exe"));
    let mut command = Command::new(shell);
    command
        .arg("/C")
        .arg(limited_command(&args.command, &args.limits));
    command.current_dir(&args.cwd);
    command.env_clear();
    command.envs(
        args.env
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if args.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.kill_on_drop(true);
    command
}

enum Signal {
    Term,
    Kill,
}

#[cfg(unix)]
fn terminate_group(child: &mut Child, signal: Signal) {
    let Some(pid) = child.id() else {
        return;
    };
    let flag = match signal {
        Signal::Term => "-TERM",
        Signal::Kill => "-KILL",
    };
    // `kill` with a negative operand signals the whole process group; the
    // child is the group leader because it was spawned with process_group(0).
    let delivered = std::process::Command::new("/bin/kill")
        .arg(flag)
        .arg(format!("-{pid}"))
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !delivered {
        let _ = child.start_kill();
    }
}

#[cfg(not(unix))]
fn terminate_group(child: &mut Child, _signal: Signal) {
    let _ = child.start_kill();
}

/// Capture up to `cap` bytes while still draining the stream; return the
/// captured bytes and how many bytes the writer produced in total.
async fn read_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    cap: usize,
) -> io::Result<(Vec<u8>, usize)> {
    let mut captured = Vec::with_capacity(cap.min(64 * 1024));
    let mut total = 0usize;
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok((captured, total));
        }
        total += read;
        if captured.len() < cap {
            let take = (cap - captured.len()).min(read);
            captured.extend_from_slice(&buffer[..take]);
        }
    }
}

async fn run_command(args: TerminalArgs) -> Result<BuiltinResult, ToolError> {
    let mut command = build_command(&args);
    let started = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let message = if error.kind() == io::ErrorKind::NotFound {
                "command not found: /bin/bash".to_string()
            } else {
                format!("spawn failed: {error}")
            };
            return Ok(ExecEnvelope::error(&message));
        }
    };
    let pid = child.id();
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        // INFALLIBLE: the child was spawned with piped stdout/stderr.
        return Ok(ExecEnvelope::error(
            "terminal_exec: output pipes unavailable",
        ));
    };

    if let Some(payload) = args.stdin.clone()
        && let Some(mut sink) = child.stdin.take()
    {
        tokio::spawn(async move {
            let _ = sink.write_all(payload.as_bytes()).await;
            let _ = sink.shutdown().await;
        });
    }

    let cap = args.max_output_bytes;
    let stdout_task = tokio::spawn(read_capped(stdout, cap));
    let stderr_task = tokio::spawn(read_capped(stderr, cap));

    let mut timed_out = false;
    let waited = tokio::time::timeout(args.timeout, child.wait()).await;
    let status = match waited {
        Ok(result) => result?,
        Err(_) => {
            timed_out = true;
            terminate_group(&mut child, Signal::Term);
            let after_term = tokio::time::timeout(KILL_GRACE, child.wait()).await;
            match after_term {
                Ok(result) => result?,
                Err(_) => {
                    terminate_group(&mut child, Signal::Kill);
                    child.wait().await?
                }
            }
        }
    };

    let (stdout_bytes, stdout_total) = stdout_task
        .await
        .map_err(|error| ToolError::protocol(format!("stdout reader failed: {error}")))??;
    let (stderr_bytes, stderr_total) = stderr_task
        .await
        .map_err(|error| ToolError::protocol(format!("stderr reader failed: {error}")))??;

    #[cfg(unix)]
    let signaled = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signaled: Option<i32> = None;
    let exit_code = status
        .code()
        .map(i64::from)
        .or_else(|| signaled.map(|signal| -i64::from(signal)));

    Ok(envelope::completed_envelope(EnvelopeInput {
        command: args.command,
        exit_code,
        signaled: signaled.is_some(),
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        stdout_total,
        stderr_total,
        runtime_ms: started.elapsed().as_millis() as u64,
        pid,
        timed_out,
        max_bytes: cap,
    }))
}

#[cfg(test)]
mod tests {
    // Parity: terminal_tools/exec.py and builtin/exec.go.
    use super::*;
    use serde_json::Value;

    fn toolbox(dir: &std::path::Path) -> BuiltinToolbox {
        BuiltinToolbox::new(dir.display().to_string())
    }

    async fn run(dir: &std::path::Path, input: Value) -> (BuiltinResult, Value) {
        let toolbox = toolbox(dir);
        let result = terminal_exec(&toolbox, input.as_object().expect("object"))
            .await
            .expect("run");
        let parsed = serde_json::from_str(&result.content).expect("json envelope");
        (result, parsed)
    }

    #[tokio::test]
    async fn captures_streams_and_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        let (result, payload) = run(
            dir.path(),
            json!({"command": "pwd; echo hello; echo oops >&2"}),
        )
        .await;
        assert!(!result.is_error);
        assert_eq!(payload["exit_code"], 0);
        assert_eq!(payload["semantic_status"], "ok");
        assert_eq!(payload["shell_kind"], "bash");
        let stdout = payload["stdout"].as_str().expect("stdout");
        assert!(stdout.contains("hello"), "stdout = {stdout}");
        assert!(
            stdout.contains(root.to_string_lossy().as_ref()),
            "stdout = {stdout}"
        );
        assert!(payload["stderr"].as_str().expect("stderr").contains("oops"));
        assert!(payload["pid"].as_u64().is_some_and(|pid| pid > 0));
    }

    #[tokio::test]
    async fn nonzero_exit_is_a_normal_result_with_semantics() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (result, payload) =
            run(dir.path(), json!({"command": "echo broken >&2; exit 3"})).await;
        assert!(
            !result.is_error,
            "Python returns a dict, not an error-marked result"
        );
        assert_eq!(payload["exit_code"], 3);
        assert_eq!(payload["semantic_status"], "error");
        assert_eq!(
            payload["semantic_message"],
            "Command failed with exit code 3"
        );
        assert!(
            payload["stderr"]
                .as_str()
                .expect("stderr")
                .contains("broken")
        );
    }

    #[tokio::test]
    async fn timeout_kills_the_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let started = Instant::now();
        let (result, payload) = run(
            dir.path(),
            json!({"command": "sleep 5; echo never", "timeout_sec": 0.3}),
        )
        .await;
        assert!(!result.is_error);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "timeout took {:?}",
            started.elapsed()
        );
        assert_eq!(payload["timed_out"], true);
        assert_eq!(payload["semantic_status"], "error");
        assert_eq!(payload["semantic_message"], "Command timed out");
        assert!(
            !payload["stdout"]
                .as_str()
                .expect("stdout")
                .contains("never")
        );
    }

    #[tokio::test]
    async fn output_is_truncated_per_stream() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (result, payload) = run(
            dir.path(),
            json!({
                "command": "i=0; while [ $i -lt 200 ]; do printf '0123456789'; i=$((i+1)); done",
                "max_output_kb": 1,
            }),
        )
        .await;
        assert!(!result.is_error);
        let stdout = payload["stdout"].as_str().expect("stdout");
        assert_eq!(stdout.len(), 1024);
        assert!(
            payload["stdout_truncated_bytes"]
                .as_u64()
                .expect("truncated")
                >= 976
        );
    }

    #[tokio::test]
    async fn env_stdin_and_non_ascii_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_result, payload) = run(
            dir.path(),
            json!({
                "command": "printf '%s' \"$MYVAR\"; cat",
                "env": {"MYVAR": "值"},
                "stdin": "payload",
            }),
        )
        .await;
        assert!(
            payload["stdout"]
                .as_str()
                .is_some_and(|stdout| stdout.contains("值payload")),
            "stdout = {}",
            payload["stdout"]
        );
    }

    #[tokio::test]
    async fn cwd_override_and_session_cwd_are_honored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).expect("mkdir");
        let nested_real = std::fs::canonicalize(&nested).expect("canonical");
        let (_result, payload) = run(dir.path(), json!({"command": "pwd", "cwd": "nested"})).await;
        assert!(
            payload["stdout"]
                .as_str()
                .expect("stdout")
                .contains(nested_real.to_string_lossy().as_ref())
        );
        let (_result, payload) = run(
            dir.path(),
            json!({"command": "pwd", "session_cwd": nested_real.to_string_lossy()}),
        )
        .await;
        assert!(
            payload["stdout"]
                .as_str()
                .expect("stdout")
                .contains(nested_real.to_string_lossy().as_ref())
        );
    }

    #[tokio::test]
    async fn invalid_arguments_return_pre_spawn_envelopes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (result, payload) = run(dir.path(), json!({})).await;
        assert!(!result.is_error);
        assert_eq!(payload["error"], "terminal_exec: command is required");

        for timeout in [json!(-1), json!("soon")] {
            let (_result, payload) = run(
                dir.path(),
                json!({"command": "true", "timeout_sec": timeout}),
            )
            .await;
            assert_eq!(payload["error"], TIMEOUT_MESSAGE);
        }

        let (_result, payload) = run(dir.path(), json!({"command": "true", "env": {"A": 1}})).await;
        assert_eq!(
            payload["error"],
            "terminal_exec: env must map names to strings"
        );

        let (_result, payload) = run(dir.path(), json!({"command": "true", "stdin": 5})).await;
        assert_eq!(payload["error"], "terminal_exec: stdin must be a string");

        let (_result, payload) = run(
            dir.path(),
            json!({"command": "true", "max_output_kb": "big"}),
        )
        .await;
        assert_eq!(
            payload["error"],
            "terminal_exec: max_output_kb must be an integer"
        );
    }

    #[test]
    fn effective_timeout_defaults_and_clamps() {
        let toolbox = BuiltinToolbox::new("");
        assert_eq!(
            effective_timeout(&toolbox, &Map::new()).expect("default"),
            DEFAULT_COMMAND_TIMEOUT
        );
        let mut input = Map::new();
        input.insert("timeout_sec".into(), json!(10_000));
        assert_eq!(
            effective_timeout(&toolbox, &input).expect("clamped"),
            MAX_COMMAND_TIMEOUT
        );
        input.insert("timeout_sec".into(), json!(0));
        assert_eq!(
            effective_timeout(&toolbox, &input).expect("zero"),
            DEFAULT_COMMAND_TIMEOUT
        );
        input.insert("timeout_sec".into(), json!(-0.5));
        assert_eq!(
            effective_timeout(&toolbox, &input),
            Err(TIMEOUT_MESSAGE.to_string())
        );
    }

    #[test]
    fn ulimit_prefix_covers_each_limit() {
        let limits = BTreeMap::from([
            ("cpu_sec".to_string(), 5),
            ("rss_mb".to_string(), 2),
            ("fsize_mb".to_string(), 3),
            ("nofile".to_string(), 64),
        ]);
        let prefix = ulimit_prefix(&limits);
        assert!(prefix.contains("ulimit -t 5"));
        assert!(prefix.contains("ulimit -v 2048"));
        assert!(prefix.contains("ulimit -f 3072"));
        assert!(prefix.contains("ulimit -n 64"));
        assert_eq!(
            limited_command("echo hi", &limits),
            format!("{prefix}; echo hi")
        );
        assert_eq!(limited_command("echo hi", &BTreeMap::new()), "echo hi");
    }

    #[test]
    fn coerce_limits_drops_unknown_and_non_positive_values() {
        let mut input = Map::new();
        input.insert(
            "limits".into(),
            json!({"cpu_sec": 5, "rss_mb": -1, "other": 9, "nofile": "x"}),
        );
        let limits = coerce_limits(&input);
        assert_eq!(limits.len(), 1);
        assert_eq!(limits["cpu_sec"], 5);
    }
}
