//! The `hive-channel/1` stdio protocol: JSON-RPC 2.0-shaped frames, one UTF-8
//! JSON object per line.
//!
//! Parity: the in-process upstream objects (`channels.py::ChannelHost` and
//! `QueenOutput`) are transported over stdio by the Go host; the frozen wire
//! contract is `go_hive/contracts/channel-plugin-protocol.json` and
//! `contracts/asyncapi.json`. This module is the wire model: framing, method
//! parameters/results, error envelopes, limits and base64 image decoding.
//!
//! Parity-exempt: the stdio JSON-lines transport itself. Upstream is an
//! in-process Python object graph, not a wire protocol.

// Parity-exempt: stdio JSON-lines transport; upstream is an in-process object graph.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::error::{CODE_INVALID_PARAMS, ChannelError, ErrorKind, py_repr_string};
use crate::output::{OutputKind, QueenOutput, Question};

/// The handshake protocol name sent in `hello`.
pub const PROTOCOL_VERSION: &str = "hive-channel/1";

/// A frame is one newline-terminated JSON object; the read side refuses
/// longer lines.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Decoded bytes accepted for one image.
pub const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
/// Images accepted in one `send`.
pub const MAX_IMAGES_PER_SEND: usize = 8;
/// Decoded bytes accepted for all images in one `send`.
pub const MAX_IMAGES_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// The per-subscription output queue's capacity.
pub const DEFAULT_QUEUE_SIZE: usize = 256;

/// A JSON-RPC id: an integer or a non-empty string.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    /// Numeric id.
    Integer(i64),
    /// String id.
    String(String),
}

impl fmt::Display for RpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcId::Integer(value) => write!(f, "{value}"),
            RpcId::String(value) => f.write_str(value),
        }
    }
}

/// The JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// The code (`-3260x` / `-32000`).
    pub code: i64,
    /// The message shown to the plugin.
    pub message: String,
    /// `data.kind` for a channel refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Build an error object from a [`ChannelError`].
    pub fn from_channel_error(error: &ChannelError) -> Self {
        Self {
            code: error.code(),
            message: error.message.clone(),
            data: Some(serde_json::json!({"kind": error.kind.as_str()})),
        }
    }
}

/// One decoded frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    /// A request: `id` present, expects a response with the same id.
    Request {
        /// Request id.
        id: RpcId,
        /// Method name.
        method: String,
        /// Parameters (always a JSON object).
        params: Value,
    },
    /// A notification: no id, no response.
    Notification {
        /// Method name.
        method: String,
        /// Parameters (always a JSON object).
        params: Value,
    },
    /// A successful response.
    Response {
        /// The id of the request being answered.
        id: RpcId,
        /// The result object.
        result: Value,
    },
    /// An error response.
    Error {
        /// The id of the request being answered.
        id: RpcId,
        /// The error object.
        error: RpcError,
    },
}

impl Frame {
    /// A request frame.
    pub fn request(id: RpcId, method: impl Into<String>, params: Value) -> Self {
        Frame::Request {
            id,
            method: method.into(),
            params,
        }
    }

    /// A notification frame.
    pub fn notification(method: impl Into<String>, params: Value) -> Self {
        Frame::Notification {
            method: method.into(),
            params,
        }
    }

    /// A success response frame.
    pub fn response(id: RpcId, result: Value) -> Self {
        Frame::Response { id, result }
    }

    /// An error response frame.
    pub fn error_response(id: RpcId, error: ChannelError) -> Self {
        Frame::Error {
            id,
            error: RpcError::from_channel_error(&error),
        }
    }

    /// The method name for requests/notifications.
    pub fn method(&self) -> Option<&str> {
        match self {
            Frame::Request { method, .. } | Frame::Notification { method, .. } => Some(method),
            _ => None,
        }
    }
}

/// A frame that violates the protocol; the host records it and stops the
/// plugin process (contract `transport.notes`).
#[derive(Debug, Error)]
pub enum FrameError {
    /// A blank line.
    #[error("empty frame")]
    Empty,
    /// A line over the frame limit.
    #[error("frame is {size} bytes; the limit is {max}")]
    TooLarge {
        /// Observed size.
        size: usize,
        /// Configured limit.
        max: usize,
    },
    /// The line was not valid JSON of the expected shape.
    #[error("malformed JSON frame: {0}")]
    Malformed(#[from] serde_json::Error),
    /// The line was not UTF-8.
    #[error("frame is not UTF-8: {0}")]
    Utf8(#[from] std::str::Utf8Error),
    /// The frame parsed but breaks the JSON-RPC shape.
    #[error("{0}")]
    Violation(String),
}

#[derive(Deserialize)]
struct RawEnvelope {
    #[serde(default)]
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Value>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RpcError>,
}

fn parse_id(value: Option<Value>) -> Result<Option<RpcId>, FrameError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .map(|value| Some(RpcId::Integer(value)))
            .ok_or_else(|| FrameError::Violation(format!("id {number} is not an integer"))),
        Some(Value::String(text)) if !text.is_empty() => Ok(Some(RpcId::String(text))),
        Some(Value::String(_)) => Err(FrameError::Violation("id string is empty".to_string())),
        Some(other) => Err(FrameError::Violation(format!(
            "id {other} is neither an integer nor a string"
        ))),
    }
}

fn object_params(value: Option<Value>) -> Result<Value, FrameError> {
    match value {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(Value::Object(map)) => Ok(Value::Object(map)),
        Some(other) => Err(FrameError::Violation(format!(
            "params {other} is not an object"
        ))),
    }
}

/// Decode one line (newline optional) into a [`Frame`].
///
/// Parity: `channels/protocol.go::decodeEnvelope`.
pub fn decode_frame_line(line: &[u8], max_frame_bytes: usize) -> Result<Frame, FrameError> {
    if line.len() > max_frame_bytes {
        return Err(FrameError::TooLarge {
            size: line.len(),
            max: max_frame_bytes,
        });
    }
    let text = std::str::from_utf8(line)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FrameError::Empty);
    }
    let envelope: RawEnvelope = serde_json::from_str(trimmed)?;
    let jsonrpc = envelope.jsonrpc.unwrap_or_default();
    if jsonrpc != "2.0" {
        return Err(FrameError::Violation(format!(
            "frame jsonrpc = {jsonrpc:?}, want \"2.0\""
        )));
    }
    let id = parse_id(envelope.id)?;

    match envelope.method {
        Some(method) => {
            if method.is_empty() {
                return Err(FrameError::Violation("method is empty".to_string()));
            }
            if envelope.result.is_some() || envelope.error.is_some() {
                return Err(FrameError::Violation(
                    "frame has a method and a result/error".to_string(),
                ));
            }
            let params = object_params(envelope.params)?;
            Ok(match id {
                Some(id) => Frame::Request { id, method, params },
                None => Frame::Notification { method, params },
            })
        }
        None => {
            if let Some(result) = envelope.result {
                let id =
                    id.ok_or_else(|| FrameError::Violation("response has no id".to_string()))?;
                Ok(Frame::Response { id, result })
            } else if let Some(error) = envelope.error {
                let id = id
                    .ok_or_else(|| FrameError::Violation("error response has no id".to_string()))?;
                Ok(Frame::Error { id, error })
            } else {
                Err(FrameError::Violation(
                    "frame has neither method nor response".to_string(),
                ))
            }
        }
    }
}

#[derive(Serialize)]
struct RequestFrame<'a> {
    jsonrpc: &'a str,
    id: &'a RpcId,
    method: &'a str,
    params: &'a Value,
}

#[derive(Serialize)]
struct NotificationFrame<'a> {
    jsonrpc: &'a str,
    method: &'a str,
    params: &'a Value,
}

#[derive(Serialize)]
struct ResponseFrame<'a> {
    jsonrpc: &'a str,
    id: &'a RpcId,
    result: &'a Value,
}

#[derive(Serialize)]
struct ErrorFrame<'a> {
    jsonrpc: &'a str,
    id: &'a RpcId,
    error: &'a RpcError,
}

/// Encode one frame as a newline-terminated JSON line.
///
/// Parity: `channels/protocol.go::EncodeFrame`.
pub fn encode_frame_line(frame: &Frame) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = match frame {
        Frame::Request { id, method, params } => serde_json::to_vec(&RequestFrame {
            jsonrpc: "2.0",
            id,
            method,
            params,
        })?,
        Frame::Notification { method, params } => serde_json::to_vec(&NotificationFrame {
            jsonrpc: "2.0",
            method,
            params,
        })?,
        Frame::Response { id, result } => serde_json::to_vec(&ResponseFrame {
            jsonrpc: "2.0",
            id,
            result,
        })?,
        Frame::Error { id, error } => serde_json::to_vec(&ErrorFrame {
            jsonrpc: "2.0",
            id,
            error,
        })?,
    };
    bytes.push(b'\n');
    Ok(bytes)
}

/// `hello` params: the host announces the protocol, channel name, its
/// `channels.<name>` section and state directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HelloParams {
    /// Protocol version (`hive-channel/1`).
    pub protocol: String,
    /// Channel name (`channels.<name>`).
    pub name: String,
    /// Untouched section; may hold secrets, never logged.
    pub config: Map<String, Value>,
    /// `$HIVE_HOME/channels/<name>`.
    pub state_dir: String,
}

/// The plugin's `hello` result. Only `plugin_version` is gated on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WelcomeResult {
    /// Plugin version; empty or missing fails the handshake.
    pub plugin_version: String,
    /// Advisory capabilities; unknown strings are kept and never gate output.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// `open_session` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenSessionParams {
    /// Queen profile id.
    pub queen_id: String,
    /// The conversation's previous session id, resumed (or its newest
    /// successor) when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Title for a newly started session; ignored when resuming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// A result carrying the session id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionResult {
    /// The session that can be used for `send`/`subscribe`.
    pub session_id: String,
}

/// `send` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SendParams {
    /// Target session.
    pub session_id: String,
    /// Text sent to the model.
    #[serde(default)]
    pub text: String,
    /// Base64 images (a `data:` prefix is tolerated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// Text the dashboard shows in place of `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
    /// Correlates the message's `client_input_received` event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
}

/// `subscribe` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubscribeParams {
    /// Session to listen on.
    pub session_id: String,
}

/// A result carrying the subscription id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubscriptionResult {
    /// `sub_<n>`; subscribing again for the same session invalidates it.
    pub subscription_id: String,
}

/// `unsubscribe` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnsubscribeParams {
    /// A [`SubscriptionResult::subscription_id`].
    pub subscription_id: String,
}

/// `set_title` params.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetTitleParams {
    /// Target session.
    pub session_id: String,
    /// New title; empty clears it.
    pub title: String,
}

/// `judge` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JudgeParams {
    /// The question to judge.
    #[serde(default)]
    pub question: String,
    /// The state the judge reads.
    #[serde(default)]
    pub state: Map<String, Value>,
    /// Optional criteria describing true/false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<BTreeMap<String, String>>,
}

/// `judge` result; `probability` is `None` when no judge can answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JudgeResult {
    /// Probability in `0..=1`, or `null`.
    pub probability: Option<f64>,
}

/// One `output` notification's parameters.
///
/// Parity: `channels.py::QueenOutput` plus the host's `subscription_id`/`seq`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputParams {
    /// The subscription this output belongs to.
    pub subscription_id: String,
    /// The session the output belongs to (the new id after a fork).
    pub session_id: String,
    /// Output kind.
    pub kind: OutputKind,
    /// Text for `message`/`error`; empty otherwise.
    #[serde(default)]
    pub text: String,
    /// Questions for `question`; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
    /// Attachment paths for `files`; omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Per-subscription sequence starting at 1; a gap means dropped frames.
    pub seq: i64,
}

impl OutputParams {
    /// Build output params from a [`QueenOutput`].
    pub fn from_output(
        subscription_id: impl Into<String>,
        fallback_session_id: &str,
        output: &QueenOutput,
        seq: i64,
    ) -> Self {
        let session_id = if output.session_id.is_empty() {
            fallback_session_id.to_string()
        } else {
            output.session_id.clone()
        };
        Self {
            subscription_id: subscription_id.into(),
            session_id,
            kind: output.kind,
            text: output.text.clone(),
            questions: output.questions.clone(),
            files: output
                .files
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            seq,
        }
    }
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode_mode(input: &str, padded: bool) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.iter().any(u8::is_ascii_whitespace) {
        return Err("not valid base64: whitespace is not allowed".to_string());
    }
    if padded && !bytes.len().is_multiple_of(4) {
        return Err("not valid base64: length is not a multiple of 4".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut padding = 0usize;
    for byte in bytes {
        if *byte == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return Err("not valid base64: data after padding".to_string());
        }
        let value = base64_value(*byte).ok_or_else(|| {
            format!(
                "not valid base64: invalid character {}",
                py_repr_string(&char::from(*byte).to_string())
            )
        })?;
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if padded && padding > 2 {
        return Err("not valid base64: too much padding".to_string());
    }
    if acc != 0 {
        return Err("not valid base64: non-zero trailing bits".to_string());
    }
    if !padded && bytes.len() % 4 == 1 {
        return Err("not valid base64: truncated input".to_string());
    }
    Ok(out)
}

/// Decode standard base64, tolerating a missing padding (Go's
/// `base64.StdEncoding` then `RawStdEncoding`).
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    match base64_decode_mode(input, true) {
        Ok(bytes) => Ok(bytes),
        Err(padded_error) => base64_decode_mode(input, false).map_err(|_| padded_error),
    }
}

fn decode_base64_image(encoded: &str) -> Result<Option<Vec<u8>>, String> {
    if encoded.trim().is_empty() {
        return Ok(None);
    }
    let payload = match encoded.strip_prefix("data:") {
        Some(rest) => match rest.find(',') {
            Some(comma) => &rest[comma + 1..],
            None => encoded,
        },
        None => encoded,
    };
    let decoded = base64_decode(payload)?;
    if decoded.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "decoded image is {} bytes; the limit is {}",
            decoded.len(),
            MAX_IMAGE_BYTES
        ));
    }
    Ok(Some(decoded))
}

/// Decode the images of a `send` request, enforcing the documented limits.
///
/// Parity: `channels/protocol.go::decodeSendImages` (`Parity-exempt`: base64
/// image transport; upstream passes bytes in-process).
// Parity-exempt: base64 image transport; upstream passes bytes in-process.
pub fn decode_send_images(images: &[String]) -> Result<Vec<Vec<u8>>, ChannelError> {
    if images.len() > MAX_IMAGES_PER_SEND {
        return Err(ChannelError::new(
            ErrorKind::InvalidParams,
            format!(
                "send carries {} images; at most {} are allowed",
                images.len(),
                MAX_IMAGES_PER_SEND
            ),
        ));
    }
    let mut decoded = Vec::with_capacity(images.len());
    let mut total = 0usize;
    for (index, encoded) in images.iter().enumerate() {
        let image = decode_base64_image(encoded).map_err(|error| {
            ChannelError::new(
                ErrorKind::InvalidParams,
                format!("images[{index}]: {error}"),
            )
        })?;
        let Some(image) = image else {
            continue;
        };
        // Parity: upstream's `_image_block` skips bytes that are not an image
        // (Pillow raises UnidentifiedImageError); the Go transport keeps them,
        // but Python is the semantic source.
        if !looks_like_image(&image) {
            continue;
        }
        total += image.len();
        if total > MAX_IMAGES_TOTAL_BYTES {
            return Err(ChannelError::new(
                ErrorKind::InvalidParams,
                format!(
                    "images total {total} bytes; at most {MAX_IMAGES_TOTAL_BYTES} are allowed per send"
                ),
            ));
        }
        decoded.push(image);
    }
    Ok(decoded)
}

/// Check a decoded image is really image bytes by the media type's leading
/// signature set (`http.DetectContentType` equivalent subset).
pub fn looks_like_image(data: &[u8]) -> bool {
    data.starts_with(&[0xFF, 0xD8, 0xFF])
        || data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP")
        || data.starts_with(b"BM")
}

impl From<ChannelError> for FrameError {
    fn from(error: ChannelError) -> Self {
        FrameError::Violation(error.message)
    }
}

impl From<FrameError> for ChannelError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::TooLarge { .. }
            | FrameError::Utf8(_)
            | FrameError::Malformed(_)
            | FrameError::Empty
            | FrameError::Violation(_) => {
                ChannelError::new(ErrorKind::InvalidParams, error.to_string())
            }
        }
    }
}

impl FrameError {
    /// The JSON-RPC code an invalid frame suggests; parameter errors use
    /// `-32602`.
    pub fn code(&self) -> i64 {
        CODE_INVALID_PARAMS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_output() -> QueenOutput {
        QueenOutput::question(
            "s-1",
            vec![Question {
                id: "q1".into(),
                prompt: "哪个城市?".into(),
                options: Some(vec![json!("上海"), json!("Beijing")]),
            }],
        )
    }

    #[test]
    fn request_and_response_round_trip() {
        let frame = Frame::request(
            RpcId::String("p-1".into()),
            "open_session",
            json!({"queen_id": "queen_growth", "title": "QQ group: Night owls"}),
        );
        let line = encode_frame_line(&frame).unwrap();
        assert!(line.ends_with(b"\n"));
        let decoded = decode_frame_line(&line, DEFAULT_MAX_FRAME_BYTES).unwrap();
        assert_eq!(decoded, frame);

        let response = Frame::response(RpcId::Integer(7), json!({"session_id": "s-7f3a"}));
        let decoded = decode_frame_line(
            &encode_frame_line(&response).unwrap(),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .unwrap();
        assert_eq!(decoded, response);
    }

    #[test]
    fn notification_and_error_frames_round_trip() {
        let notification = Frame::notification("output", json!({"seq": 1}));
        assert_eq!(
            decode_frame_line(
                &encode_frame_line(&notification).unwrap(),
                DEFAULT_MAX_FRAME_BYTES
            )
            .unwrap(),
            notification
        );
        let error = Frame::error_response(
            RpcId::String("p-4".into()),
            ChannelError::no_session("s-dead"),
        );
        let line = encode_frame_line(&error).unwrap();
        let text = String::from_utf8(line).unwrap();
        assert!(text.contains("\"code\":-32000"));
        assert!(text.contains("\"kind\":\"no_session\""));
        assert_eq!(
            decode_frame_line(text.as_bytes(), DEFAULT_MAX_FRAME_BYTES).unwrap(),
            error
        );
    }

    #[test]
    fn rejects_protocol_violations() {
        assert!(matches!(
            decode_frame_line(b"", 1024),
            Err(FrameError::Empty)
        ));
        assert!(matches!(
            decode_frame_line(b"   \n", 1024),
            Err(FrameError::Empty)
        ));
        assert!(matches!(
            decode_frame_line(
                br#"{"jsonrpc":"1.0","id":1,"method":"x","params":{}}"#,
                1024
            ),
            Err(FrameError::Violation(_))
        ));
        assert!(matches!(
            decode_frame_line(br#"{"jsonrpc":"2.0","id":1}"#, 1024),
            Err(FrameError::Violation(_))
        ));
        assert!(matches!(
            decode_frame_line(
                br#"{"jsonrpc":"2.0","id":true,"method":"x","params":{}}"#,
                1024
            ),
            Err(FrameError::Violation(_))
        ));
        assert!(matches!(
            decode_frame_line(
                br#"{"jsonrpc":"2.0","id":1,"method":"x","params":[]}"#,
                1024
            ),
            Err(FrameError::Violation(_))
        ));
        assert!(matches!(
            decode_frame_line(b"not json", 1024),
            Err(FrameError::Malformed(_))
        ));
        assert!(matches!(
            decode_frame_line(b"123456789", 4),
            Err(FrameError::TooLarge { .. })
        ));
    }

    #[test]
    fn ids_preserve_their_wire_type() {
        let line = br#"{"jsonrpc":"2.0","id":"p-1","method":"hello","params":{}}"#;
        let Frame::Request { id, .. } = decode_frame_line(line, DEFAULT_MAX_FRAME_BYTES).unwrap()
        else {
            panic!("expected a request");
        };
        assert_eq!(id, RpcId::String("p-1".to_string()));
        let line = br#"{"jsonrpc":"2.0","method":"output","params":{"seq":1}}"#;
        let Frame::Notification { method, .. } =
            decode_frame_line(line, DEFAULT_MAX_FRAME_BYTES).unwrap()
        else {
            panic!("expected a notification");
        };
        assert_eq!(method, "output");
    }

    #[test]
    fn output_params_omit_empty_fields_and_keep_unicode() {
        let params = OutputParams::from_output("sub_1", "fallback", &sample_output(), 2);
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value["kind"], json!("question"));
        assert_eq!(value["text"], json!(""));
        assert_eq!(value["seq"], json!(2));
        assert_eq!(value["questions"][0]["prompt"], json!("哪个城市?"));
        assert!(value.get("files").is_none());

        let message = OutputParams::from_output(
            "sub_1",
            "fallback",
            &QueenOutput::message("", "你好，世界"),
            1,
        );
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["session_id"], json!("fallback"));
        assert_eq!(value["text"], json!("你好，世界"));
        assert!(value.get("questions").is_none());
    }

    #[test]
    fn base64_decoding_matches_go_tolerance() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert!(base64_decode("a").is_err());
        assert!(base64_decode("aGVs bG8=").is_err());
        assert_eq!(
            decode_base64_image("data:image/png;base64,5L2g5aW9").unwrap(),
            Some("你好".as_bytes().to_vec())
        );
        assert_eq!(decode_base64_image("   ").unwrap(), None);
    }

    #[test]
    fn send_image_limits_are_invalid_params() {
        let too_many: Vec<String> = (0..=MAX_IMAGES_PER_SEND).map(|_| "aGk=".into()).collect();
        let error = decode_send_images(&too_many).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidParams);
        assert!(error.message.contains("at most 8 are allowed"));

        let error = decode_send_images(&["not base64!!".into()]).unwrap_err();
        assert!(error.message.starts_with("images[0]: "));

        // A PNG header is kept; "hi" is not an image and is skipped like
        // upstream's `_image_block`.
        let images =
            decode_send_images(&["iVBORw0KGgo=".into(), "aGk=".into(), "  ".into()]).unwrap();
        assert_eq!(
            images,
            vec![vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]]
        );
    }

    #[test]
    fn output_params_round_trip_with_empty_text_and_files() {
        let output = QueenOutput::files("s-1", vec![std::path::PathBuf::from("/tmp/狐狸.png")]);
        let params = OutputParams::from_output("sub_9", "s-1", &output, 3);
        let line = serde_json::to_vec(&params).unwrap();
        let back: OutputParams = serde_json::from_slice(&line).unwrap();
        assert_eq!(back, params);
        assert_eq!(back.files, vec!["/tmp/狐狸.png".to_string()]);
    }
}
