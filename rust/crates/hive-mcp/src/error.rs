//! Structured MCP errors.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_errors.py`. Structured errors
//! render the exact envelope users see:
//! `[{code}]\nWhat failed: {what}\nWhy: {why}\nFix: {fix}`. Plain transport
//! failures keep the Python `RuntimeError` text shape (they are not part of
//! the structured envelope contract).

use std::io;

use thiserror::Error;

/// Standardized error codes, serialized as the upstream enum values.
///
/// Parity: `MCPErrorCode`. The enum member names are the wire strings, which
/// is why this type implements [`std::fmt::Display`] with the constant text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpErrorCode {
    /// Local install/registration failures.
    InstallFailed,
    /// A required credential environment variable is absent.
    AuthMissing,
    /// The transport did not answer within the connect deadline.
    ConnectTimeout,
    /// The server does not expose the requested tool.
    ToolNotFound,
    /// The server speaks an incompatible MCP revision.
    ProtocolMismatch,
    /// A pinned package version does not match.
    VersionConflict,
    /// A health check failed.
    HealthFailed,
}

impl McpErrorCode {
    /// Wire value used in the error envelope.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstallFailed => "MCP_INSTALL_FAILED",
            Self::AuthMissing => "MCP_AUTH_MISSING",
            Self::ConnectTimeout => "MCP_CONNECT_TIMEOUT",
            Self::ToolNotFound => "MCP_TOOL_NOT_FOUND",
            Self::ProtocolMismatch => "MCP_PROTOCOL_MISMATCH",
            Self::VersionConflict => "MCP_VERSION_CONFLICT",
            Self::HealthFailed => "MCP_HEALTH_FAILED",
        }
    }
}

impl std::fmt::Display for McpErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error crossing the MCP boundary.
#[derive(Debug, Error)]
pub enum McpError {
    /// Structured upstream error: the four-part envelope.
    #[error("[{code}]\nWhat failed: {what}\nWhy: {why}\nFix: {fix}")]
    Structured {
        /// Upstream error code.
        code: McpErrorCode,
        /// `What failed:` line.
        what: String,
        /// `Why:` line.
        why: String,
        /// `Fix:` line.
        fix: String,
    },
    /// Python `RuntimeError` / `ValueError` text raised by the client.
    #[error("{0}")]
    Message(String),
    /// JSON-RPC error object returned by the server.
    #[error("{message}")]
    Rpc {
        /// Numeric JSON-RPC error code.
        code: i64,
        /// Server-supplied message (or a synthesized `JSON-RPC error N`).
        message: String,
    },
    /// A call did not finish inside the configured deadline.
    #[error("MCP call exceeded {seconds}s and was abandoned (transport closed): server={server}")]
    Timeout {
        /// Server name.
        server: String,
        /// Deadline in seconds.
        seconds: f64,
    },
    /// Filesystem or process I/O failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A JSON document or payload could not be parsed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl McpError {
    /// Build a structured envelope.
    pub fn structured(
        code: McpErrorCode,
        what: impl Into<String>,
        why: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self::Structured {
            code,
            what: what.into(),
            why: why.into(),
            fix: fix.into(),
        }
    }

    /// `MCPInstallError` envelope.
    ///
    /// Parity: `MCPInstallError.__init__`.
    pub fn install_error(server: &str, why: impl Into<String>, fix: impl Into<String>) -> Self {
        Self::structured(
            McpErrorCode::InstallFailed,
            format!("Could not install MCP server '{server}'"),
            why,
            fix,
        )
    }

    /// `MCPToolNotFoundError` envelope.
    pub fn tool_not_found(server: &str, tool: &str) -> Self {
        Self::structured(
            McpErrorCode::ToolNotFound,
            format!("Tool '{tool}' not found on server '{server}'"),
            format!("The server '{server}' does not expose a tool named '{tool}'."),
            format!("Run 'hive mcp inspect {server}' to view available tools."),
        )
    }

    /// `MCPConnectTimeoutError` envelope.
    pub fn connect_timeout(server: &str, transport: &str, seconds: u64) -> Self {
        Self::structured(
            McpErrorCode::ConnectTimeout,
            format!("Connection timed out while starting server '{server}'"),
            format!("The {transport} transport did not respond within {seconds} seconds."),
            format!(
                "Check if the server is running. Run 'hive mcp doctor {server}' for diagnostics."
            ),
        )
    }

    /// `MCPHealthCheckError` envelope.
    pub fn health_failed(server: &str, detail: impl Into<String>) -> Self {
        Self::structured(
            McpErrorCode::HealthFailed,
            format!("Health check failed for server '{server}'"),
            detail,
            format!("Run 'hive mcp doctor {server}' to diagnose the issue."),
        )
    }

    /// `MCPVersionConflictError` envelope.
    pub fn version_conflict(server: &str, detail: impl Into<String>) -> Self {
        Self::structured(
            McpErrorCode::VersionConflict,
            format!("Version conflict with server '{server}'"),
            detail,
            "Update or pin the MCP server package to a compatible version.",
        )
    }

    /// A plain message error.
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    /// Whether this failure means the transport is gone and a reconnect may
    /// help.
    ///
    /// Parity: `MCPClient._is_stdio_dead_session_error` — broken pipe/EOF
    /// I/O, and message needles the SDK wraps transport failures in.
    pub fn is_dead_session(&self) -> bool {
        match self {
            Self::Timeout { .. } => true,
            Self::Io(err) => matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::NotConnected
            ),
            Self::Message(text) => {
                let lower = text.to_lowercase();
                [
                    "broken pipe",
                    "connection closed",
                    "connection reset",
                    "stream closed",
                    "session not initialized",
                    "transport closed",
                    "closedresourceerror",
                    "endofstream",
                    "read operation was cancelled",
                ]
                .iter()
                .any(|needle| lower.contains(needle))
            }
            _ => false,
        }
    }
}
