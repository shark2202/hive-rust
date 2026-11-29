//! Native HTTP transport: JSON-RPC over `POST /mcp/v1` plus `GET /health`.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_client.py::_connect_http`,
//! `_list_tools_http`, `_call_tool_http`,
//! `mcp_connection_manager.py::health_check` (http branch).
//!
//! The Python client uses `httpx.Client(base_url=config.url)`. URLs are
//! joined the same way here: the server path is appended to the configured
//! base (trailing slashes collapsed).

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::config::McpServerConfig;
use crate::error::McpError;
use crate::tools::{McpTool, split_mcp_content};

/// Default request timeout (Python `httpx.Client(timeout=30.0)`).
pub const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Health-probe timeout (Python `httpx.Client(timeout=5.0)`).
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);

/// One HTTP-backed MCP connection.
pub struct HttpClient {
    name: String,
    base: String,
    client: reqwest::Client,
}

fn join(base: &str, path: &str) -> String {
    format!("{}{path}", base.trim_end_matches('/'))
}

fn headers_map(headers: &BTreeMap<String, String>) -> Result<HeaderMap, McpError> {
    let mut map = HeaderMap::new();
    for (key, value) in headers {
        let name = HeaderName::from_bytes(key.as_bytes())
            .map_err(|err| McpError::message(format!("invalid header name '{key}': {err}")))?;
        let value = HeaderValue::from_str(value)
            .map_err(|err| McpError::message(format!("invalid header value for '{key}': {err}")))?;
        map.insert(name, value);
    }
    Ok(map)
}

fn transport_label(config: &McpServerConfig) -> &'static str {
    config.transport.as_str()
}

impl HttpClient {
    /// Build the client and perform the best-effort startup health probe.
    ///
    /// Parity: a failed `/health` probe is a warning upstream, not a connect
    /// failure — the server may not expose the endpoint.
    pub async fn connect(config: &McpServerConfig, timeout: Duration) -> Result<Self, McpError> {
        let Some(base) = config.url.as_deref().filter(|url| !url.is_empty()) else {
            return Err(McpError::message("url is required for HTTP transport"));
        };
        let headers = headers_map(&config.headers)?;
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .default_headers(headers)
            .build()
            .map_err(|err| McpError::message(format!("Failed to connect to MCP server: {err}")))?;
        let http = Self {
            name: config.name.clone(),
            base: base.to_string(),
            client,
        };
        let _ = http.health().await;
        Ok(http)
    }

    /// The configured base URL.
    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// `GET /health`, true on a 2xx answer.
    pub async fn health(&self) -> bool {
        match self.client.get(join(&self.base, "/health")).send().await {
            Ok(response) => response.status().is_success(),
            Err(_) => false,
        }
    }

    /// `tools/list` over HTTP.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, McpError> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {},
        });
        let value = self.post(body, "list tools").await?;
        if let Some(error) = value.get("error") {
            return Err(McpError::message(format!("MCP error: {error}")));
        }
        let tools = value
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(tools
            .iter()
            .map(|tool| McpTool::from_listing(&self.name, tool))
            .collect())
    }

    /// `tools/call` over HTTP; returns the result's `content` value.
    pub async fn call_tool(
        &self,
        tool: &str,
        arguments: &Value,
        transport: &str,
    ) -> Result<Value, McpError> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        });
        let value = self
            .post(body, "call tool")
            .await
            .map_err(|err| match err {
                McpError::Message(text) => McpError::message(format!(
                    "[Server: {}] [Transport: {transport}] Failed to call tool via HTTP: Tool '{tool}' failed: {text}",
                    self.name
                )),
                other => other,
            })?;
        if let Some(error) = value.get("error") {
            return Err(McpError::message(format!(
                "[Server: {}] [Transport: {transport}] Tool '{tool}' failed: {error}",
                self.name
            )));
        }
        Ok(value
            .get("result")
            .and_then(|result| result.get("content"))
            .cloned()
            .unwrap_or_else(|| json!([])))
    }

    async fn post(&self, body: Value, action: &str) -> Result<Value, McpError> {
        let response = self
            .client
            .post(join(&self.base, "/mcp/v1"))
            .json(&body)
            .send()
            .await
            .map_err(|err| McpError::message(format!("Failed to {action} via HTTP: {err}")))?;
        let response = response
            .error_for_status()
            .map_err(|err| McpError::message(format!("Failed to {action} via HTTP: {err}")))?;
        response
            .json::<Value>()
            .await
            .map_err(|err| McpError::message(format!("Failed to {action} via HTTP: {err}")))
    }

    /// Convert an HTTP `content` value into joined text and image blocks.
    pub fn split_content(content: &Value) -> (String, Vec<Value>) {
        content
            .as_array()
            .map(|items| split_mcp_content(items))
            .unwrap_or_default()
    }
}

/// Probe a server's `/health` endpoint without a pooled client.
pub async fn probe_health(config: &McpServerConfig) -> bool {
    let Some(base) = config.url.as_deref().filter(|url| !url.is_empty()) else {
        return false;
    };
    let Ok(headers) = headers_map(&config.headers) else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(HEALTH_TIMEOUT)
        .default_headers(headers)
        .build()
    else {
        return false;
    };
    client
        .get(join(base, "/health"))
        .send()
        .await
        .map(|response| response.status().is_success())
        .unwrap_or(false)
}

/// Label used in transport error text.
pub fn label(config: &McpServerConfig) -> &'static str {
    transport_label(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_join_collapses_trailing_slash() {
        assert_eq!(join("http://h:1", "/mcp/v1"), "http://h:1/mcp/v1");
        assert_eq!(join("http://h:1/", "/mcp/v1"), "http://h:1/mcp/v1");
        assert_eq!(join("http://h:1/api/", "/health"), "http://h:1/api/health");
    }

    #[test]
    fn header_map_rejects_bad_names() {
        let mut headers = BTreeMap::new();
        headers.insert("bad header".into(), "x".into());
        assert!(headers_map(&headers).is_err());
    }
}
