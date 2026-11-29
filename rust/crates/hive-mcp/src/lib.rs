//! MCP server registry, stdio/HTTP JSON-RPC client and shared connection pool.
//!
//! Trace: RT-08. Upstream: `framework/loader/mcp_registry.py`,
//! `framework/loader/mcp_registry_cli.py`, `framework/loader/mcp_client.py`,
//! `framework/loader/mcp_connection_manager.py`,
//! `framework/loader/mcp_errors.py`. Reference implementation:
//! `go_hive/go-hive/internal/mcpregistry` (registry, resolve, CLI) and
//! `go_hive/go-hive/internal/mcpregistry/nativecli` (JSON-RPC session,
//! newline/LSP stdio framing, process-group teardown).
//!
//! Parity: observable behaviour follows the Python implementation (ADR-003):
//! the `$HIVE_HOME/mcp_registry` file shapes, entry fields, error envelopes
//! (`[CODE] What failed/Why/Fix`), transport result conversion, resolve
//! ordering and health telemetry are the contract. Logging text is not.
//!
//! ADR-006: the MCP SDK's dynamic bindings are replaced by a hand-written
//! JSON-RPC session over newline-delimited or `Content-Length` stdio framing.
//!
//! Scope (RT-08): stdio and native HTTP transports. SSE and UNIX-socket
//! transports parse and validate in the registry, but connecting with them
//! returns an explicit unsupported-transport error instead of pretending to
//! work (R-021); see [`client::McpClient`].
//!
//! The Python client multiplexes concurrent calls over one SDK session; this
//! port serializes calls per pooled client behind an async mutex. That keeps
//! the wire protocol valid without a reader task; concurrency across workers
//! still shares one connection (see [`pool::ConnectionManager`]).

#![forbid(unsafe_code)]

pub mod client;
pub mod config;
pub mod error;
pub mod http;
pub mod jsonrpc;
pub mod pool;
pub mod registry;
pub mod selection;
pub mod stdio;
pub mod tools;

pub use client::{ClientOptions, McpClient};
pub use config::{McpServerConfig, McpTransport};
pub use error::{McpError, McpErrorCode};
pub use pool::{ConnectionManager, global_manager};
pub use registry::{
    AddLocalOptions, DEFAULT_INDEX_URL, DEFAULT_REFRESH_INTERVAL_HOURS, HARNESS_GROUPS,
    HealthReport, InstallOptions, McpMode, McpRegistry,
};
pub use selection::{ResolveOptions, load_agent_selection};
pub use tools::{McpCallOutput, McpTool, split_mcp_content};

/// Crate version marker used by the workspace surface checks.
pub const CRATE_NAME: &str = "hive-mcp";
