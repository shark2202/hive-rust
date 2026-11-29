//! MCP server connection configuration.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_client.py::MCPServerConfig`,
//! `mcp_registry.py::_manifest_to_server_config`,
//! `_server_config_to_dict`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Where a server is reached from.
///
/// `harness` marks an in-process tool group (`hive_tools`,
/// `terminal-tools`, ...); it is synthesized by the resolver and never
/// connected to.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    /// Child process speaking JSON-RPC over stdin/stdout.
    #[default]
    Stdio,
    /// JSON-RPC over HTTP.
    Http,
    /// HTTP over a UNIX domain socket.
    Unix,
    /// Server-sent-events MCP transport.
    Sse,
    /// In-process harness tool group.
    Harness,
}

impl McpTransport {
    /// The wire name used in manifests and entry files.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Unix => "unix",
            Self::Sse => "sse",
            Self::Harness => "harness",
        }
    }

    /// Parse a manifest transport value.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "stdio" => Some(Self::Stdio),
            "http" => Some(Self::Http),
            "unix" => Some(Self::Unix),
            "sse" => Some(Self::Sse),
            "harness" => Some(Self::Harness),
            _ => None,
        }
    }
}

impl std::fmt::Display for McpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How to connect to one MCP server.
///
/// Parity: `MCPServerConfig`. Field defaults match the dataclass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpServerConfig {
    /// Server name, unique within the registry.
    pub name: String,
    /// Transport kind.
    pub transport: McpTransport,
    /// Executable for stdio.
    pub command: Option<String>,
    /// Arguments for stdio.
    pub args: Vec<String>,
    /// Extra environment for stdio (inherited env is merged on spawn).
    pub env: BTreeMap<String, String>,
    /// Working directory for stdio.
    pub cwd: Option<String>,
    /// Base URL for http/unix/sse.
    pub url: Option<String>,
    /// Extra HTTP headers.
    pub headers: BTreeMap<String, String>,
    /// UNIX socket path for unix transport.
    pub socket_path: Option<String>,
    /// Human description.
    pub description: String,
}

fn nullable(text: &Option<String>) -> Value {
    text.clone().map(Value::String).unwrap_or(Value::Null)
}

fn string_map(map: &BTreeMap<String, String>) -> Value {
    let mut out = Map::new();
    for (key, value) in map {
        out.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(out)
}

impl McpServerConfig {
    /// Build a config with the given name and transport, everything else
    /// empty.
    pub fn new(name: impl Into<String>, transport: McpTransport) -> Self {
        Self {
            name: name.into(),
            transport,
            ..Self::default()
        }
    }

    /// The plain object handed to `ToolRegistry.register_mcp_server`.
    ///
    /// Parity: `_server_config_to_dict` (all keys present, absent optional
    /// values become `null`).
    pub fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "transport": self.transport.as_str(),
            "command": nullable(&self.command),
            "args": self.args,
            "env": string_map(&self.env),
            "cwd": nullable(&self.cwd),
            "url": nullable(&self.url),
            "headers": string_map(&self.headers),
            "socket_path": nullable(&self.socket_path),
            "description": self.description,
        })
    }
}

/// Merge `overrides` on top of `base` (overrides win).
///
/// Parity: the `{**base, **overrides}` merges in
/// `_manifest_to_server_config`.
pub fn merge_maps(
    base: &BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = base.clone();
    for (key, value) in overrides {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

/// Read a JSON object's string map, ignoring non-string values.
///
/// Python's `dict(**)` keeps `str` keys; a non-string value would break the
/// dataclass, so values are coerced with `str()` where upstream subscripts
/// them. We keep only strings and `null`-drop others; callers pass manifests
/// that the CLI wrote.
pub fn string_map_from(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(Value::Object(map)) = value {
        for (key, item) in map {
            if let Some(text) = item.as_str() {
                out.insert(key.clone(), text.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_to_value_has_every_key() {
        let mut config = McpServerConfig::new("srv", McpTransport::Stdio);
        config.command = Some("python".into());
        config.args = vec!["-m".into(), "srv".into()];
        config.env.insert("TOKEN".into(), "x".into());
        config.description = "demo".into();
        let value = config.to_value();
        for key in [
            "name",
            "transport",
            "command",
            "args",
            "env",
            "cwd",
            "url",
            "headers",
            "socket_path",
            "description",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        assert_eq!(value["cwd"], Value::Null);
        assert_eq!(value["transport"], "stdio");
        assert_eq!(value["env"]["TOKEN"], "x");
    }

    #[test]
    fn override_merge_prefers_overrides() {
        let mut base = BTreeMap::new();
        base.insert("A".into(), "1".into());
        base.insert("B".into(), "2".into());
        let mut overrides = BTreeMap::new();
        overrides.insert("B".into(), "3".into());
        overrides.insert("C".into(), "4".into());
        let merged = merge_maps(&base, &overrides);
        assert_eq!(merged["A"], "1");
        assert_eq!(merged["B"], "3");
        assert_eq!(merged["C"], "4");
    }

    #[test]
    fn transport_names_roundtrip() {
        for transport in [
            McpTransport::Stdio,
            McpTransport::Http,
            McpTransport::Unix,
            McpTransport::Sse,
            McpTransport::Harness,
        ] {
            assert_eq!(McpTransport::parse(transport.as_str()), Some(transport));
        }
        assert_eq!(McpTransport::parse("websocket"), None);
    }
}
