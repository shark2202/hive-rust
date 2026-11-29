//! Stream event types and their JSON (de)serialization.
//!
//! Trace: RT-02. Upstream: `framework/llm/stream_events.py`. Reference:
//! `go_hive/go-hive/internal/llm/stream_events.go`.
//!
//! The Python layer exposes a discriminated union of frozen dataclasses. Here
//! it is a serde enum internally tagged on `"type"`, so `serde_json` produces
//! exactly the `asdict()` shapes upstream consumers expect.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A discriminated union of every event a streaming LLM call can produce.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// A chunk of text produced by the LLM.
    TextDelta {
        #[serde(default)]
        content: String,
        #[serde(default)]
        snapshot: String,
    },
    /// Text generation is complete.
    TextEnd {
        #[serde(default)]
        full_text: String,
    },
    /// The LLM has requested a tool call.
    ToolCall {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        tool_name: String,
        #[serde(default)]
        tool_input: Map<String, Value>,
    },
    /// Result of executing a tool call.
    ToolResult {
        #[serde(default)]
        tool_use_id: String,
        #[serde(default)]
        content: String,
        #[serde(default)]
        is_error: bool,
    },
    /// The LLM has started a reasoning/thinking block.
    ReasoningStart,
    /// A chunk of reasoning/thinking content.
    ReasoningDelta {
        #[serde(default)]
        content: String,
    },
    /// The LLM has finished generating.
    Finish {
        #[serde(default)]
        stop_reason: String,
        #[serde(default)]
        input_tokens: i64,
        #[serde(default)]
        output_tokens: i64,
        #[serde(default)]
        cached_tokens: i64,
        #[serde(default)]
        cache_creation_tokens: i64,
        #[serde(default)]
        cost_usd: f64,
        #[serde(default)]
        credits: Option<f64>,
        #[serde(default)]
        model: String,
        #[serde(default)]
        thinking_blocks: Vec<Map<String, Value>>,
        #[serde(default)]
        reasoning_content: String,
    },
    /// An error occurred during streaming.
    Error {
        #[serde(default)]
        error: String,
        #[serde(default)]
        recoverable: bool,
        #[serde(default)]
        error_type: Option<String>,
        #[serde(default)]
        upstream_status: Option<i64>,
    },
}

impl StreamEvent {
    /// The upstream `type` literal.
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::TextDelta { .. } => "text_delta",
            Self::TextEnd { .. } => "text_end",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::ReasoningStart => "reasoning_start",
            Self::ReasoningDelta { .. } => "reasoning_delta",
            Self::Finish { .. } => "finish",
            Self::Error { .. } => "error",
        }
    }

    /// Convenience constructor matching `TextDeltaEvent(content=..., snapshot=...)`.
    pub fn text_delta(content: impl Into<String>, snapshot: impl Into<String>) -> Self {
        Self::TextDelta {
            content: content.into(),
            snapshot: snapshot.into(),
        }
    }

    /// Convenience constructor matching `TextEndEvent(full_text=...)`.
    pub fn text_end(full_text: impl Into<String>) -> Self {
        Self::TextEnd {
            full_text: full_text.into(),
        }
    }
}

/// Every stream event type literal, in the union's declaration order.
pub fn all_stream_event_types() -> [&'static str; 8] {
    [
        "text_delta",
        "text_end",
        "tool_call",
        "tool_result",
        "reasoning_start",
        "reasoning_delta",
        "finish",
        "error",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn to_value(event: &StreamEvent) -> Value {
        serde_json::to_value(event).unwrap()
    }

    // Parity: core/tests/test_stream_events.py::TestEventDefaults::test_default_construction
    #[test]
    fn every_variant_has_a_type_literal() {
        let events = [
            StreamEvent::TextDelta {
                content: String::new(),
                snapshot: String::new(),
            },
            StreamEvent::TextEnd {
                full_text: String::new(),
            },
            StreamEvent::ToolCall {
                tool_use_id: String::new(),
                tool_name: String::new(),
                tool_input: Map::new(),
            },
            StreamEvent::ToolResult {
                tool_use_id: String::new(),
                content: String::new(),
                is_error: false,
            },
            StreamEvent::ReasoningStart,
            StreamEvent::ReasoningDelta {
                content: String::new(),
            },
            StreamEvent::Finish {
                stop_reason: String::new(),
                input_tokens: 0,
                output_tokens: 0,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: 0.0,
                credits: None,
                model: String::new(),
                thinking_blocks: Vec::new(),
                reasoning_content: String::new(),
            },
            StreamEvent::Error {
                error: String::new(),
                recoverable: false,
                error_type: None,
                upstream_status: None,
            },
        ];
        for event in &events {
            assert!(!event.event_type().is_empty());
        }
    }

    // Parity: core/tests/test_stream_events.py::TestTypeLiterals::test_type_value
    #[test]
    fn type_values_match_upstream_literals() {
        assert_eq!(StreamEvent::text_delta("", "").event_type(), "text_delta");
        assert_eq!(StreamEvent::text_end("").event_type(), "text_end");
        assert_eq!(StreamEvent::ReasoningStart.event_type(), "reasoning_start");
        assert_eq!(all_stream_event_types().len(), 8);
    }

    // Parity: core/tests/test_stream_events.py::TestEventSerialization::test_text_delta_asdict
    #[test]
    fn text_delta_serializes_like_asdict() {
        let value = to_value(&StreamEvent::text_delta("chunk", "full chunk"));
        assert_eq!(
            value,
            json!({"type": "text_delta", "content": "chunk", "snapshot": "full chunk"})
        );
    }

    // Parity: core/tests/test_stream_events.py::TestEventSerialization::test_tool_call_asdict
    #[test]
    fn tool_call_serializes_with_input_map() {
        let value = to_value(&StreamEvent::ToolCall {
            tool_use_id: "id_1".into(),
            tool_name: "calc".into(),
            tool_input: json!({"expression": "2+2"}).as_object().unwrap().clone(),
        });
        assert_eq!(value["type"], "tool_call");
        assert_eq!(value["tool_name"], "calc");
        assert_eq!(value["tool_input"], json!({"expression": "2+2"}));
    }

    // Parity: core/tests/test_stream_events.py::TestEventSerialization::test_finish_asdict
    #[test]
    fn finish_serializes_all_fields_including_nulls() {
        let value = to_value(&StreamEvent::Finish {
            stop_reason: "stop".into(),
            input_tokens: 10,
            output_tokens: 20,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: 0.0,
            credits: None,
            model: "gpt-4".into(),
            thinking_blocks: Vec::new(),
            reasoning_content: String::new(),
        });
        assert_eq!(
            value,
            json!({
                "type": "finish",
                "stop_reason": "stop",
                "input_tokens": 10,
                "output_tokens": 20,
                "cached_tokens": 0,
                "cache_creation_tokens": 0,
                "cost_usd": 0.0,
                "credits": null,
                "model": "gpt-4",
                "thinking_blocks": [],
                "reasoning_content": "",
            })
        );
    }

    // Parity: core/tests/test_stream_events.py::TestEventSerialization::test_asdict_keys_match_fields
    #[test]
    fn serialized_keys_match_upstream_fields() {
        let cases: [(StreamEvent, Vec<&str>); 8] = [
            (
                StreamEvent::text_delta("", ""),
                vec!["type", "content", "snapshot"],
            ),
            (StreamEvent::text_end(""), vec!["type", "full_text"]),
            (
                StreamEvent::ToolCall {
                    tool_use_id: String::new(),
                    tool_name: String::new(),
                    tool_input: Map::new(),
                },
                vec!["type", "tool_use_id", "tool_name", "tool_input"],
            ),
            (
                StreamEvent::ToolResult {
                    tool_use_id: String::new(),
                    content: String::new(),
                    is_error: false,
                },
                vec!["type", "tool_use_id", "content", "is_error"],
            ),
            (StreamEvent::ReasoningStart, vec!["type"]),
            (
                StreamEvent::ReasoningDelta {
                    content: String::new(),
                },
                vec!["type", "content"],
            ),
            (
                StreamEvent::Finish {
                    stop_reason: String::new(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    credits: None,
                    model: String::new(),
                    thinking_blocks: Vec::new(),
                    reasoning_content: String::new(),
                },
                vec![
                    "type",
                    "stop_reason",
                    "input_tokens",
                    "output_tokens",
                    "cached_tokens",
                    "cache_creation_tokens",
                    "cost_usd",
                    "credits",
                    "model",
                    "thinking_blocks",
                    "reasoning_content",
                ],
            ),
            (
                StreamEvent::Error {
                    error: String::new(),
                    recoverable: false,
                    error_type: None,
                    upstream_status: None,
                },
                vec![
                    "type",
                    "error",
                    "recoverable",
                    "error_type",
                    "upstream_status",
                ],
            ),
        ];
        for (event, expected) in cases {
            let mut keys: Vec<String> = to_value(&event)
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            keys.sort();
            let mut expected: Vec<String> = expected.into_iter().map(str::to_string).collect();
            expected.sort();
            assert_eq!(keys, expected, "{}", event.event_type());
        }
    }

    // Parity: core/tests/test_stream_events.py::TestStreamEventUnion::test_union_has_exactly_expected_members
    #[test]
    fn union_members_are_exactly_expected() {
        assert_eq!(
            all_stream_event_types(),
            [
                "text_delta",
                "text_end",
                "tool_call",
                "tool_result",
                "reasoning_start",
                "reasoning_delta",
                "finish",
                "error",
            ]
        );
    }

    // Parity-exempt: Python dataclasses round-trip through asdict()/constructors;
    // the serde round-trip is the Rust equivalent of that contract.
    #[test]
    fn round_trips_through_json() {
        let events = [
            StreamEvent::text_delta("d", "snap"),
            StreamEvent::text_end("all"),
            StreamEvent::ToolCall {
                tool_use_id: "t".into(),
                tool_name: "n".into(),
                tool_input: json!({"a": 1}).as_object().unwrap().clone(),
            },
            StreamEvent::ToolResult {
                tool_use_id: "t".into(),
                content: "c".into(),
                is_error: true,
            },
            StreamEvent::ReasoningStart,
            StreamEvent::ReasoningDelta {
                content: "think".into(),
            },
            StreamEvent::Finish {
                stop_reason: "end_turn".into(),
                input_tokens: 1,
                output_tokens: 2,
                cached_tokens: 3,
                cache_creation_tokens: 4,
                cost_usd: 0.5,
                credits: Some(9.0),
                model: "m".into(),
                thinking_blocks: vec![json!({"type": "thinking"}).as_object().unwrap().clone()],
                reasoning_content: "r".into(),
            },
            StreamEvent::Error {
                error: "boom".into(),
                recoverable: true,
                error_type: Some("rate_limit".into()),
                upstream_status: Some(429),
            },
        ];
        for event in events {
            let encoded = serde_json::to_string(&event).unwrap();
            let decoded: StreamEvent = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, event);
        }
    }

    // Parity-exempt: upstream dataclass defaults; serde `default` keeps partial
    // payloads constructible the same way.
    #[test]
    fn missing_fields_use_upstream_defaults() {
        let decoded: StreamEvent = serde_json::from_str(r#"{"type":"text_delta"}"#).unwrap();
        assert_eq!(decoded, StreamEvent::text_delta("", ""));
        let decoded: StreamEvent = serde_json::from_str(r#"{"type":"reasoning_start"}"#).unwrap();
        assert_eq!(decoded, StreamEvent::ReasoningStart);
        let decoded: StreamEvent =
            serde_json::from_str(r#"{"type":"finish","model":"m"}"#).unwrap();
        assert_eq!(
            decoded,
            StreamEvent::Finish {
                stop_reason: String::new(),
                input_tokens: 0,
                output_tokens: 0,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: 0.0,
                credits: None,
                model: "m".into(),
                thinking_blocks: Vec::new(),
                reasoning_content: String::new(),
            }
        );
    }

    #[test]
    fn error_event_serializes_optional_fields_as_null() {
        let value = to_value(&StreamEvent::Error {
            error: "x".into(),
            recoverable: false,
            error_type: None,
            upstream_status: None,
        });
        assert_eq!(value["error_type"], Value::Null);
        assert_eq!(value["upstream_status"], Value::Null);
    }
}
