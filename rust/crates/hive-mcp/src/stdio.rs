//! STDIO transport: spawn an MCP server and exchange JSON-RPC messages.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_client.py::_connect_stdio` /
//! `_teardown_conn`; framing follows
//! `go_hive/go-hive/internal/mcpregistry/nativecli/transport_stdio.go`.
//!
//! The connection starts newline-delimited; if the server answers with a
//! `Content-Length` header the transport switches to LSP header framing (and
//! sends headers from then on). Teardown closes stdin, waits briefly, then
//! kills the whole process group so no MCP subprocess outlives the host.

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::config::McpServerConfig;
use crate::error::McpError;

/// How long teardown waits for a polite exit before killing the group.
const TEARDOWN_GRACE: Duration = Duration::from_secs(2);

/// One child-process MCP connection.
pub struct StdioTransport {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    write_header: bool,
}

impl StdioTransport {
    /// Spawn the configured command.
    ///
    /// `env` is layered on top of the inherited environment, matching
    /// Python's `{**os.environ, **config.env}`.
    pub async fn spawn(config: &McpServerConfig) -> Result<Self, McpError> {
        let Some(command) = config.command.as_deref() else {
            return Err(McpError::message("command is required for STDIO transport"));
        };
        let mut cmd = Command::new(command);
        cmd.args(&config.args);
        cmd.envs(&config.env);
        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        {
            // Parity: Python forwards the server's stderr to os.devnull on
            // POSIX; a dedicated process group lets teardown kill children.
            cmd.stderr(Stdio::null());
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            // Parity: on Windows the server's stderr stays visible.
            cmd.stderr(Stdio::inherit());
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| McpError::message(format!("Failed to connect to MCP server: {err}")))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| {
            McpError::message("Failed to connect to MCP server: stdout pipe unavailable")
        })?;
        Ok(Self {
            child: Some(child),
            stdin,
            stdout: BufReader::new(stdout),
            write_header: false,
        })
    }

    /// OS pid of the child, when it is still known.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    /// Send one JSON-RPC message using the connection's current framing.
    pub async fn send(&mut self, message: &Value) -> Result<(), McpError> {
        let body = serde_json::to_vec(message)?;
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| McpError::message("stdio stream closed"))?;
        if self.write_header {
            stdin
                .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
                .await?;
            stdin.write_all(&body).await?;
        } else {
            stdin.write_all(&body).await?;
            stdin.write_all(b"\n").await?;
        }
        stdin.flush().await?;
        Ok(())
    }

    /// Read the next JSON-RPC message, adopting header framing when the
    /// server uses it.
    pub async fn receive(&mut self) -> Result<Value, McpError> {
        loop {
            let mut line = Vec::new();
            let read = self.stdout.read_until(b'\n', &mut line).await?;
            if read == 0 {
                return Err(McpError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "stdio stream closed",
                )));
            }
            let trimmed = trim_line(&line);
            if trimmed.is_empty() {
                continue;
            }
            if let Some(length) = content_length(&trimmed) {
                self.drain_headers().await?;
                let mut payload = vec![0u8; length];
                self.stdout.read_exact(&mut payload).await?;
                self.write_header = true;
                return Ok(serde_json::from_slice(&payload)?);
            }
            let text = String::from_utf8_lossy(&trimmed).to_string();
            return Ok(serde_json::from_str(&text)?);
        }
    }

    async fn drain_headers(&mut self) -> Result<(), McpError> {
        loop {
            let mut line = Vec::new();
            let read = self.stdout.read_until(b'\n', &mut line).await?;
            if read == 0 {
                return Err(McpError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "stdio stream closed",
                )));
            }
            if trim_line(&line).is_empty() {
                return Ok(());
            }
        }
    }

    /// Close stdin, wait briefly, then kill the process group.
    ///
    /// Never fails: teardown is best effort, as upstream.
    pub async fn close(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take()
            && tokio::time::timeout(TEARDOWN_GRACE, child.wait())
                .await
                .is_err()
        {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                kill_process_group(pid).await;
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}

fn trim_line(line: &[u8]) -> Vec<u8> {
    let mut end = line.len();
    while end > 0 && (line[end - 1] == b'\n' || line[end - 1] == b'\r') {
        end -= 1;
    }
    line[..end].to_vec()
}

/// Parse a `Content-Length` header line.
fn content_length(line: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(line).ok()?;
    let (name, value) = text.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("content-length") {
        return None;
    }
    value.trim().parse::<usize>().ok()
}

#[cfg(unix)]
async fn kill_process_group(pid: u32) {
    // The child is a group leader (process_group(0)); a negative operand
    // targets the whole group. Fall back to the pid itself if the platform's
    // kill rejects the operand shape.
    let status = Command::new("kill")
        .args(["-s", "KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if !matches!(status, Ok(exit) if exit.success()) {
        let _ = Command::new("kill")
            .args(["-s", "KILL", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_length_is_case_insensitive() {
        assert_eq!(content_length(b"Content-Length: 42"), Some(42));
        assert_eq!(content_length(b"content-length:0"), Some(0));
        assert_eq!(content_length(b"Content-Type: application/json"), None);
        assert_eq!(content_length(b"Content-Length: nope"), None);
    }

    #[test]
    fn line_trimming_handles_crlf() {
        assert_eq!(trim_line(b"{\"a\":1}\r\n"), b"{\"a\":1}");
        assert_eq!(trim_line(b"\n"), b"");
        assert_eq!(trim_line(b"no-newline"), b"no-newline");
    }

    #[tokio::test]
    async fn missing_command_is_rejected() {
        let config = McpServerConfig::new("x", crate::config::McpTransport::Stdio);
        let Err(error) = StdioTransport::spawn(&config).await else {
            panic!("spawn should fail without a command");
        };
        assert_eq!(error.to_string(), "command is required for STDIO transport");
    }
}
