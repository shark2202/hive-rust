//! Errors shared by the channel host, the wire protocol and queen mail.
//!
//! Parity: `framework/server/channels.py::ChannelError` (a `RuntimeError`
//! raised when a queen session can't take a channel's message) and
//! `framework/server/queen_mail.py::QueenMailError` (a letter that can't be
//! sent, with the message shown to the queen who tried).
//!
//! The wire layer maps each refusal onto a JSON-RPC error whose `data.kind`
//! names the condition, so a plugin never string-matches:
//! `go_hive/contracts/channel-plugin-protocol.json` (`errors`,
//! `error_kinds`).

use std::fmt;

/// Reserved JSON-RPC error code (`invalid_request`).
pub const CODE_INVALID_REQUEST: i64 = -32600;
/// JSON-RPC `method_not_found`.
pub const CODE_METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC `invalid_params`; also the code the host uses for parameter
/// errors and an unsupported method.
pub const CODE_INVALID_PARAMS: i64 = -32602;
/// JSON-RPC `internal_error`.
pub const CODE_INTERNAL: i64 = -32603;
/// The host's unified code for session/queen refusals.
pub const CODE_CHANNEL_ERROR: i64 = -32000;

/// The `data.kind` of a failed plugin request.
///
/// Parity: `channel-plugin-protocol.json::error_kinds`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ErrorKind {
    /// The queen profile id does not exist.
    NoQueen,
    /// The session does not exist or cannot be resumed.
    NoSession,
    /// The session spawned a colony and is locked.
    SessionLocked,
    /// The queen cannot be started.
    QueenUnavailable,
    /// Bad parameters, an oversized/invalid image, an unknown method, or
    /// "nothing to send".
    InvalidParams,
    /// A host-internal failure (including "channel host is stopping").
    Internal,
}

impl ErrorKind {
    /// Every kind, in contract order.
    pub const ALL: [ErrorKind; 6] = [
        ErrorKind::NoQueen,
        ErrorKind::NoSession,
        ErrorKind::SessionLocked,
        ErrorKind::QueenUnavailable,
        ErrorKind::InvalidParams,
        ErrorKind::Internal,
    ];

    /// The wire spelling (`data.kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorKind::NoQueen => "no_queen",
            ErrorKind::NoSession => "no_session",
            ErrorKind::SessionLocked => "session_locked",
            ErrorKind::QueenUnavailable => "queen_unavailable",
            ErrorKind::InvalidParams => "invalid_params",
            ErrorKind::Internal => "internal",
        }
    }

    /// Parse a `data.kind` string.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "no_queen" => ErrorKind::NoQueen,
            "no_session" => ErrorKind::NoSession,
            "session_locked" => ErrorKind::SessionLocked,
            "queen_unavailable" => ErrorKind::QueenUnavailable,
            "invalid_params" => ErrorKind::InvalidParams,
            "internal" => ErrorKind::Internal,
            _ => return None,
        })
    }
}

/// A refusal a channel host returns to a plugin, or a backend returns to the
/// host. `code` overrides the JSON-RPC code (the default is
/// [`CODE_CHANNEL_ERROR`]); `method`-not-found and parameter errors carry
/// their own code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelError {
    /// The `data.kind`.
    pub kind: ErrorKind,
    /// The message shown to the plugin / caller.
    pub message: String,
    /// Explicit JSON-RPC code, when it differs from [`CODE_CHANNEL_ERROR`].
    pub code: Option<i64>,
}

impl ChannelError {
    /// A channel-level refusal with the unified host code.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
        }
    }

    /// A parameter error (`-32602`, kind `invalid_params`).
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::InvalidParams,
            message: message.into(),
            code: Some(CODE_INVALID_PARAMS),
        }
    }

    /// An unsupported plugin method (`-32601`, kind `invalid_params`).
    ///
    /// Parity: `channels/protocol.go::MethodNotFoundError`.
    pub fn method_not_found(method: &str) -> Self {
        Self {
            kind: ErrorKind::InvalidParams,
            message: format!("method {method:?} is not supported by the Hive channel host"),
            code: Some(CODE_METHOD_NOT_FOUND),
        }
    }

    /// A host-internal failure (`-32603`, kind `internal`).
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Internal,
            message: message.into(),
            code: Some(CODE_INTERNAL),
        }
    }

    /// No such queen profile.
    ///
    /// Parity: `channels.py::ChannelHost.open_session`.
    pub fn no_queen(queen_id: &str, channel: &str) -> Self {
        Self::new(
            ErrorKind::NoQueen,
            format!(
                "No queen {}: check the queen id in the {} channel's settings",
                py_repr_string(queen_id),
                py_repr_string(channel)
            ),
        )
    }

    /// No such session (or it could not be found).
    pub fn no_session(session_id: &str) -> Self {
        Self::new(
            ErrorKind::NoSession,
            format!("No session {}", py_repr_string(session_id)),
        )
    }

    /// The session exists on disk but could not be resumed.
    pub fn cannot_resume(session_id: &str) -> Self {
        Self::new(
            ErrorKind::NoSession,
            format!("Session {} can't be resumed", py_repr_string(session_id)),
        )
    }

    /// The session spawned a colony and is locked.
    pub fn session_locked(session_id: &str) -> Self {
        Self::new(
            ErrorKind::SessionLocked,
            format!(
                "Session {} is locked because it spawned a colony; open a new one",
                py_repr_string(session_id)
            ),
        )
    }

    /// The queen could not be started.
    pub fn queen_unavailable(session_id: &str) -> Self {
        Self::new(
            ErrorKind::QueenUnavailable,
            format!(
                "The queen of session {} can't be started",
                py_repr_string(session_id)
            ),
        )
    }

    /// The JSON-RPC code the frame carries.
    pub fn code(&self) -> i64 {
        self.code.unwrap_or(CODE_CHANNEL_ERROR)
    }
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ChannelError {}

impl From<serde_json::Error> for ChannelError {
    fn from(error: serde_json::Error) -> Self {
        ChannelError::invalid_params(error.to_string())
    }
}

impl From<std::io::Error> for ChannelError {
    fn from(error: std::io::Error) -> Self {
        ChannelError::internal(error.to_string())
    }
}

/// A letter that can't be sent; its message is shown to the queen who tried.
///
/// Parity: `queen_mail.py::QueenMailError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueenMailError {
    /// The message the writer sees.
    pub message: String,
}

impl QueenMailError {
    /// Build an error from any displayable message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for QueenMailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QueenMailError {}

impl From<ChannelError> for QueenMailError {
    fn from(error: ChannelError) -> Self {
        QueenMailError::new(error.message)
    }
}

impl From<std::io::Error> for QueenMailError {
    fn from(error: std::io::Error) -> Self {
        QueenMailError::new(error.to_string())
    }
}

/// Python's `repr()` for a string, as refusal messages spell ids.
///
/// Single quotes unless the value contains a single quote and no double quote;
/// backslash, newline, carriage return, tab and the chosen quote are escaped.
/// Non-ASCII stays as-is (`repr` of a `str` does not escape it in Python 3).
pub fn py_repr_string(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_matches_python_quoting() {
        assert_eq!(py_repr_string("abc"), "'abc'");
        assert_eq!(py_repr_string("it's"), "\"it's\"");
        assert_eq!(py_repr_string("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(py_repr_string("a\\n\t"), "'a\\\\n\\t'");
        assert_eq!(py_repr_string("女王"), "'女王'");
    }

    #[test]
    fn error_messages_keep_upstream_wording() {
        let error = ChannelError::no_queen("queen_nope", "mychat");
        assert_eq!(error.kind, ErrorKind::NoQueen);
        assert_eq!(
            error.message,
            "No queen 'queen_nope': check the queen id in the 'mychat' channel's settings"
        );
        assert_eq!(error.code(), CODE_CHANNEL_ERROR);
        assert_eq!(
            ChannelError::method_not_found("nope").code(),
            CODE_METHOD_NOT_FOUND
        );
        assert_eq!(
            ChannelError::invalid_params("bad").kind,
            ErrorKind::InvalidParams
        );
    }

    #[test]
    fn error_kinds_round_trip() {
        for kind in ErrorKind::ALL {
            assert_eq!(ErrorKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ErrorKind::parse("other"), None);
    }
}
