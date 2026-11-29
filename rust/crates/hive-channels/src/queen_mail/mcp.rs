//! The `hive` MCP server a Claude Code queen's runs get, and the
//! `/api/queen-mail/...` route bodies.
//!
//! Parity: `framework/server/queen_mail_mcp.py` (`list_queens`,
//! `message_queen`, `_call`) and the two handlers in
//! `framework/server/queen_mail.py` (`handle_queens`, `handle_letter`).
//! The transport is a trait seam: this module builds request paths/bodies and
//! maps responses to statuses; it never performs a request (R-020).

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::engine::{QueenMail, SentLetter};
use crate::config::Contact;
use crate::error::QueenMailError;
use crate::output::python_str;

/// The MCP server's name (`FastMCP("hive")`).
pub const MCP_SERVER_NAME: &str = "hive";
/// The tools' request timeout (`_TIMEOUT_S`).
pub const MCP_TIMEOUT_SECS: u64 = 180;
/// `GET /api/queen-mail/queens`.
pub const QUEENS_PATH: &str = "/api/queen-mail/queens";
/// `POST /api/queen-mail/letters`.
pub const LETTERS_PATH: &str = "/api/queen-mail/letters";
/// The `list_queens` tool name.
pub const TOOL_LIST_QUEENS: &str = "list_queens";
/// The `message_queen` tool name.
pub const TOOL_MESSAGE_QUEEN: &str = "message_queen";
/// The environment variable naming the server address.
pub const ENV_URL: &str = "HIVE_QUEEN_MAIL_URL";
/// The environment variable carrying the conversation's token.
pub const ENV_TOKEN: &str = "HIVE_QUEEN_MAIL_TOKEN";
/// The environment variable naming the conversation the tool writes from.
pub const ENV_FROM: &str = "HIVE_QUEEN_MAIL_FROM";

/// One MCP tool definition (name + docstring).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolDefinition {
    /// Tool name.
    pub name: &'static str,
    /// The docstring Claude Code shows.
    pub description: &'static str,
}

/// The two tools the server exposes.
pub const TOOL_DEFINITIONS: [ToolDefinition; 2] = [
    ToolDefinition {
        name: TOOL_LIST_QUEENS,
        description: "The other queens you can write to with message_queen: each one's id, name and title.",
    },
    ToolDefinition {
        name: TOOL_MESSAGE_QUEEN,
        description: "Write to another queen. It returns at once; her answer arrives later as a new \
message in this conversation, \"[Name(queen_id)]: ...\". She can't see your conversation, so say what she \
needs to know.\nReturns {sent, to, depth}, or {error} (no such queen, today's limit reached, or the chain \
of letters that led here is too long).",
    },
];

/// `urllib.parse.urlencode` for one value: unreserved characters stay, a space
/// becomes `+`, everything else is uppercase percent-encoded UTF-8 bytes.
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The `list_queens` request path (`"/api/queen-mail/queens?from=<ref>"`).
pub fn queens_path(from: &str) -> String {
    format!("{QUEENS_PATH}?from={}", percent_encode(from))
}

/// The `message_queen` request body `{from, to, message}`.
pub fn letter_body(from: &str, to: &str, message: &str) -> Value {
    json!({"from": from, "to": to, "message": message})
}

/// Python's `_call` fallback for an HTTP error with no JSON body.
pub fn http_error_body(status: u16, body: Option<Value>) -> Value {
    body.unwrap_or_else(|| json!({"error": format!("Hive answered {status}")}))
}

/// Python's `_call` fallback for a transport failure.
pub fn unreachable_error(error: &str) -> Value {
    json!({"error": format!("Can't reach Hive: {error}")})
}

/// One route's status code and JSON body.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MailRouteResponse {
    /// HTTP status code.
    pub status: u16,
    /// JSON body.
    pub body: Value,
}

impl MailRouteResponse {
    fn new(status: u16, body: Value) -> Self {
        Self { status, body }
    }
}

/// `GET /api/queen-mail/queens`: authorize the conversation's token, then list
/// the queens it may write to.
///
/// Parity: `queen_mail.py::handle_queens`.
pub fn queens_route(
    from: &str,
    token: &str,
    mail: &QueenMail,
    queen_of: &dyn Fn(&str) -> Option<String>,
) -> MailRouteResponse {
    if !mail.authorizes(from, token) {
        return MailRouteResponse::new(401, json!({"error": "unauthorized"}));
    }
    let Some(queen) = queen_of(from) else {
        return MailRouteResponse::new(
            404,
            json!({"error": "This conversation isn't known to Hive"}),
        );
    };
    let queens: Vec<Contact> = mail.correspondents(Some(&queen));
    MailRouteResponse::new(200, json!({"queens": queens}))
}

fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `str(body.get(key) or "")`: every falsey JSON value becomes the empty string.
fn body_text(object: &Map<String, Value>, key: &str) -> String {
    match object.get(key) {
        None => String::new(),
        Some(value) if !json_truthy(value) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => python_str(other),
    }
}

/// Parse a `POST /api/queen-mail/letters` body into its `(from, to, message)`
/// fields, mapping the two JSON refusals to their route responses.
///
/// Parity: `queen_mail.py::handle_letter`'s body checks.
pub fn parse_letter_request(body: &str) -> Result<(String, String, String), MailRouteResponse> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| MailRouteResponse::new(400, json!({"error": "The body isn't JSON"})))?;
    let Some(object) = value.as_object() else {
        return Err(MailRouteResponse::new(
            400,
            json!({"error": "The body must be a JSON object"}),
        ));
    };
    Ok((
        body_text(object, "from"),
        body_text(object, "to"),
        body_text(object, "message"),
    ))
}

/// Map the authorization and `message_queen` result onto the route response.
///
/// Parity: `queen_mail.py::handle_letter` (`401` / `400` / the sent object).
pub fn letter_route_response(
    authorized: bool,
    result: Result<SentLetter, QueenMailError>,
) -> MailRouteResponse {
    if !authorized {
        return MailRouteResponse::new(401, json!({"error": "unauthorized"}));
    }
    match result {
        Ok(sent) => MailRouteResponse::new(200, json!(sent)),
        Err(error) => MailRouteResponse::new(400, json!({"error": error.message})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use async_trait::async_trait;

    use crate::config::{QueenMailConfig, queen_mail_config};
    use crate::directory::QueenDirectory;
    use crate::error::ChannelError;
    use crate::queen_mail::engine::MailDelivery;
    use crate::queen_mail::store::{InMemoryMailStore, MailStore};

    struct EmptyDirectory;

    impl QueenDirectory for EmptyDirectory {
        fn list(&self) -> Vec<Contact> {
            Vec::new()
        }
        fn name_of(&self, queen_id: &str) -> String {
            queen_id.to_string()
        }
    }

    struct NoopDelivery;

    #[async_trait]
    impl MailDelivery for NoopDelivery {
        async fn deliver_letter(
            &self,
            _to_queen: &str,
            _writer: &str,
            _from_ref: &str,
            _name: &str,
            _letter: &str,
            _display_text: &str,
            _correlation_id: &str,
        ) -> Result<String, ChannelError> {
            Ok("s".to_string())
        }

        async fn deliver_reply(
            &self,
            _writer: &str,
            reply_to: &str,
            _letter: &str,
            _display_text: &str,
            _correlation_id: &str,
        ) -> Result<String, ChannelError> {
            Ok(reply_to.to_string())
        }

        fn deliver_to_claude(
            &self,
            _to_queen: &str,
            _writer: &str,
            _from_ref: &str,
            _letter: &str,
            _hop: &str,
            _depth: i64,
        ) -> Result<String, ChannelError> {
            Ok("claude_code:q:s".to_string())
        }

        fn deliver_reply_to_claude(
            &self,
            _to_ref: &str,
            _letter: &str,
            _hop: &str,
            _depth: i64,
        ) -> Result<bool, ChannelError> {
            Ok(true)
        }
    }

    fn mail() -> QueenMail {
        let config: QueenMailConfig = queen_mail_config(&json!({
            "queen_mail": {
                "enabled": true,
                "claude_code": {
                    "claude_helper": {"name": "Claude"},
                    "claude_other": {"name": "Other"}
                }
            }
        }));
        QueenMail::with_secret(
            config,
            Arc::new(EmptyDirectory),
            Arc::new(NoopDelivery),
            Arc::new(InMemoryMailStore::new()) as Arc<dyn MailStore>,
            [9u8; 32],
        )
    }

    #[test]
    fn tool_definitions_match_the_mcp_server() {
        assert_eq!(TOOL_DEFINITIONS.len(), 2);
        assert_eq!(TOOL_DEFINITIONS[0].name, "list_queens");
        assert!(
            TOOL_DEFINITIONS[0]
                .description
                .starts_with("The other queens")
        );
        assert_eq!(TOOL_DEFINITIONS[1].name, "message_queen");
        assert!(
            TOOL_DEFINITIONS[1]
                .description
                .contains("Returns {sent, to, depth}")
        );
        assert_eq!(MCP_SERVER_NAME, "hive");
        assert_eq!(MCP_TIMEOUT_SECS, 180);
    }

    #[test]
    fn paths_are_urlencoded_like_urlencode() {
        assert_eq!(
            queens_path("claude_code:claude_helper:s-1"),
            "/api/queen-mail/queens?from=claude_code%3Aclaude_helper%3As-1"
        );
        assert_eq!(percent_encode("a b/女王"), "a+b%2F%E5%A5%B3%E7%8E%8B");
        assert_eq!(queens_path(""), "/api/queen-mail/queens?from=");
    }

    #[test]
    fn request_bodies_and_transport_fallbacks() {
        assert_eq!(
            letter_body("ref", "queen_sales", "你好"),
            json!({"from": "ref", "to": "queen_sales", "message": "你好"})
        );
        assert_eq!(
            http_error_body(503, None),
            json!({"error": "Hive answered 503"})
        );
        assert_eq!(
            http_error_body(400, Some(json!({"error": "unauthorized"}))),
            json!({"error": "unauthorized"})
        );
        assert_eq!(
            unreachable_error("connection refused"),
            json!({"error": "Can't reach Hive: connection refused"})
        );
    }

    #[test]
    fn letter_request_parsing_maps_json_refusals() {
        let error = parse_letter_request("not json").unwrap_err();
        assert_eq!(error.status, 400);
        assert_eq!(error.body, json!({"error": "The body isn't JSON"}));

        let error = parse_letter_request("[]").unwrap_err();
        assert_eq!(error.status, 400);
        assert_eq!(
            error.body,
            json!({"error": "The body must be a JSON object"})
        );

        let (from, to, message) =
            parse_letter_request(r#"{"from":"ref","to":"queen_sales","message":"你好"}"#).unwrap();
        assert_eq!(from, "ref");
        assert_eq!(to, "queen_sales");
        assert_eq!(message, "你好");
        // Missing fields read as ""; a non-string message is str()-ed.
        let (from, to, message) = parse_letter_request(r#"{"message":42}"#).unwrap();
        assert_eq!(from, "");
        assert_eq!(to, "");
        assert_eq!(message, "42");
        // Every falsey value becomes "" (`str(x or "")`), not "0"/"[]".
        for body in [
            r#"{"message":0}"#,
            r#"{"message":false}"#,
            r#"{"message":[]}"#,
            r#"{"message":{}}"#,
            r#"{"message":null}"#,
        ] {
            let (_, _, message) = parse_letter_request(body).unwrap();
            assert_eq!(message, "", "body {body}");
        }
    }

    #[test]
    fn queens_route_enforces_token_and_unknown_conversations() {
        let mail = mail();
        let reference = "claude_code:claude_helper:s-1";
        let token = mail.token_for(reference);
        let known = |from: &str| {
            (from == "claude_code:claude_helper:s-1").then(|| "claude_helper".to_string())
        };

        let response = queens_route(reference, "wrong", &mail, &known);
        assert_eq!(response.status, 401);
        assert_eq!(response.body, json!({"error": "unauthorized"}));

        let response = queens_route(reference, &token, &mail, &|_| None);
        assert_eq!(response.status, 404);
        assert_eq!(
            response.body,
            json!({"error": "This conversation isn't known to Hive"})
        );

        let response = queens_route(reference, &token, &mail, &known);
        assert_eq!(response.status, 200);
        assert_eq!(
            response.body,
            json!({"queens": [{"id": "claude_other", "name": "Other", "title": "Claude Code"}]})
        );
    }

    #[test]
    fn letter_route_maps_auth_and_send_results() {
        let sent = SentLetter {
            sent: "hop_000000000001".into(),
            to: "queen_sales".into(),
            depth: 2,
        };
        let response = letter_route_response(true, Ok(sent.clone()));
        assert_eq!(response.status, 200);
        assert_eq!(
            response.body,
            json!({"sent": "hop_000000000001", "to": "queen_sales", "depth": 2})
        );

        let response = letter_route_response(false, Ok(sent.clone()));
        assert_eq!(response.status, 401);
        assert_eq!(response.body, json!({"error": "unauthorized"}));

        let response =
            letter_route_response(true, Err(QueenMailError::new("The message is empty")));
        assert_eq!(response.status, 400);
        assert_eq!(response.body, json!({"error": "The message is empty"}));
    }
}
