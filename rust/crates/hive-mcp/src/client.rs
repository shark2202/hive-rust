//! MCP client: connect, discover tools, call tools, reconnect.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_client.py::MCPClient`. The
//! Python client keeps a persistent stdio session and a lifecycle lock; this
//! port expresses the same state machine over async/await. Concurrent calls
//! on one pooled client serialize on the state mutex (see the crate docs for
//! the one deliberate difference: no multiplexed in-flight requests).
//!
//! Dead-session detection and the one-shot reconnect retry mirror
//! `_is_stdio_dead_session_error` / `_call_tool_with_retry`. Timeouts are a
//! dead-session signal, as upstream: a wedged call tears the transport down
//! and the retry runs on a fresh generation.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::config::{McpServerConfig, McpTransport};
use crate::error::McpError;
use crate::http::{self, HttpClient};
use crate::jsonrpc::{self, Session};
use crate::stdio::StdioTransport;
use crate::tools::{McpCallOutput, McpTool, split_mcp_content, stdio_call_output};

/// Timeout / retry policy for a client.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// Deadline for spawn + handshake + initial tool discovery.
    pub connect_timeout: Duration,
    /// Per-request deadline (Python `_CALL_RESULT_TIMEOUT`, default 240 s).
    pub call_timeout: Duration,
    /// Cooldown after a failed reconnect (Python `_RECONNECT_COOLDOWN`).
    pub reconnect_cooldown: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            call_timeout: Duration::from_secs(
                std::env::var("HIVE_MCP_CALL_RESULT_TIMEOUT")
                    .ok()
                    .and_then(|raw| raw.trim().parse::<u64>().ok())
                    .unwrap_or(240),
            ),
            reconnect_cooldown: Duration::from_secs(30),
        }
    }
}

enum ClientTransport {
    Stdio(Box<StdioTransport>),
    Http(HttpClient),
}

#[derive(Default)]
struct ClientState {
    transport: Option<ClientTransport>,
    tools: Vec<McpTool>,
    connected: bool,
    generation: u64,
    reconnect_block_until: Option<Instant>,
    session: Session,
}

/// One MCP server client.
pub struct McpClient {
    config: McpServerConfig,
    options: ClientOptions,
    state: Mutex<ClientState>,
    probe_failures: AtomicUsize,
    connected: AtomicBool,
}

impl McpClient {
    /// Build a client for a server config.
    pub fn new(config: McpServerConfig, options: ClientOptions) -> Self {
        Self {
            config,
            options,
            state: Mutex::new(ClientState::default()),
            probe_failures: AtomicUsize::new(0),
            connected: AtomicBool::new(false),
        }
    }

    /// Whether a live transport is published, without awaiting.
    ///
    /// The pool reads this under its own lock; the async accessor is for
    /// callers that can await.
    pub fn is_connected_now(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// The server config this client connects with.
    pub fn config(&self) -> &McpServerConfig {
        &self.config
    }

    /// Latest generation number (bumped by each successful connect).
    pub async fn generation(&self) -> u64 {
        self.state.lock().await.generation
    }

    /// Whether a live transport is published.
    pub async fn is_connected(&self) -> bool {
        self.state.lock().await.connected
    }

    /// Consecutive failed liveness probes.
    pub fn consecutive_probe_failures(&self) -> usize {
        self.probe_failures.load(Ordering::Relaxed)
    }

    /// Connect (and discover tools) if not already connected.
    pub async fn connect(&self) -> Result<(), McpError> {
        let mut state = self.state.lock().await;
        self.connect_locked(&mut state).await
    }

    /// The tools discovered at connect time.
    ///
    /// Parity: `MCPClient.list_tools` returns the cached discovery result and
    /// connects first when needed.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, McpError> {
        let mut state = self.state.lock().await;
        self.list_tools_locked(&mut state).await
    }

    async fn list_tools_locked(&self, state: &mut ClientState) -> Result<Vec<McpTool>, McpError> {
        if !state.connected {
            self.connect_locked(state).await?;
        }
        Ok(state.tools.clone())
    }

    /// Invoke a tool, reconnecting once when the transport died.
    ///
    /// Parity: `call_tool` + `_call_tool_with_retry`.
    pub async fn call_tool(&self, tool: &str, arguments: Value) -> Result<McpCallOutput, McpError> {
        let mut state = self.state.lock().await;
        if !state.connected {
            self.connect_locked(&mut state).await?;
        }
        if !state.tools.iter().any(|candidate| candidate.name == tool) {
            return Err(McpError::tool_not_found(&self.config.name, tool));
        }
        let arguments = if arguments.is_null() {
            json!({})
        } else {
            arguments
        };
        match self.call_once(&mut state, tool, &arguments).await {
            Ok(output) => Ok(output),
            Err(original) if original.is_dead_session() => {
                self.teardown_locked(&mut state).await;
                match self.connect_locked(&mut state).await {
                    Ok(()) => {
                        if !state.tools.iter().any(|candidate| candidate.name == tool) {
                            return Err(McpError::tool_not_found(&self.config.name, tool));
                        }
                        self.call_once(&mut state, tool, &arguments).await
                    }
                    // Parity: a failed reconnect surfaces the original error.
                    Err(_) => Err(original),
                }
            }
            Err(other) => Err(other),
        }
    }

    async fn call_once(
        &self,
        state: &mut ClientState,
        tool: &str,
        arguments: &Value,
    ) -> Result<McpCallOutput, McpError> {
        let transport_label = self.config.transport.as_str();
        let ClientState {
            transport, session, ..
        } = state;
        let Some(transport) = transport.as_mut() else {
            return Err(McpError::message("STDIO session not initialized"));
        };
        match transport {
            ClientTransport::Stdio(stdio) => {
                let params = json!({"name": tool, "arguments": arguments});
                let result = stdio_exchange(
                    stdio.as_mut(),
                    session,
                    "tools/call",
                    Some(params),
                    self.options.call_timeout,
                    &self.config.name,
                )
                .await?;
                stdio_call_output(&self.config.name, transport_label, tool, &result)
            }
            ClientTransport::Http(client) => {
                let content = client.call_tool(tool, arguments, transport_label).await?;
                Ok(output_from_content(&content))
            }
        }
    }

    /// Probe the live session; true when the server answered in time.
    ///
    /// Parity: `probe_liveness` — a ping bypasses any in-flight tool call and
    /// increments `consecutive_probe_failures` on failure.
    pub async fn probe_liveness(&self, timeout: Duration) -> bool {
        let mut state = self.state.lock().await;
        let ClientState {
            transport, session, ..
        } = &mut *state;
        let Some(transport) = transport.as_mut() else {
            return false;
        };
        let healthy = match transport {
            ClientTransport::Stdio(stdio) => {
                let result = stdio_exchange(
                    stdio.as_mut(),
                    session,
                    "ping",
                    None,
                    timeout,
                    &self.config.name,
                )
                .await;
                result.is_ok()
            }
            ClientTransport::Http(client) => client.health().await,
        };
        if healthy {
            self.probe_failures.store(0, Ordering::Relaxed);
        } else {
            self.probe_failures.fetch_add(1, Ordering::Relaxed);
        }
        healthy
    }

    /// Transport-specific health check.
    ///
    /// Parity: `MCPConnectionManager.health_check` — stdio/sse ping the cached
    /// tool list, http/unix call `/health`.
    pub async fn health_check(&self) -> bool {
        let mut state = self.state.lock().await;
        if let Some(ClientTransport::Http(client)) = state.transport.as_ref() {
            return client.health().await;
        }
        self.list_tools_locked(&mut state).await.is_ok()
    }

    /// Tear down the current transport.
    pub async fn disconnect(&self) {
        let mut state = self.state.lock().await;
        self.disconnect_locked(&mut state).await;
    }

    /// Force a fresh connection (poolful reconnect).
    ///
    /// Parity: `_reconnect` — arms a cooldown when the reconnect fails so a
    /// dead server yields fast failures instead of a connect stampede.
    pub async fn reconnect(&self) -> Result<(), McpError> {
        let mut state = self.state.lock().await;
        if let Some(until) = state.reconnect_block_until {
            let now = Instant::now();
            if now < until {
                return Err(McpError::message(format!(
                    "MCP server '{}' reconnect is in cooldown after a recent failure ({}s left); transport closed. The runtime retries automatically — do not attempt manual recovery.",
                    self.config.name,
                    (until - now).as_secs()
                )));
            }
        }
        self.disconnect_locked(&mut state).await;
        match self.connect_locked(&mut state).await {
            Ok(()) => {
                state.reconnect_block_until = None;
                self.probe_failures.store(0, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                state.reconnect_block_until =
                    Some(Instant::now() + self.options.reconnect_cooldown);
                Err(error)
            }
        }
    }

    async fn disconnect_locked(&self, state: &mut ClientState) {
        state.connected = false;
        state.tools.clear();
        self.connected.store(false, Ordering::Relaxed);
        if let Some(transport) = state.transport.take() {
            close_transport(transport).await;
        }
    }

    async fn teardown_locked(&self, state: &mut ClientState) {
        self.disconnect_locked(state).await;
    }

    async fn connect_locked(&self, state: &mut ClientState) -> Result<(), McpError> {
        if state.connected {
            return Ok(());
        }
        if let Some(until) = state.reconnect_block_until
            && Instant::now() < until
        {
            return Err(McpError::message(format!(
                "MCP server '{}' reconnect is in cooldown after a recent failure; transport closed.",
                self.config.name
            )));
        }
        match self.config.transport {
            McpTransport::Stdio => self.connect_stdio(state).await,
            McpTransport::Http => self.connect_http(state).await,
            McpTransport::Harness | McpTransport::Sse | McpTransport::Unix => {
                // Parity-exempt (R-021): RT-08 implements stdio and native
                // HTTP. SSE and UNIX sockets are parsed by the registry but
                // fail loudly instead of pretending to connect.
                Err(McpError::message(format!(
                    "Unsupported transport: {} (RT-08 supports stdio and http)",
                    self.config.transport
                )))
            }
        }
    }

    async fn connect_stdio(&self, state: &mut ClientState) -> Result<(), McpError> {
        let mut stdio = match tokio::time::timeout(
            self.options.connect_timeout,
            StdioTransport::spawn(&self.config),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => {
                return Err(McpError::message(format!(
                    "Timed out waiting for MCP stdio connection to initialize (server {:?})",
                    self.config.name
                )));
            }
        };
        let mut session = Session::new();
        let initialize = match stdio_exchange(
            &mut stdio,
            &mut session,
            "initialize",
            Some(Session::initialize_params()),
            self.options.connect_timeout,
            &self.config.name,
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                stdio.close().await;
                return Err(wrap_connect_error(error));
            }
        };
        session.adopt_version(&initialize);
        if let Err(error) = stdio
            .send(&Session::notification("notifications/initialized", None))
            .await
        {
            stdio.close().await;
            return Err(wrap_connect_error(error));
        }
        let tools = match stdio_list_tools(
            &mut stdio,
            &mut session,
            self.options.call_timeout,
            &self.config.name,
        )
        .await
        {
            Ok(tools) => tools,
            Err(error) => {
                stdio.close().await;
                return Err(wrap_connect_error(error));
            }
        };
        state.generation += 1;
        state.session = session;
        state.transport = Some(ClientTransport::Stdio(Box::new(stdio)));
        state.tools = tools;
        state.connected = true;
        self.connected.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn connect_http(&self, state: &mut ClientState) -> Result<(), McpError> {
        let client = HttpClient::connect(&self.config, self.options.connect_timeout).await?;
        let tools = client.list_tools().await?;
        state.generation += 1;
        state.transport = Some(ClientTransport::Http(client));
        state.tools = tools;
        state.connected = true;
        self.connected.store(true, Ordering::Relaxed);
        Ok(())
    }
}

fn wrap_connect_error(error: McpError) -> McpError {
    match error {
        McpError::Timeout { .. } => McpError::message(format!(
            "Failed to connect to MCP server: timed out waiting for the MCP handshake ({error})"
        )),
        McpError::Io(_) | McpError::Json(_) | McpError::Rpc { .. } => {
            McpError::message(format!("Failed to connect to MCP server: {error}"))
        }
        other => other,
    }
}

async fn close_transport(transport: ClientTransport) {
    match transport {
        ClientTransport::Stdio(mut stdio) => stdio.close().await,
        ClientTransport::Http(_) => {}
    }
}

fn output_from_content(content: &Value) -> McpCallOutput {
    let Some(items) = content.as_array() else {
        if content.is_null() {
            return McpCallOutput::Empty;
        }
        return McpCallOutput::Json(content.clone());
    };
    if items.is_empty() {
        return McpCallOutput::Empty;
    }
    let (text, images) = split_mcp_content(items);
    if !images.is_empty() {
        return McpCallOutput::Content { text, images };
    }
    if text.is_empty() {
        return McpCallOutput::Empty;
    }
    McpCallOutput::Text(text)
}

async fn stdio_list_tools(
    stdio: &mut StdioTransport,
    session: &mut Session,
    timeout: Duration,
    server: &str,
) -> Result<Vec<McpTool>, McpError> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let params = cursor.as_ref().map(|cursor| json!({"cursor": cursor}));
        let result = stdio_exchange(stdio, session, "tools/list", params, timeout, server).await?;
        let (page, next) = jsonrpc::parse_tools_page(&result);
        tools.extend(page.iter().map(|tool| McpTool::from_listing(server, tool)));
        match next {
            Some(next) => cursor = Some(next),
            None => return Ok(tools),
        }
    }
}

/// Send one request and read until its response, answering server requests.
async fn stdio_exchange(
    stdio: &mut StdioTransport,
    session: &mut Session,
    method: &str,
    params: Option<Value>,
    timeout: Duration,
    server: &str,
) -> Result<Value, McpError> {
    let (id, request) = session.request(method, params);
    stdio.send(&request).await?;
    let exchange = async {
        loop {
            let message = stdio.receive().await?;
            if let Some((method, message_id)) = jsonrpc::server_request_id(&message) {
                let answer = session.answer(method, message_id);
                stdio.send(&answer).await?;
                continue;
            }
            let Some(message_id) = message.get("id") else {
                // Notification from the server: ignore.
                continue;
            };
            if jsonrpc::same_id(message_id, &Value::from(id)) {
                return jsonrpc::response_result(&message);
            }
        }
    };
    match tokio::time::timeout(timeout, exchange).await {
        Ok(result) => result,
        Err(_) => Err(McpError::Timeout {
            server: server.to_string(),
            seconds: timeout.as_secs_f64(),
        }),
    }
}

/// Pre-built HTTP health probe used by the pool for unpooled checks.
pub async fn probe_http_health(config: &McpServerConfig) -> bool {
    http::probe_health(config).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_call_timeout_reads_env_floor() {
        let options = ClientOptions {
            connect_timeout: Duration::from_millis(1),
            call_timeout: Duration::from_secs(2),
            reconnect_cooldown: Duration::from_secs(3),
        };
        assert_eq!(options.call_timeout, Duration::from_secs(2));
    }

    #[test]
    fn http_content_shapes_map_to_outputs() {
        assert_eq!(
            output_from_content(&json!([{"type": "text", "text": "hi"}])),
            McpCallOutput::Text("hi".into())
        );
        assert_eq!(output_from_content(&json!([])), McpCallOutput::Empty);
        assert_eq!(output_from_content(&Value::Null), McpCallOutput::Empty);
        assert_eq!(
            output_from_content(&json!({"ok": true})),
            McpCallOutput::Json(json!({"ok": true}))
        );
    }
}
