//! What a queen said in a channel's session, and how it reads to a writer.
//!
//! Parity: `framework/server/channels.py::QueenOutput` and
//! `framework/server/queen_mail.py::_reply_text`.
//!
//! A queen often says several finished turns in a row between tool calls; the
//! host emits one [`QueenOutput`] per finished turn, plus `question`, `error`,
//! `files` and `idle` as the session's event stream produces them.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The kinds of `QueenOutput`, in contract order.
///
/// Parity: `channel-plugin-protocol.json::output.kind_order`.
pub const OUTPUT_KIND_ORDER: [OutputKind; 5] = [
    OutputKind::Message,
    OutputKind::Question,
    OutputKind::Error,
    OutputKind::Files,
    OutputKind::Idle,
];

/// The `kind` of a [`QueenOutput`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// The text of one finished model turn.
    Message,
    /// She asked the user something (`ask_user`); the next `send` answers it.
    Question,
    /// A model call failed; `text` is the error the dashboard shows.
    Error,
    /// She handed the user files with `attach_file`.
    Files,
    /// She finished and waits for the next message.
    Idle,
}

impl OutputKind {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            OutputKind::Message => "message",
            OutputKind::Question => "question",
            OutputKind::Error => "error",
            OutputKind::Files => "files",
            OutputKind::Idle => "idle",
        }
    }
}

/// One `ask_user` question. `options` is present only on multiple-choice
/// questions and is passed through untouched (strings today, objects allowed
/// by the contract).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// The question id the answer refers to.
    pub id: String,
    /// The question text.
    pub prompt: String,
    /// Choices, when the question is multiple-choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<Value>>,
}

impl Question {
    /// Build a question from a session event's `questions` entry. Non-object
    /// entries are ignored by [`Self::list_from_value`].
    pub fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        Some(Self {
            id: object
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            prompt: object
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            options: object.get("options").and_then(Value::as_array).cloned(),
        })
    }

    /// Parse the `questions` list of a `client_input_requested` event.
    pub fn list_from_value(value: Option<&Value>) -> Vec<Self> {
        value
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Question::from_value).collect())
            .unwrap_or_default()
    }
}

/// Something the queen said in a channel's session.
///
/// Parity: `channels.py::QueenOutput`.
#[derive(Clone, Debug, PartialEq)]
pub struct QueenOutput {
    /// The session she said it in; after a fork, callers should use the new id.
    pub session_id: String,
    /// The output kind.
    pub kind: OutputKind,
    /// Text for `message`/`error`; empty otherwise.
    pub text: String,
    /// Questions for `question`; empty otherwise.
    pub questions: Vec<Question>,
    /// Attachment paths for `files`; empty otherwise.
    pub files: Vec<PathBuf>,
}

impl QueenOutput {
    /// A finished model turn.
    pub fn message(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            kind: OutputKind::Message,
            text: text.into(),
            questions: Vec::new(),
            files: Vec::new(),
        }
    }

    /// A question.
    pub fn question(session_id: impl Into<String>, questions: Vec<Question>) -> Self {
        Self {
            session_id: session_id.into(),
            kind: OutputKind::Question,
            text: String::new(),
            questions,
            files: Vec::new(),
        }
    }

    /// A failed model call.
    pub fn error(session_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            kind: OutputKind::Error,
            text: text.into(),
            questions: Vec::new(),
            files: Vec::new(),
        }
    }

    /// Files delivered with `attach_file`.
    pub fn files(session_id: impl Into<String>, files: Vec<PathBuf>) -> Self {
        Self {
            session_id: session_id.into(),
            kind: OutputKind::Files,
            text: String::new(),
            questions: Vec::new(),
            files,
        }
    }

    /// The queen finished and waits for the next message.
    pub fn idle(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            kind: OutputKind::Idle,
            text: String::new(),
            questions: Vec::new(),
            files: Vec::new(),
        }
    }
}

/// Python's `str(value)` for the JSON values an option list carries.
///
/// Strings are themselves; booleans are `True`/`False`; `null` is `None`;
/// numbers keep their JSON spelling; containers use compact JSON. This is
/// display-only (`Parity-exempt`: Python's dict/list spelling uses single
/// quotes; the contract passes options through untouched).
pub fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Null => "None".to_string(),
        Value::Number(number) => number.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// What the writer is told of one thing the queen she wrote to said.
///
/// Parity: `queen_mail.py::_reply_text`.
pub fn reply_text(output: &QueenOutput) -> String {
    match output.kind {
        OutputKind::Message => output.text.trim().to_string(),
        OutputKind::Error => format!("(Her reply failed: {})", output.text.trim()),
        OutputKind::Question => {
            let asked: Vec<String> = output
                .questions
                .iter()
                .map(|question| {
                    let choices = match &question.options {
                        Some(options) if !options.is_empty() => format!(
                            " ({})",
                            options
                                .iter()
                                .map(python_str)
                                .collect::<Vec<_>>()
                                .join(" / ")
                        ),
                        _ => String::new(),
                    };
                    format!("{}{}", question.prompt, choices)
                })
                .collect();
            format!("(She asks:) {}", asked.join("\n"))
        }
        OutputKind::Files => format!(
            "(She attached: {})",
            output
                .files
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        OutputKind::Idle => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reply_text_matches_upstream_kinds() {
        assert_eq!(
            reply_text(&QueenOutput::message("s", "  hi  ")),
            "hi".to_string()
        );
        assert_eq!(
            reply_text(&QueenOutput::error("s", " boom ")),
            "(Her reply failed: boom)"
        );
        let question = QueenOutput::question(
            "s",
            vec![Question {
                id: "q1".into(),
                prompt: "Which city?".into(),
                options: Some(vec![json!("上海"), json!("Beijing")]),
            }],
        );
        assert_eq!(
            reply_text(&question),
            "(She asks:) Which city? (上海 / Beijing)"
        );
        let files = QueenOutput::files("s", vec![PathBuf::from("/tmp/狐狸.png")]);
        assert_eq!(reply_text(&files), "(She attached: /tmp/狐狸.png)");
        assert_eq!(reply_text(&QueenOutput::idle("s")), "");
    }

    #[test]
    fn question_parsing_keeps_unicode_and_ignores_non_objects() {
        let value = json!([
            {"id": "q1", "prompt": "问题?", "options": ["甲", {"label": "乙"}]},
            "not a question",
            {"id": "q2", "prompt": "?"}
        ]);
        let questions = Question::list_from_value(Some(&value));
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].id, "q1");
        assert_eq!(questions[0].prompt, "问题?");
        assert_eq!(questions[1].options, None);
    }

    #[test]
    fn output_kind_wire_names() {
        for (kind, wire) in [
            (OutputKind::Message, "message"),
            (OutputKind::Question, "question"),
            (OutputKind::Error, "error"),
            (OutputKind::Files, "files"),
            (OutputKind::Idle, "idle"),
        ] {
            assert_eq!(kind.as_str(), wire);
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(wire));
        }
    }
}
