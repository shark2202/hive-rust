//! JSON-RPC 2.0 messages and the MCP session handshake.
//!
//! Trace: RT-08. Reference: `go_hive/go-hive/internal/mcpregistry/nativecli/
//! jsonrpc.go`. The Python client uses the MCP SDK; this port reproduces the
//! messages the SDK puts on the wire.

use serde_json::{Map, Value};

use crate::error::McpError;

/// MCP revision this client offers; the server's answer wins.
pub const PROTOCOL_VERSION: &str = "2025-11-25";

/// Client name reported in `clientInfo`.
pub const CLIENT_NAME: &str = "mcp2cli";

/// Client version reported in `clientInfo` (the mcp2cli release reproduced).
pub const CLIENT_VERSION: &str = "3.8.0";

fn object(entries: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

/// State for one initialized MCP session.
#[derive(Clone, Debug)]
pub struct Session {
    next_id: i64,
    roots: Vec<String>,
    /// Revision the server answered with (empty until initialized).
    pub version: String,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    /// A fresh session with no roots advertised.
    pub fn new() -> Self {
        Self {
            next_id: 0,
            roots: Vec::new(),
            version: String::new(),
        }
    }

    /// A session advertising the given `roots` to the server.
    pub fn with_roots(roots: Vec<String>) -> Self {
        Self {
            next_id: 0,
            roots,
            version: String::new(),
        }
    }

    /// Allocate the next request id and build the request object.
    pub fn request(&mut self, method: &str, params: Option<Value>) -> (i64, Value) {
        self.next_id += 1;
        let id = self.next_id;
        let mut entries = vec![
            ("jsonrpc", Value::String("2.0".into())),
            ("id", Value::from(id)),
            ("method", Value::String(method.into())),
        ];
        if let Some(params) = params {
            entries.push(("params", params));
        }
        (id, object(entries))
    }

    /// Build a notification (no id, no response expected).
    pub fn notification(method: &str, params: Option<Value>) -> Value {
        let mut entries = vec![
            ("jsonrpc", Value::String("2.0".into())),
            ("method", Value::String(method.into())),
        ];
        if let Some(params) = params {
            entries.push(("params", params));
        }
        object(entries)
    }

    /// Parameters for the `initialize` request.
    pub fn initialize_params() -> Value {
        object(vec![
            ("protocolVersion", Value::String(PROTOCOL_VERSION.into())),
            ("capabilities", object(vec![])),
            (
                "clientInfo",
                object(vec![
                    ("name", Value::String(CLIENT_NAME.into())),
                    ("version", Value::String(CLIENT_VERSION.into())),
                ]),
            ),
        ])
    }

    /// Record the protocol version the server answered with.
    pub fn adopt_version(&mut self, result: &Value) {
        if let Some(version) = result.get("protocolVersion").and_then(Value::as_str) {
            self.version = version.to_string();
        }
    }

    /// Reply to a server-initiated request (`roots/list`, `ping`, anything
    /// else gets `-32601`).
    pub fn answer(&self, method: &str, id: &Value) -> Value {
        match method {
            "roots/list" => {
                let roots: Vec<Value> = self
                    .roots
                    .iter()
                    .map(|uri| {
                        object(vec![
                            ("uri", Value::String(uri.clone())),
                            ("name", Value::String(root_name(uri))),
                        ])
                    })
                    .collect();
                object(vec![
                    ("jsonrpc", Value::String("2.0".into())),
                    ("id", id.clone()),
                    ("result", object(vec![("roots", Value::Array(roots))])),
                ])
            }
            "ping" => object(vec![
                ("jsonrpc", Value::String("2.0".into())),
                ("id", id.clone()),
                ("result", object(vec![])),
            ]),
            other => object(vec![
                ("jsonrpc", Value::String("2.0".into())),
                ("id", id.clone()),
                (
                    "error",
                    object(vec![
                        ("code", Value::from(-32601)),
                        (
                            "message",
                            Value::String(format!("Method not found: {other}")),
                        ),
                    ]),
                ),
            ]),
        }
    }
}

fn root_name(uri: &str) -> String {
    let trimmed = uri.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

/// Extract `result` from a response, or map its `error` object.
pub fn response_result(response: &Value) -> Result<Value, McpError> {
    if let Some(error) = response.get("error") {
        return Err(parse_rpc_error(error));
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

/// Turn a JSON-RPC error object into an error.
///
/// Parity: `nativecli.decodeRPCError` (message wins, else
/// `JSON-RPC error N`).
pub fn parse_rpc_error(value: &Value) -> McpError {
    let code = value.get("code").and_then(Value::as_i64).unwrap_or(0);
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("JSON-RPC error {code}"));
    McpError::Rpc { code, message }
}

/// Whether a message is a server-initiated request (has both `method` and
/// `id`).
pub fn server_request_id(message: &Value) -> Option<(&str, &Value)> {
    let method = message.get("method").and_then(Value::as_str)?;
    let id = message.get("id")?;
    Some((method, id))
}

/// Compare a response id with the request id, tolerating numeric/string
/// forms.
///
/// Parity: `nativecli.sameRPCID`.
pub fn same_id(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.to_string() == b.to_string(),
        (Value::String(a), Value::Number(b)) => *a == b.to_string(),
        (Value::Number(a), Value::String(b)) => a.to_string() == *b,
        _ => left == right,
    }
}

/// Parse a `tools/list` page into tool objects, returning the next cursor.
pub fn parse_tools_page(result: &Value) -> (Vec<Value>, Option<String>) {
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cursor = result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    (tools, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_ids_increment_and_shape_is_ordered() {
        let mut session = Session::new();
        let (first, request) = session.request("tools/list", None);
        let (second, _) = session.request("tools/call", Some(json!({"name": "x"})));
        assert_eq!(first, 1);
        assert_eq!(second, 2);
        let keys: Vec<&str> = request
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["jsonrpc", "id", "method"]);
        assert_eq!(request["jsonrpc"], "2.0");
    }

    #[test]
    fn server_requests_are_answered() {
        let session = Session::with_roots(vec!["file:///tmp/work".into()]);
        let ping = session.answer("ping", &json!(7));
        assert_eq!(ping["result"], json!({}));
        let roots = session.answer("roots/list", &json!(8));
        assert_eq!(roots["result"]["roots"][0]["name"], "work");
        let unknown = session.answer("sampling/createMessage", &json!(9));
        assert_eq!(unknown["error"]["code"], -32601);
        assert_eq!(
            unknown["error"]["message"],
            "Method not found: sampling/createMessage"
        );
    }

    #[test]
    fn errors_and_results_decode() {
        let error = parse_rpc_error(&json!({"code": -32602, "message": "bad params"}));
        assert_eq!(error.to_string(), "bad params");
        let bare = parse_rpc_error(&json!({"code": -1}));
        assert_eq!(bare.to_string(), "JSON-RPC error -1");
        assert_eq!(
            response_result(&json!({"result": {"ok": true}})).unwrap(),
            json!({"ok": true})
        );
        assert!(response_result(&json!({"error": {"code": 1, "message": "no"}})).is_err());
    }

    #[test]
    fn id_comparison_tolerates_number_and_string() {
        assert!(same_id(&json!(3), &json!(3)));
        assert!(same_id(&json!("3"), &json!(3)));
        assert!(!same_id(&json!(3), &json!(4)));
    }

    #[test]
    fn tools_page_reports_cursor() {
        let (tools, cursor) = parse_tools_page(&json!({
            "tools": [{"name": "a"}],
            "nextCursor": "p2"
        }));
        assert_eq!(tools.len(), 1);
        assert_eq!(cursor.as_deref(), Some("p2"));
        let (_, empty) = parse_tools_page(&json!({"tools": []}));
        assert_eq!(empty, None);
    }
}
