//! Turning a session's event stream into [`QueenOutput`]s.
//!
//! Parity: `framework/server/channels.py::_Subscription.attach` / `on_event`,
//! `_attached_files`, and `framework/agent_loop/visible_error.py`.
//!
//! The host subscribes to `queen`-stream events and emits:
//!
//! * one `message` (or `error`, when the turn is a gateway's failed call
//!   rendered as ordinary text) per finished model turn;
//! * text written before a tool call as soon as the tool starts (unless the
//!   tool is `ask_user`, whose question already carries it);
//! * a `question` for `ask_user`, never also as a message;
//! * `files` for a successful `attach_file`;
//! * `idle` when she parks for the next message.

use std::path::{Path, PathBuf};

use hive_eventbus::{AgentEvent, EventType};
use serde_json::Value;

use crate::output::{QueenOutput, Question};

/// The prefix of the text the agent loop writes when a model call fails.
pub const VISIBLE_ERROR_PREFIX: &str = "[Error: LLM call failed: ";

/// Whether `text` is the loop's visible error (it can also arrive as ordinary
/// gateway output).
///
/// Parity: `visible_error.py::is_visible_error` (`text.lstrip().startswith`).
pub fn is_visible_error(text: &str) -> bool {
    text.trim_start().starts_with(VISIBLE_ERROR_PREFIX)
}

fn reply_kind(text: &str) -> crate::output::OutputKind {
    if is_visible_error(text) {
        crate::output::OutputKind::Error
    } else {
        crate::output::OutputKind::Message
    }
}

/// Python truthiness for the event fields compared against booleans.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_none_or(|value| value != 0.0),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
    }
}

/// Find the end (exclusive, in bytes) of the first JSON value in `text`.
///
/// Python uses `json.JSONDecoder().raw_decode`, which stops after one value
/// and ignores whatever follows. This scanner handles objects, arrays,
/// strings, numbers and literals.
fn first_json_value_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|byte| !byte.is_ascii_whitespace())?;
    match bytes[start] {
        b'{' | b'[' => {
            let mut depth = 0i32;
            let mut in_string = false;
            let mut escaped = false;
            for (index, byte) in bytes.iter().enumerate().skip(start) {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if *byte == b'\\' {
                        escaped = true;
                    } else if *byte == b'"' {
                        in_string = false;
                    }
                    continue;
                }
                match byte {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(index + 1);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        b'"' => {
            let mut escaped = false;
            for (index, byte) in bytes.iter().enumerate().skip(start + 1) {
                if escaped {
                    escaped = false;
                } else if *byte == b'\\' {
                    escaped = true;
                } else if *byte == b'"' {
                    return Some(index + 1);
                }
            }
            None
        }
        _ => {
            for (index, byte) in bytes.iter().enumerate().skip(start) {
                if byte.is_ascii_whitespace() || matches!(byte, b',' | b']' | b'}') {
                    return Some(index);
                }
            }
            Some(bytes.len())
        }
    }
}

/// The files an `attach_file` result published, filtered by `is_file`.
///
/// The result opens with a JSON summary (`{"attached": [{"resolved": ...}]}`);
/// Hive points `resolved` at the copy in `data/attachments`, and the text may
/// continue after it.
///
/// Parity: `channels.py::_attached_files`.
pub fn attached_files_in(result: &str, is_file: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let Some(end) = first_json_value_end(result) else {
        return Vec::new();
    };
    let Ok(summary) = serde_json::from_str::<Value>(&result[..end]) else {
        return Vec::new();
    };
    let Some(attached) = summary.get("attached").and_then(Value::as_array) else {
        return Vec::new();
    };
    attached
        .iter()
        .filter_map(|entry| entry.get("resolved").and_then(Value::as_str))
        .map(PathBuf::from)
        .filter(|path| is_file(path))
        .collect()
}

/// The files an `attach_file` result published, keeping only existing files.
pub fn attached_files(result: &str) -> Vec<PathBuf> {
    attached_files_in(result, Path::is_file)
}

/// Per-session state that turns `hive-eventbus` events into outputs, in order.
///
/// Parity: `channels.py::_Subscription` (`pending` text and the event
/// switch). One translator belongs to one subscription; when a session forks,
/// the caller starts a new subscription for the new id and drops this one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputTranslator {
    session_id: String,
    pending: String,
}

impl OutputTranslator {
    /// A translator for one session's subscription.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            pending: String::new(),
        }
    }

    /// The session outputs carry.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Follow a fork: subsequent outputs carry the new session id.
    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = session_id.into();
    }

    /// The text of the model turn in progress.
    pub fn pending(&self) -> &str {
        &self.pending
    }

    /// Feed one event. Returns the outputs to deliver, in order.
    pub fn handle(&mut self, event: &AgentEvent) -> Vec<QueenOutput> {
        self.handle_with_fork(event, &mut |_, _| {})
    }

    /// Like [`Self::handle`], also reporting a `SESSION_FORKED` event's
    /// `(old_id, new_id)` so the host can move the subscription.
    #[allow(clippy::collapsible_match)]
    pub fn handle_with_fork(
        &mut self,
        event: &AgentEvent,
        on_forked: &mut dyn FnMut(&str, &str),
    ) -> Vec<QueenOutput> {
        if event.stream_id != "queen" {
            return Vec::new();
        }
        let data = &event.data;
        let mut output = Vec::new();
        match event.event_type {
            EventType::ClientOutputDelta => {
                // Python `data.get("snapshot") or pending`: an empty snapshot
                // leaves the turn in progress untouched.
                if let Some(snapshot) = data
                    .get("snapshot")
                    .and_then(Value::as_str)
                    .filter(|snapshot| !snapshot.is_empty())
                {
                    self.pending = snapshot.to_string();
                }
            }
            EventType::ToolCallStarted => {
                let tool_name = data.get("tool_name").and_then(Value::as_str).unwrap_or("");
                if !self.pending.trim().is_empty() && tool_name != "ask_user" {
                    output.push(self.take_reply());
                }
            }
            EventType::LlmTurnComplete => {
                if !self.pending.trim().is_empty() {
                    output.push(self.take_reply());
                }
                self.pending.clear();
            }
            EventType::ClientInputRequested => {
                let reason = data
                    .get("park_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let questions = Question::list_from_value(data.get("questions"));
                if reason == "ask_user" && !questions.is_empty() {
                    output.push(QueenOutput::question(self.session_id.clone(), questions));
                } else if reason == "llm_error" && !self.pending.trim().is_empty() {
                    let text = std::mem::take(&mut self.pending);
                    output.push(QueenOutput::error(self.session_id.clone(), text));
                } else if !self.pending.trim().is_empty() {
                    output.push(self.take_reply());
                }
                self.pending.clear();
                output.push(QueenOutput::idle(self.session_id.clone()));
            }
            EventType::SessionForked => {
                if let Some(new_id) = data.get("new_session_id").and_then(Value::as_str)
                    && !new_id.is_empty()
                {
                    on_forked(&self.session_id, new_id);
                }
            }
            EventType::ToolCallCompleted => {
                let is_error = truthy(data.get("is_error"));
                if data.get("tool_name").and_then(Value::as_str) == Some("attach_file") && !is_error
                {
                    let files = data
                        .get("result")
                        .and_then(Value::as_str)
                        .map(attached_files)
                        .unwrap_or_default();
                    if !files.is_empty() {
                        output.push(QueenOutput::files(self.session_id.clone(), files));
                    }
                }
            }
            _ => {}
        }
        output
    }

    fn take_reply(&mut self) -> QueenOutput {
        let text = std::mem::take(&mut self.pending);
        QueenOutput {
            session_id: self.session_id.clone(),
            kind: reply_kind(&text),
            text,
            questions: Vec::new(),
            files: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;
    use serde_json::json;

    fn event(event_type: EventType, data: Value) -> AgentEvent {
        let timestamp =
            NaiveDateTime::parse_from_str("2026-11-30T01:02:03", "%Y-%m-%dT%H:%M:%S").unwrap();
        let mut event = AgentEvent::with_timestamp(event_type, "queen", timestamp);
        event.data = data.as_object().cloned().unwrap_or_default();
        event
    }

    #[test]
    fn streams_deltas_then_emits_a_message_on_turn_complete() {
        let mut translator = OutputTranslator::new("s-1");
        assert!(
            translator
                .handle(&event(
                    EventType::ClientOutputDelta,
                    json!({"snapshot": "你好"})
                ))
                .is_empty()
        );
        let outputs = translator.handle(&event(EventType::LlmTurnComplete, json!({})));
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].kind, crate::output::OutputKind::Message);
        assert_eq!(outputs[0].text, "你好");
        assert_eq!(outputs[0].session_id, "s-1");
        // The turn complete clears pending even when empty.
        assert!(translator.pending().is_empty());
    }

    #[test]
    fn tool_started_flushes_pending_text_but_not_ask_user() {
        let mut translator = OutputTranslator::new("s-1");
        translator.handle(&event(
            EventType::ClientOutputDelta,
            json!({"snapshot": "Let me look."}),
        ));
        let outputs = translator.handle(&event(
            EventType::ToolCallStarted,
            json!({"tool_name": "read_file"}),
        ));
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].text, "Let me look.");

        translator.handle(&event(
            EventType::ClientOutputDelta,
            json!({"snapshot": "Which city?"}),
        ));
        let outputs = translator.handle(&event(
            EventType::ToolCallStarted,
            json!({"tool_name": "ask_user"}),
        ));
        assert!(outputs.is_empty());
        assert_eq!(translator.pending(), "Which city?");
    }

    #[test]
    fn asked_question_is_not_also_a_message_and_idle_follows() {
        let mut translator = OutputTranslator::new("s-1");
        translator.handle(&event(
            EventType::ClientOutputDelta,
            json!({"snapshot": "Which?"}),
        ));
        let outputs = translator.handle(&event(
            EventType::ClientInputRequested,
            json!({
                "park_reason": "ask_user",
                "questions": [{"id": "q1", "prompt": "哪个城市?", "options": ["上海", "Beijing"]}]
            }),
        ));
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].kind, crate::output::OutputKind::Question);
        assert_eq!(outputs[0].questions[0].prompt, "哪个城市?");
        assert_eq!(outputs[1].kind, crate::output::OutputKind::Idle);
    }

    #[test]
    fn llm_error_and_visible_gateway_text_become_error_outputs() {
        let mut translator = OutputTranslator::new("s-1");
        translator.handle(&event(
            EventType::ClientOutputDelta,
            json!({"snapshot": "[Error: LLM call failed: boom. Please try again.]"}),
        ));
        let outputs = translator.handle(&event(EventType::LlmTurnComplete, json!({})));
        assert_eq!(outputs[0].kind, crate::output::OutputKind::Error);

        let mut translator = OutputTranslator::new("s-1");
        translator.handle(&event(
            EventType::ClientOutputDelta,
            json!({"snapshot": "partial"}),
        ));
        let outputs = translator.handle(&event(
            EventType::ClientInputRequested,
            json!({"park_reason": "llm_error"}),
        ));
        assert_eq!(outputs[0].kind, crate::output::OutputKind::Error);
        assert_eq!(outputs[0].text, "partial");
        assert_eq!(outputs[1].kind, crate::output::OutputKind::Idle);
    }

    #[test]
    fn attach_file_result_summary_is_parsed() {
        let result = concat!(
            "{\"attached\": [{\"resolved\": \"/tmp/a.png\"}, {\"resolved\": \"/tmp/gone.png\"}]}",
            " and then a text file's body: {\"not\": \"json\"}"
        );
        let files = attached_files_in(result, |path| path == Path::new("/tmp/a.png"));
        assert_eq!(files, vec![PathBuf::from("/tmp/a.png")]);
        assert!(attached_files_in("not json at all", |_| true).is_empty());
        assert!(attached_files_in("{\"attached\": 3}", |_| true).is_empty());
    }

    #[test]
    fn files_output_only_on_successful_attach_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("狐狸.png");
        std::fs::write(&path, b"x").unwrap();
        let mut translator = OutputTranslator::new("s-1");
        let outputs = translator.handle(&event(
            EventType::ToolCallCompleted,
            json!({
                "tool_name": "attach_file",
                "is_error": false,
                "result": json!({"attached": [{"resolved": path.to_str().unwrap()}]}).to_string()
            }),
        ));
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].kind, crate::output::OutputKind::Files);
        assert_eq!(outputs[0].files, vec![path]);

        let outputs = translator.handle(&event(
            EventType::ToolCallCompleted,
            json!({"tool_name": "attach_file", "is_error": true, "result": "{}"}),
        ));
        assert!(outputs.is_empty());
    }

    #[test]
    fn forks_report_the_new_session_and_non_queen_streams_are_ignored() {
        let mut translator = OutputTranslator::new("s-old");
        let mut forked = None;
        let outputs = translator.handle_with_fork(
            &event(EventType::SessionForked, json!({"new_session_id": "s-new"})),
            &mut |old, new| forked = Some((old.to_string(), new.to_string())),
        );
        assert!(outputs.is_empty());
        assert_eq!(forked, Some(("s-old".to_string(), "s-new".to_string())));

        let mut worker_event = event(EventType::LlmTurnComplete, json!({}));
        worker_event.stream_id = "worker-1".into();
        translator.handle(&event(
            EventType::ClientOutputDelta,
            json!({"snapshot": "worker text"}),
        ));
        assert!(translator.handle(&worker_event).is_empty());
        assert_eq!(translator.pending(), "worker text");
    }
}
