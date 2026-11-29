//! Message model and `NodeConversation` (history, projection, persistence).
//!
//! Parity: `framework/agent_loop/conversation.py` (1873 lines). The message
//! projection, orphan repair, image hoisting, dedup guard, token estimate,
//! compaction trigger and cursor persistence follow upstream exactly.
//!
//! Python string indexing counts characters, Rust counts bytes (R-013), so
//! every truncation here uses [`char`] boundaries.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::compaction::{COMPACTABLE_TOOLS, microcompact};
use crate::config::LoopConfig;
use crate::store::{ConversationStore, StoreResult, cursor_next_seq, update_cursor_next_seq};

/// `__legacy_run__` — run id for pre-migration data.
pub const LEGACY_RUN_ID: &str = "__legacy_run__";

/// True when `run_id` represents pre-migration (no run boundary) data.
///
/// Parity: `conversation.py::is_legacy_run_id`.
pub fn is_legacy_run_id(run_id: Option<&str>) -> bool {
    match run_id {
        None => true,
        Some(value) => value == LEGACY_RUN_ID,
    }
}

/// One message role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
    Tool,
}

impl MessageRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }
}

/// A single message in a conversation.
///
/// Parity: `conversation.py::Message` (all fields preserved so storage
/// round-trips are lossless).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub seq: i64,
    pub role: MessageRole,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub phase_id: Option<String>,
    #[serde(default)]
    pub is_transition_marker: bool,
    #[serde(default)]
    pub is_client_input: bool,
    #[serde(default)]
    pub image_content: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    pub is_skill_content: bool,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub is_system_reminder: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub inherited_from: Option<String>,
    #[serde(default)]
    pub is_trigger: bool,
    #[serde(default)]
    pub thinking_blocks: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub images: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    pub spillover_path: Option<String>,
}

impl Message {
    pub fn new(seq: i64, role: MessageRole, content: impl Into<String>) -> Self {
        Self {
            seq,
            role,
            content: content.into(),
            tool_use_id: None,
            tool_calls: None,
            is_error: false,
            phase_id: None,
            is_transition_marker: false,
            is_client_input: false,
            image_content: None,
            is_skill_content: false,
            run_id: None,
            is_system_reminder: false,
            truncated: false,
            inherited_from: None,
            is_trigger: false,
            thinking_blocks: None,
            reasoning_content: None,
            images: None,
            spillover_path: None,
        }
    }

    /// Convert to the OpenAI-format dict sent to the provider.
    ///
    /// Parity: `Message.to_llm_dict`.
    pub fn to_llm_dict(&self) -> Map<String, Value> {
        let mut dict = Map::new();
        match self.role {
            MessageRole::User => {
                dict.insert("role".into(), Value::String("user".into()));
                if let Some(images) = &self.image_content {
                    let mut blocks: Vec<Value> = Vec::new();
                    if !self.content.is_empty() {
                        blocks.push(serde_json::json!({"type": "text", "text": self.content}));
                    }
                    blocks.extend(images.iter().cloned().map(Value::Object));
                    dict.insert("content".into(), Value::Array(blocks));
                } else {
                    dict.insert("content".into(), Value::String(self.content.clone()));
                }
            }
            MessageRole::Assistant => {
                dict.insert("role".into(), Value::String("assistant".into()));
                if let Some(tool_calls) = &self.tool_calls {
                    dict.insert(
                        "tool_calls".into(),
                        Value::Array(tool_calls.iter().cloned().map(Value::Object).collect()),
                    );
                    dict.insert(
                        "content".into(),
                        if self.content.is_empty() {
                            Value::Null
                        } else {
                            Value::String(self.content.clone())
                        },
                    );
                } else {
                    dict.insert("content".into(), Value::String(self.content.clone()));
                }
                if let Some(blocks) = &self.thinking_blocks {
                    dict.insert(
                        "thinking_blocks".into(),
                        Value::Array(blocks.iter().cloned().map(Value::Object).collect()),
                    );
                }
                if let Some(reasoning) = &self.reasoning_content
                    && !reasoning.is_empty()
                {
                    dict.insert("reasoning_content".into(), Value::String(reasoning.clone()));
                }
            }
            MessageRole::Tool => {
                let content = if self.is_error {
                    format!("ERROR: {}", self.content)
                } else {
                    self.content.clone()
                };
                dict.insert("role".into(), Value::String("tool".into()));
                dict.insert(
                    "tool_call_id".into(),
                    self.tool_use_id
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                if let Some(images) = &self.image_content {
                    let mut blocks = vec![serde_json::json!({"type": "text", "text": content})];
                    blocks.extend(images.iter().cloned().map(Value::Object));
                    dict.insert("content".into(), Value::Array(blocks));
                } else {
                    dict.insert("content".into(), Value::String(content));
                }
            }
        }
        dict
    }

    /// Serialize all non-default fields for persistence.
    ///
    /// Parity: `Message.to_storage_dict` (omits `None` / default-`False`).
    pub fn to_storage_dict(&self) -> Value {
        let mut dict = Map::new();
        dict.insert("seq".into(), Value::from(self.seq));
        dict.insert("role".into(), Value::String(self.role.as_str().into()));
        dict.insert("content".into(), Value::String(self.content.clone()));
        if let Some(tool_use_id) = &self.tool_use_id {
            dict.insert("tool_use_id".into(), Value::String(tool_use_id.clone()));
        }
        if let Some(tool_calls) = &self.tool_calls {
            dict.insert(
                "tool_calls".into(),
                Value::Array(tool_calls.iter().cloned().map(Value::Object).collect()),
            );
        }
        if self.is_error {
            dict.insert("is_error".into(), Value::Bool(true));
        }
        if let Some(phase_id) = &self.phase_id {
            dict.insert("phase_id".into(), Value::String(phase_id.clone()));
        }
        if self.is_transition_marker {
            dict.insert("is_transition_marker".into(), Value::Bool(true));
        }
        if self.is_client_input {
            dict.insert("is_client_input".into(), Value::Bool(true));
        }
        if let Some(images) = &self.image_content {
            dict.insert(
                "image_content".into(),
                Value::Array(images.iter().cloned().map(Value::Object).collect()),
            );
        }
        if self.is_skill_content {
            dict.insert("is_skill_content".into(), Value::Bool(true));
        }
        if let Some(run_id) = &self.run_id {
            dict.insert("run_id".into(), Value::String(run_id.clone()));
        }
        if self.is_system_reminder {
            dict.insert("is_system_reminder".into(), Value::Bool(true));
        }
        if self.truncated {
            dict.insert("truncated".into(), Value::Bool(true));
        }
        if let Some(inherited_from) = &self.inherited_from {
            dict.insert(
                "inherited_from".into(),
                Value::String(inherited_from.clone()),
            );
        }
        if self.is_trigger {
            dict.insert("is_trigger".into(), Value::Bool(true));
        }
        if let Some(blocks) = &self.thinking_blocks {
            dict.insert(
                "thinking_blocks".into(),
                Value::Array(blocks.iter().cloned().map(Value::Object).collect()),
            );
        }
        if let Some(reasoning) = &self.reasoning_content {
            dict.insert("reasoning_content".into(), Value::String(reasoning.clone()));
        }
        if let Some(images) = &self.images {
            dict.insert(
                "images".into(),
                Value::Array(images.iter().cloned().map(Value::Object).collect()),
            );
        }
        if let Some(path) = &self.spillover_path {
            dict.insert("spillover_path".into(), Value::String(path.clone()));
        }
        Value::Object(dict)
    }

    /// Deserialize from a storage dict.
    ///
    /// Parity: `Message.from_storage_dict` (including the legacy
    /// `is_system_nudge` fallback).
    pub fn from_storage_dict(data: &Map<String, Value>) -> Result<Self, String> {
        let seq = data
            .get("seq")
            .and_then(Value::as_i64)
            .ok_or_else(|| "message seq must be an integer".to_string())?;
        let role = data
            .get("role")
            .and_then(Value::as_str)
            .and_then(MessageRole::parse)
            .ok_or_else(|| "message role must be user/assistant/tool".to_string())?;
        let content = data
            .get("content")
            .map(|value| match value {
                Value::String(text) => text.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        let map_field = |key: &str| -> Option<Vec<Map<String, Value>>> {
            data.get(key).and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_object().cloned())
                    .collect()
            })
        };
        let string_field = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
        let bool_field = |key: &str| data.get(key).and_then(Value::as_bool).unwrap_or(false);
        Ok(Self {
            seq,
            role,
            content,
            tool_use_id: string_field("tool_use_id"),
            tool_calls: map_field("tool_calls"),
            is_error: bool_field("is_error"),
            phase_id: string_field("phase_id"),
            is_transition_marker: bool_field("is_transition_marker"),
            is_client_input: bool_field("is_client_input"),
            image_content: map_field("image_content"),
            is_skill_content: bool_field("is_skill_content"),
            run_id: string_field("run_id"),
            is_system_reminder: data
                .get("is_system_reminder")
                .and_then(Value::as_bool)
                .or_else(|| data.get("is_system_nudge").and_then(Value::as_bool))
                .unwrap_or(false),
            truncated: bool_field("truncated"),
            inherited_from: string_field("inherited_from"),
            is_trigger: bool_field("is_trigger"),
            thinking_blocks: map_field("thinking_blocks"),
            reasoning_content: string_field("reasoning_content"),
            images: map_field("images"),
            spillover_path: string_field("spillover_path"),
        })
    }

    /// Deserialize from a JSON value (storage part).
    pub fn from_storage_value(value: &Value) -> Result<Self, String> {
        let map = value
            .as_object()
            .ok_or_else(|| "storage part must be an object".to_string())?;
        Self::from_storage_dict(map)
    }
}

/// Collect `attach_file` chip URLs from the current turn's tool messages.
///
/// Parity: `conversation.py::_collect_attach_file_chip_urls`.
pub fn collect_attach_file_chip_urls(messages: &[Message]) -> Vec<Map<String, Value>> {
    let boundary = messages
        .iter()
        .rposition(|message| message.role == MessageRole::Assistant)
        .map(|index| index + 1)
        .unwrap_or(0);
    let mut images = Vec::new();
    for message in &messages[boundary..] {
        if message.role != MessageRole::Tool {
            continue;
        }
        if !message.content.contains("hive_attachment_url")
            || !message.content.contains("\"attached\"")
        {
            continue;
        }
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&message.content) else {
            continue;
        };
        let Some(Value::Array(attached)) = data.get("attached") else {
            continue;
        };
        for entry in attached {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let Some(url) = entry.get("hive_attachment_url").and_then(Value::as_str) else {
                continue;
            };
            if url.is_empty() {
                continue;
            }
            let mut image = Map::new();
            image.insert("type".into(), Value::String("image_url".into()));
            image.insert("image_url".into(), serde_json::json!({"url": url}));
            image.insert(
                "filename".into(),
                entry
                    .get("filename")
                    .and_then(Value::as_str)
                    .map(|name| Value::String(name.to_string()))
                    .unwrap_or(Value::Null),
            );
            images.push(image);
        }
    }
    images
}

/// Extract the spillover filename from a tool-result annotation.
///
/// Parity: `conversation.py::_extract_spillover_filename`.
pub(crate) fn extract_spillover_filename(content: &str) -> Option<String> {
    let patterns = [
        r"(?i)[Ff]ull result at:\s*(\S+)",
        r"\)\s+at\s+(/\S+)",
        r"(?i)[Ss]aved at:\s*(\S+)",
    ];
    for pattern in patterns {
        let regex = regex::Regex::new(pattern).ok()?;
        if let Some(captures) = regex.captures(content)
            && let Some(found) = captures.get(1)
        {
            return Some(
                found
                    .as_str()
                    .trim_end_matches(['.', ',', ';', ':'])
                    .to_string(),
            );
        }
    }
    let legacy = regex::Regex::new(r"(?i)[Ss]aved to '([^']+)'").ok()?;
    legacy
        .captures(content)
        .and_then(|captures| captures.get(1))
        .map(|found| found.as_str().to_string())
}

/// Build a compact tool-call history for compaction summaries.
///
/// Parity: `conversation.py::extract_tool_call_history`.
pub fn extract_tool_call_history(messages: &[Message], max_entries: usize) -> String {
    use std::collections::HashMap;

    let mut tool_calls_detail: Vec<(String, Vec<String>)> = Vec::new();
    let mut outputs_set: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for message in messages {
        if message.role == MessageRole::Assistant
            && let Some(tool_calls) = &message.tool_calls
        {
            for call in tool_calls {
                let function = call.get("function").and_then(Value::as_object);
                let name = function
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let args: Map<String, Value> = function
                    .and_then(|f| f.get("arguments"))
                    .and_then(|raw| match raw {
                        Value::String(text) => serde_json::from_str::<Value>(text).ok(),
                        other => Some(other.clone()),
                    })
                    .and_then(|value| value.as_object().cloned())
                    .unwrap_or_default();
                let summary = match name.as_str() {
                    "web_search" => args
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    "web_scrape" => args
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    "terminal_exec" => args
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    _ => String::new(),
                };
                match tool_calls_detail.iter_mut().find(|(key, _)| key == &name) {
                    Some((_, inputs)) => inputs.push(summary),
                    None => tool_calls_detail.push((name.clone(), vec![summary])),
                }
                if name == "set_output"
                    && let Some(key) = args.get("key").and_then(Value::as_str)
                {
                    outputs_set.push(key.to_string());
                }
            }
        }
        if message.role == MessageRole::Tool && message.is_error {
            let preview: String = message
                .content
                .chars()
                .take(120)
                .collect::<String>()
                .replace('\n', " ");
            errors.push(preview);
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if !tool_calls_detail.is_empty() {
        let mut lines = Vec::new();
        for (name, inputs) in tool_calls_detail.iter().take(max_entries) {
            let count = inputs.len();
            let non_empty: Vec<&String> = inputs.iter().filter(|text| !text.is_empty()).collect();
            if non_empty.is_empty() {
                lines.push(format!("  {name} ({count}x)"));
            } else {
                let detail: Vec<String> = non_empty
                    .iter()
                    .take(8)
                    .map(|text| format!("    - {}", text.chars().take(120).collect::<String>()))
                    .collect();
                lines.push(format!("  {name} ({count}x):\n{}", detail.join("\n")));
            }
        }
        parts.push(format!("TOOLS ALREADY CALLED:\n{}", lines.join("\n")));
    }
    if !outputs_set.is_empty() {
        let mut seen = HashMap::new();
        let unique: Vec<&String> = outputs_set
            .iter()
            .filter(|key| seen.insert((*key).clone(), ()).is_none())
            .collect();
        let names: Vec<&str> = unique.iter().map(|key| key.as_str()).collect();
        parts.push(format!("OUTPUTS SET: {}", names.join(", ")));
    }
    if !errors.is_empty() {
        let rows: Vec<String> = errors
            .iter()
            .take(10)
            .map(|error| format!("  - {error}"))
            .collect();
        parts.push(format!("ERRORS (do NOT retry these):\n{}", rows.join("\n")));
    }
    parts.join("\n\n")
}

/// Message history with optional write-through persistence.
///
/// Parity: `conversation.py::NodeConversation`.
#[derive(Clone)]
pub struct NodeConversation {
    system_prompt: String,
    system_prompt_static: String,
    system_prompt_dynamic_suffix: String,
    max_context_tokens: i64,
    compaction_threshold: f64,
    compaction_buffer_tokens: Option<i64>,
    compaction_buffer_ratio: Option<f64>,
    compaction_warning_buffer_tokens: Option<i64>,
    output_keys: Option<Vec<String>>,
    store: Option<Arc<dyn ConversationStore>>,
    messages: Vec<Message>,
    next_seq: i64,
    meta_persisted: bool,
    last_api_input_tokens: Option<i64>,
    current_phase: Option<String>,
    run_id: Option<String>,
    microcompact_inflight: bool,
}

impl NodeConversation {
    /// Construct an in-memory (or write-through) conversation.
    ///
    /// Parity: `NodeConversation.__init__`.
    pub fn new(
        system_prompt: impl Into<String>,
        config: &LoopConfig,
        output_keys: Option<Vec<String>>,
        store: Option<Arc<dyn ConversationStore>>,
        run_id: Option<String>,
    ) -> Self {
        let system_prompt = system_prompt.into();
        Self {
            system_prompt_static: system_prompt.clone(),
            system_prompt,
            system_prompt_dynamic_suffix: String::new(),
            max_context_tokens: config.max_context_tokens,
            compaction_threshold: 0.8,
            compaction_buffer_tokens: Some(config.compaction_buffer_tokens),
            compaction_buffer_ratio: Some(config.compaction_buffer_ratio),
            compaction_warning_buffer_tokens: Some(config.compaction_warning_buffer_tokens),
            output_keys,
            store,
            messages: Vec::new(),
            next_seq: 0,
            meta_persisted: false,
            last_api_input_tokens: None,
            current_phase: None,
            run_id,
            microcompact_inflight: false,
        }
    }

    /// Construct with the bare upstream defaults (180k window, 8k+40%
    /// compaction headroom), no store.
    pub fn with_system_prompt(system_prompt: impl Into<String>) -> Self {
        Self::new(system_prompt, &LoopConfig::default(), None, None, None)
    }

    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    pub fn system_prompt_static(&self) -> &str {
        &self.system_prompt_static
    }

    pub fn system_prompt_dynamic_suffix(&self) -> &str {
        &self.system_prompt_dynamic_suffix
    }

    pub fn max_context_tokens(&self) -> i64 {
        self.max_context_tokens
    }

    pub fn output_keys(&self) -> Option<&[String]> {
        self.output_keys.as_deref()
    }

    pub fn store(&self) -> Option<&Arc<dyn ConversationStore>> {
        self.store.as_ref()
    }

    pub fn set_max_context_tokens(&mut self, tokens: i64) {
        self.max_context_tokens = tokens;
    }

    pub fn set_output_keys(&mut self, keys: Option<Vec<String>>) {
        self.output_keys = keys;
    }

    /// Update the system prompt, optionally splitting static/suffix.
    ///
    /// Parity: `NodeConversation.update_system_prompt`.
    pub fn update_system_prompt(
        &mut self,
        new_prompt: impl Into<String>,
        dynamic_suffix: Option<&str>,
    ) {
        let new_prompt = new_prompt.into();
        match dynamic_suffix {
            None => {
                self.system_prompt = new_prompt.clone();
                self.system_prompt_static = new_prompt;
                self.system_prompt_dynamic_suffix = String::new();
            }
            Some(suffix) => {
                self.system_prompt_static = new_prompt.clone();
                self.system_prompt_dynamic_suffix = suffix.to_string();
                self.system_prompt = if suffix.is_empty() {
                    new_prompt
                } else {
                    format!("{new_prompt}\n\n{suffix}")
                };
            }
        }
        self.meta_persisted = false;
    }

    pub fn set_current_phase(&mut self, phase_id: impl Into<String>) {
        self.current_phase = Some(phase_id.into());
    }

    pub fn current_phase(&self) -> Option<&str> {
        self.current_phase.as_deref()
    }

    pub fn messages(&self) -> Vec<Message> {
        self.messages.clone()
    }

    /// Mutable message slice for in-crate compaction passes.
    pub(crate) fn messages_mut(&mut self) -> &mut Vec<Message> {
        &mut self.messages
    }

    /// Drop the cached provider token count so the char heuristic is used.
    pub(crate) fn invalidate_token_count(&mut self) {
        self.last_api_input_tokens = None;
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    /// One turn = one user message.
    pub fn turn_count(&self) -> usize {
        self.messages
            .iter()
            .filter(|message| message.role == MessageRole::User)
            .count()
    }

    pub fn next_seq(&self) -> i64 {
        self.next_seq
    }

    pub async fn add_user_message(&mut self, content: impl Into<String>) -> StoreResult<Message> {
        let mut message = Message::new(self.next_seq, MessageRole::User, content);
        message.phase_id = self.current_phase.clone();
        message.run_id = self.run_id.clone();
        self.push_message(message).await
    }

    /// Add a user message with the full upstream flag surface.
    pub async fn add_user_message_with(
        &mut self,
        content: impl Into<String>,
        is_transition_marker: bool,
        is_client_input: bool,
        image_content: Option<Vec<Map<String, Value>>>,
        is_system_reminder: bool,
        is_trigger: bool,
    ) -> StoreResult<Message> {
        let mut message = Message::new(self.next_seq, MessageRole::User, content);
        message.phase_id = self.current_phase.clone();
        message.run_id = self.run_id.clone();
        message.is_transition_marker = is_transition_marker;
        message.is_client_input = is_client_input;
        message.image_content = image_content;
        message.is_system_reminder = is_system_reminder;
        message.is_trigger = is_trigger;
        self.push_message(message).await
    }

    pub async fn add_assistant_message(
        &mut self,
        content: impl Into<String>,
        tool_calls: Option<Vec<Map<String, Value>>>,
    ) -> StoreResult<Message> {
        self.add_assistant_message_with(content, tool_calls, false, None, None)
            .await
    }

    pub async fn add_assistant_message_with(
        &mut self,
        content: impl Into<String>,
        tool_calls: Option<Vec<Map<String, Value>>>,
        truncated: bool,
        thinking_blocks: Option<Vec<Map<String, Value>>>,
        reasoning_content: Option<String>,
    ) -> StoreResult<Message> {
        let images = collect_attach_file_chip_urls(&self.messages);
        let mut message = Message::new(self.next_seq, MessageRole::Assistant, content);
        message.tool_calls = tool_calls;
        message.phase_id = self.current_phase.clone();
        message.run_id = self.run_id.clone();
        message.truncated = truncated;
        message.thinking_blocks = thinking_blocks.filter(|blocks| !blocks.is_empty());
        message.reasoning_content = reasoning_content.filter(|text| !text.is_empty());
        message.images = if images.is_empty() {
            None
        } else {
            Some(images)
        };
        self.push_message(message).await
    }

    pub async fn add_tool_result(
        &mut self,
        tool_use_id: &str,
        content: impl Into<String>,
    ) -> StoreResult<Message> {
        self.add_tool_result_with(tool_use_id, content, false, None, false, None)
            .await
    }

    /// Add a tool result with the upstream dedup guard and proactive
    /// microcompaction.
    ///
    /// Parity: `NodeConversation.add_tool_result`.
    pub async fn add_tool_result_with(
        &mut self,
        tool_use_id: &str,
        content: impl Into<String>,
        is_error: bool,
        image_content: Option<Vec<Map<String, Value>>>,
        is_skill_content: bool,
        spillover_path: Option<String>,
    ) -> StoreResult<Message> {
        // Dedup guard: Anthropic accepts one result per tool_call.
        if let Some(existing) = self.messages.iter().rev().find(|message| {
            message.role == MessageRole::Tool && message.tool_use_id.as_deref() == Some(tool_use_id)
        }) {
            return Ok(existing.clone());
        }
        let mut message = Message::new(self.next_seq, MessageRole::Tool, content);
        message.tool_use_id = Some(tool_use_id.to_string());
        message.is_error = is_error;
        message.phase_id = self.current_phase.clone();
        message.image_content = image_content;
        message.is_skill_content = is_skill_content;
        message.run_id = self.run_id.clone();
        message.spillover_path = spillover_path;
        let message = self.push_message(message).await?;

        if !is_error && !is_skill_content && !self.microcompact_inflight {
            self.microcompact_inflight = true;
            if let Some(tool_name) = self.find_tool_name_for_use_id(tool_use_id)
                && COMPACTABLE_TOOLS.contains(&tool_name.as_str())
            {
                microcompact(self, crate::compaction::MICROCOMPACT_KEEP_RECENT);
            }
            self.microcompact_inflight = false;
        }
        Ok(message)
    }

    async fn push_message(&mut self, message: Message) -> StoreResult<Message> {
        self.messages.push(message.clone());
        self.next_seq += 1;
        self.last_api_input_tokens = None;
        self.persist(&message).await?;
        Ok(message)
    }

    /// Look up the function name behind a tool_use_id.
    ///
    /// Parity: `NodeConversation._find_tool_name_for_use_id`.
    pub fn find_tool_name_for_use_id(&self, tool_use_id: &str) -> Option<String> {
        for message in self.messages.iter().rev() {
            let Some(tool_calls) = &message.tool_calls else {
                continue;
            };
            for call in tool_calls {
                if call.get("id").and_then(Value::as_str) == Some(tool_use_id) {
                    return call
                        .get("function")
                        .and_then(Value::as_object)
                        .and_then(|function| function.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
        }
        None
    }

    /// Most recent assistant message that issued `(name, canonical args)` and
    /// got a non-error result, within the last N assistant turns.
    ///
    /// Parity: `NodeConversation.find_completed_tool_call`.
    pub fn find_completed_tool_call(
        &self,
        name: &str,
        tool_input: &Map<String, Value>,
        within_last_turns: usize,
    ) -> Option<Message> {
        let target = canonical_json(tool_input);
        let mut assistant_turns_seen = 0usize;
        for (index, message) in self.messages.iter().enumerate().rev() {
            if message.role != MessageRole::Assistant {
                continue;
            }
            assistant_turns_seen += 1;
            if assistant_turns_seen > within_last_turns {
                break;
            }
            let Some(tool_calls) = &message.tool_calls else {
                continue;
            };
            for call in tool_calls {
                let function = call.get("function").and_then(Value::as_object);
                if function.and_then(|f| f.get("name")).and_then(Value::as_str) != Some(name) {
                    continue;
                }
                let args = function.and_then(|f| f.get("arguments"));
                let canonical = canonical_arguments(args);
                if canonical != target {
                    continue;
                }
                let call_id = call.get("id").and_then(Value::as_str);
                for later in &self.messages[index + 1..] {
                    if later.role == MessageRole::Tool && later.tool_use_id.as_deref() == call_id {
                        if !later.is_error {
                            return Some(message.clone());
                        }
                        break;
                    }
                }
            }
        }
        None
    }

    /// Count consecutive assistant turns issuing the same non-error tool call.
    ///
    /// Parity: `NodeConversation.count_consecutive_completed_tool_calls`.
    pub fn count_consecutive_completed_tool_calls(
        &self,
        name: &str,
        tool_input: &Map<String, Value>,
        within_last_turns: usize,
        skip_most_recent_assistant: bool,
    ) -> usize {
        let target = canonical_json(tool_input);
        let mut streak = 0usize;
        let mut assistant_turns_seen = 0usize;
        let mut skipped_in_flight = !skip_most_recent_assistant;
        for (index, message) in self.messages.iter().enumerate().rev() {
            if message.role != MessageRole::Assistant {
                continue;
            }
            if !skipped_in_flight {
                skipped_in_flight = true;
                continue;
            }
            assistant_turns_seen += 1;
            if assistant_turns_seen > within_last_turns {
                break;
            }
            let Some(tool_calls) = &message.tool_calls else {
                break;
            };
            let mut matched_in_turn = false;
            for call in tool_calls {
                let function = call.get("function").and_then(Value::as_object);
                if function.and_then(|f| f.get("name")).and_then(Value::as_str) != Some(name) {
                    continue;
                }
                if canonical_arguments(function.and_then(|f| f.get("arguments"))) != target {
                    continue;
                }
                let call_id = call.get("id").and_then(Value::as_str);
                for later in &self.messages[index + 1..] {
                    if later.role == MessageRole::Tool && later.tool_use_id.as_deref() == call_id {
                        if !later.is_error {
                            matched_in_turn = true;
                        }
                        break;
                    }
                }
                if matched_in_turn {
                    break;
                }
            }
            if !matched_in_turn {
                break;
            }
            streak += 1;
        }
        streak
    }

    /// OpenAI-format messages (system prompt excluded), repaired and
    /// sanitized for strict APIs.
    ///
    /// Parity: `NodeConversation.to_llm_messages`.
    pub fn to_llm_messages(&self, model: Option<&str>) -> Vec<Map<String, Value>> {
        let mut msgs: Vec<Map<String, Value>> =
            self.messages.iter().map(Message::to_llm_dict).collect();
        msgs = reasoning_for_this_turn(msgs);
        msgs = repair_orphaned_tool_calls(msgs);
        if !hive_llm::capabilities::supports_images_in_tool_results(model.unwrap_or("")) {
            msgs = hoist_tool_result_images(msgs);
        }
        sanitize_for_api(msgs)
    }

    /// `(content+args chars, image_block_count)` for conversation messages.
    ///
    /// Parity: `NodeConversation.conversation_chars_and_images`.
    pub fn conversation_chars_and_images(&self) -> (i64, i64) {
        let mut total_chars = 0i64;
        let mut image_blocks = 0i64;
        for message in &self.messages {
            total_chars += message.content.chars().count() as i64;
            if let Some(tool_calls) = &message.tool_calls {
                for call in tool_calls {
                    if let Some(function) = call.get("function").and_then(Value::as_object) {
                        if let Some(arguments) = function.get("arguments") {
                            let text = match arguments {
                                Value::String(text) => text.chars().count() as i64,
                                other => other.to_string().chars().count() as i64,
                            };
                            total_chars += text;
                        }
                        if let Some(name) = function.get("name").and_then(Value::as_str) {
                            total_chars += name.chars().count() as i64;
                        }
                    }
                }
            }
            if let Some(images) = &message.image_content {
                image_blocks += images.len() as i64;
            }
        }
        (total_chars, image_blocks)
    }

    /// Best available token estimate (conversation messages only).
    ///
    /// Parity: `NodeConversation.estimate_tokens`.
    pub fn estimate_tokens(&self) -> i64 {
        if let Some(actual) = self.last_api_input_tokens {
            return actual;
        }
        let (total_chars, image_blocks) = self.conversation_chars_and_images();
        let image_tokens = image_blocks * 2000;
        (total_chars * 4) / (3 * 4) + image_tokens
    }

    pub fn update_token_count(&mut self, actual_input_tokens: i64) {
        self.last_api_input_tokens = Some(actual_input_tokens);
    }

    pub fn usage_ratio(&self) -> f64 {
        if self.max_context_tokens <= 0 {
            return 0.0;
        }
        self.estimate_tokens() as f64 / self.max_context_tokens as f64
    }

    /// Hybrid buffer rule, falling back to the multiplicative threshold.
    ///
    /// Parity: `NodeConversation.needs_compaction`.
    pub fn needs_compaction(&self) -> bool {
        if self.max_context_tokens <= 0 {
            return false;
        }
        match (self.compaction_buffer_tokens, self.compaction_buffer_ratio) {
            (None, None) => {
                self.estimate_tokens() as f64
                    >= self.max_context_tokens as f64 * self.compaction_threshold
            }
            (fixed, ratio) => {
                let effective = fixed.unwrap_or(0) as f64
                    + ratio.unwrap_or(0.0) * self.max_context_tokens as f64;
                let budget = self.max_context_tokens as f64 - effective;
                self.estimate_tokens() as f64 >= budget.max(0.0)
            }
        }
    }

    /// Parity: `NodeConversation.compaction_warning`.
    pub fn compaction_warning(&self) -> bool {
        if self.max_context_tokens <= 0 {
            return false;
        }
        let Some(buffer) = self.compaction_warning_buffer_tokens else {
            return false;
        };
        let warn_at = self.max_context_tokens - buffer;
        self.estimate_tokens() >= warn_at.max(0)
    }

    /// Structured summary with `[STATS]`, `[CONFIG]`, `[RECENT_MESSAGES]`.
    ///
    /// Parity: `NodeConversation.export_summary`.
    pub fn export_summary(&self) -> String {
        let prompt_preview = if self.system_prompt.chars().count() > 80 {
            format!(
                "{}...",
                self.system_prompt.chars().take(80).collect::<String>()
            )
        } else {
            self.system_prompt.clone()
        };
        let mut lines = vec![
            "[STATS]".to_string(),
            format!("turns: {}", self.turn_count()),
            format!("messages: {}", self.message_count()),
            format!("estimated_tokens: {}", self.estimate_tokens()),
            String::new(),
            "[CONFIG]".to_string(),
            format!("system_prompt: {}", python_repr(&prompt_preview)),
        ];
        if let Some(keys) = &self.output_keys {
            lines.push(format!("output_keys: {}", keys.join(", ")));
        }
        lines.push(String::new());
        lines.push("[RECENT_MESSAGES]".to_string());
        let start = self.messages.len().saturating_sub(5);
        for message in &self.messages[start..] {
            let preview = if message.content.chars().count() > 60 {
                format!(
                    "{}...",
                    message.content.chars().take(60).collect::<String>()
                )
            } else {
                message.content.clone()
            };
            lines.push(format!("  [{}] {preview}", message.role.as_str()));
        }
        lines.join("\n")
    }

    /// Write an in-flight assistant turn under the next seq.
    ///
    /// Parity: `NodeConversation.checkpoint_partial_assistant`.
    pub async fn checkpoint_partial_assistant(
        &mut self,
        accumulated_text: &str,
        tool_calls: Option<Vec<Map<String, Value>>>,
    ) -> StoreResult<()> {
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        if !self.meta_persisted {
            self.persist_meta().await?;
        }
        let mut payload = Map::new();
        payload.insert("seq".into(), Value::from(self.next_seq));
        payload.insert("role".into(), Value::String("assistant".into()));
        payload.insert(
            "content".into(),
            Value::String(accumulated_text.to_string()),
        );
        payload.insert(
            "phase_id".into(),
            self.current_phase
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        payload.insert(
            "run_id".into(),
            self.run_id
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        payload.insert("truncated".into(), Value::Bool(true));
        if let Some(tool_calls) = tool_calls.filter(|calls| !calls.is_empty()) {
            payload.insert(
                "tool_calls".into(),
                Value::Array(tool_calls.into_iter().map(Value::Object).collect()),
            );
        }
        store
            .write_partial(self.next_seq, Value::Object(payload))
            .await
    }

    /// Replace old messages with `summary`, keeping the most recent ones.
    ///
    /// Parity: `NodeConversation.compact`.
    pub async fn compact(
        &mut self,
        summary: &str,
        keep_recent: usize,
        phase_graduated: bool,
        max_verbatim_client: Option<usize>,
    ) -> StoreResult<()> {
        if self.messages.is_empty() {
            return Ok(());
        }
        let total = self.messages.len();
        let mut split = if phase_graduated && self.current_phase.is_some() {
            self.find_phase_graduated_split()
        } else {
            None
        };
        if split.is_none() {
            let keep = keep_recent.min(total.saturating_sub(1));
            split = Some(if keep > 0 { total - keep } else { total });
        }
        let mut split = split.unwrap_or(total);
        while split < total && self.messages[split].role == MessageRole::Tool {
            split += 1;
        }
        if split == 0 {
            return Ok(());
        }

        let old_messages: Vec<Message> = self.messages[..split].to_vec();
        let recent_messages: Vec<Message> = self.messages[split..].to_vec();

        let mut preserved: Vec<Message> = old_messages
            .iter()
            .filter(|message| message.role == MessageRole::User && message.is_client_input)
            .cloned()
            .collect();
        if let Some(cap) = max_verbatim_client
            && preserved.len() > cap
        {
            preserved = preserved[preserved.len() - cap..].to_vec();
        }

        let mut summary_text = summary.to_string();
        if let Some(keys) = &self.output_keys
            && let Some(protected) = self.extract_protected_values(&old_messages)
        {
            let mut lines = vec!["PRESERVED VALUES (do not lose these):".to_string()];
            for key in keys {
                if let Some(value) = protected.get(key) {
                    lines.push(format!("- {key}: {value}"));
                }
            }
            lines.push(String::new());
            lines.push("CONVERSATION SUMMARY:".to_string());
            lines.push(summary_text);
            summary_text = lines.join("\n");
        }

        let summary_seq = if let Some(first) = recent_messages.first() {
            first.seq - 1
        } else {
            self.next_seq += 1;
            self.next_seq - 1
        };
        preserved.retain(|message| message.seq != summary_seq);

        let mut summary_message = Message::new(summary_seq, MessageRole::User, summary_text);
        summary_message.run_id = self.run_id.clone();

        if let Some(store) = self.store.clone() {
            let delete_before = recent_messages
                .first()
                .map(|message| message.seq)
                .unwrap_or(self.next_seq);
            store.delete_parts_before(delete_before, None).await?;
            for message in &preserved {
                store
                    .write_part(message.seq, message.to_storage_dict())
                    .await?;
            }
            store
                .write_part(summary_message.seq, summary_message.to_storage_dict())
                .await?;
            self.write_next_seq().await?;
        }

        self.messages = preserved;
        self.messages.push(summary_message);
        self.messages.extend(recent_messages);
        self.last_api_input_tokens = None;
        Ok(())
    }

    fn find_phase_graduated_split(&self) -> Option<usize> {
        let mut phases_seen: Vec<&str> = Vec::new();
        for message in &self.messages {
            if let Some(phase) = message.phase_id.as_deref()
                && !phases_seen.contains(&phase)
            {
                phases_seen.push(phase);
            }
        }
        if phases_seen.len() < 3 {
            return None;
        }
        let protected = [
            phases_seen[phases_seen.len() - 1],
            phases_seen[phases_seen.len() - 2],
        ];
        self.messages.iter().position(|message| {
            message
                .phase_id
                .as_deref()
                .map(|phase| protected.contains(&phase))
                .unwrap_or(false)
        })
    }

    fn extract_protected_values(&self, messages: &[Message]) -> Option<Map<String, Value>> {
        let keys = self.output_keys.as_ref()?;
        let mut protected = Map::new();
        for message in messages {
            if message.role != MessageRole::Tool || message.is_error {
                continue;
            }
            let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&message.content) else {
                continue;
            };
            for key in keys {
                if let Some(value) = data.get(key)
                    && !value.is_null()
                {
                    protected.insert(key.clone(), value.clone());
                }
            }
        }
        if protected.is_empty() {
            None
        } else {
            Some(protected)
        }
    }

    /// Remove all messages, keep the system prompt, preserve `next_seq`.
    ///
    /// Parity: `NodeConversation.clear`.
    pub async fn clear(&mut self) -> StoreResult<()> {
        if let Some(store) = self.store.clone() {
            store.delete_parts_before(self.next_seq, None).await?;
            self.write_next_seq().await?;
        }
        self.messages.clear();
        self.last_api_input_tokens = None;
        Ok(())
    }

    /// Evict image blocks from all but the newest `keep_latest` messages that
    /// carry them.
    ///
    /// Parity: `NodeConversation.evict_old_images` (upstream keeps the N most
    /// recent screenshots).
    pub async fn evict_old_images(&mut self, keep_latest: usize) -> usize {
        let mut seen = 0usize;
        let mut evicted = 0usize;
        let mut changed_seqs: Vec<i64> = Vec::new();
        for index in (0..self.messages.len()).rev() {
            if self.messages[index].image_content.is_none() {
                continue;
            }
            seen += 1;
            if seen <= keep_latest {
                continue;
            }
            self.messages[index].image_content = None;
            changed_seqs.push(self.messages[index].seq);
            evicted += 1;
        }
        if evicted > 0 {
            self.last_api_input_tokens = None;
            if let Some(store) = self.store.clone() {
                for seq in changed_seqs {
                    if let Some(message) = self.messages.iter().find(|message| message.seq == seq) {
                        let _ = store.write_part(seq, message.to_storage_dict()).await;
                    }
                }
            }
        }
        evicted
    }

    async fn persist(&mut self, message: &Message) -> StoreResult<()> {
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        if !self.meta_persisted {
            self.persist_meta().await?;
        }
        store
            .write_part(message.seq, message.to_storage_dict())
            .await?;
        self.write_next_seq().await?;
        store.clear_partial(message.seq).await?;
        Ok(())
    }

    async fn persist_meta(&mut self) -> StoreResult<()> {
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        let mut meta = Map::new();
        meta.insert(
            "system_prompt".into(),
            Value::String(self.system_prompt.clone()),
        );
        meta.insert(
            "max_context_tokens".into(),
            Value::from(self.max_context_tokens),
        );
        meta.insert(
            "compaction_threshold".into(),
            Value::from(self.compaction_threshold),
        );
        meta.insert(
            "compaction_buffer_tokens".into(),
            self.compaction_buffer_tokens
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        meta.insert(
            "compaction_buffer_ratio".into(),
            self.compaction_buffer_ratio
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        meta.insert(
            "compaction_warning_buffer_tokens".into(),
            self.compaction_warning_buffer_tokens
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        meta.insert(
            "output_keys".into(),
            self.output_keys
                .as_ref()
                .map(|keys| Value::Array(keys.iter().cloned().map(Value::String).collect()))
                .unwrap_or(Value::Null),
        );
        store.write_meta(meta).await?;
        self.meta_persisted = true;
        Ok(())
    }

    async fn write_next_seq(&self) -> StoreResult<()> {
        let Some(store) = self.store.as_ref() else {
            return Ok(());
        };
        let cursor = store.read_cursor().await?;
        let updated = update_cursor_next_seq(cursor.as_ref(), self.next_seq);
        store.write_cursor(updated).await
    }

    /// Reconstruct a conversation from a store.
    ///
    /// Parity: `NodeConversation.restore`. Returns `None` when the store has
    /// no metadata (never persisted).
    pub async fn restore(
        store: Arc<dyn ConversationStore>,
        phase_id: Option<&str>,
        run_id: Option<&str>,
    ) -> StoreResult<Option<Self>> {
        let Some(meta) = store.read_meta().await? else {
            return Ok(None);
        };
        let mut config = LoopConfig::default();
        if let Some(value) = meta.get("max_context_tokens").and_then(Value::as_i64) {
            config.max_context_tokens = value;
        }
        if let Some(value) = meta.get("compaction_buffer_tokens").and_then(Value::as_i64) {
            config.compaction_buffer_tokens = value;
        }
        if let Some(value) = meta.get("compaction_buffer_ratio").and_then(Value::as_f64) {
            config.compaction_buffer_ratio = value;
        }
        if let Some(value) = meta
            .get("compaction_warning_buffer_tokens")
            .and_then(Value::as_i64)
        {
            config.compaction_warning_buffer_tokens = value;
        }
        let output_keys = meta
            .get("output_keys")
            .and_then(Value::as_array)
            .map(|keys| {
                keys.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<String>>()
            });
        let system_prompt = meta
            .get("system_prompt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut conv = Self::new(
            system_prompt,
            &config,
            output_keys,
            Some(store.clone()),
            run_id.map(str::to_string),
        );
        conv.meta_persisted = true;

        let mut parts = store.read_parts().await?;
        if let Some(phase) = phase_id {
            let filtered: Vec<Value> = parts
                .iter()
                .filter(|part| part.get("phase_id").and_then(Value::as_str) == Some(phase))
                .cloned()
                .collect();
            let all_unphased = !parts.is_empty()
                && parts
                    .iter()
                    .all(|part| part.get("phase_id").is_none_or(Value::is_null));
            if !filtered.is_empty() {
                parts = filtered;
            } else if all_unphased {
                // Backward compatibility: keep legacy unphased conversations.
            } else {
                parts = filtered;
            }
        }
        if let Some(run) = run_id
            && !is_legacy_run_id(Some(run))
        {
            parts.retain(|part| part.get("run_id").and_then(Value::as_str) == Some(run));
        }
        conv.messages = parts
            .iter()
            .filter_map(|part| Message::from_storage_value(part).ok())
            .collect();

        let cursor = store.read_cursor().await?;
        if let Some(next_seq) = cursor_next_seq(cursor.as_ref()) {
            conv.next_seq = next_seq;
        } else if let Some(last) = conv.messages.last() {
            conv.next_seq = last.seq + 1;
        }

        let partials = store.read_all_partials().await.unwrap_or_default();
        for part in partials {
            let part_seq = part.get("seq").and_then(Value::as_i64).unwrap_or(-1);
            if part_seq < conv.next_seq {
                let _ = store.clear_partial(part_seq).await;
                continue;
            }
            if let Some(run) = run_id
                && !is_legacy_run_id(Some(run))
                && part.get("run_id").and_then(Value::as_str) != Some(run)
            {
                continue;
            }
            if let Some(phase) = phase_id
                && let Some(part_phase) = part.get("phase_id").and_then(Value::as_str)
                && part_phase != phase
            {
                continue;
            }
            let mut message = Message::new(
                part_seq,
                MessageRole::Assistant,
                part.get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
            message.tool_calls = part
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|calls| {
                    calls
                        .iter()
                        .filter_map(|call| call.as_object().cloned())
                        .collect()
                });
            message.phase_id = part
                .get("phase_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.run_id = part
                .get("run_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            message.truncated = true;
            conv.messages.push(message);
            conv.next_seq = conv.next_seq.max(part_seq + 1);
        }
        Ok(Some(conv))
    }
}

impl std::fmt::Debug for NodeConversation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NodeConversation")
            .field("system_prompt", &self.system_prompt)
            .field("messages", &self.messages)
            .field("next_seq", &self.next_seq)
            .field("max_context_tokens", &self.max_context_tokens)
            .finish()
    }
}

fn canonical_json(input: &Map<String, Value>) -> String {
    serde_json::to_string(&Value::Object(input.clone())).unwrap_or_else(|_| "{}".to_string())
}

fn canonical_arguments(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(parsed) => serde_json::to_string(&parsed).unwrap_or_else(|_| text.clone()),
            Err(_) => text.clone(),
        },
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
        None => String::new(),
    }
}

/// Python `repr()` for a string.
fn python_repr(value: &str) -> String {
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
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}

/// Keep `reasoning_content` only on steps after the last user message.
///
/// Parity: `NodeConversation._reasoning_for_this_turn`.
fn reasoning_for_this_turn(mut msgs: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
    let last_user = msgs
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message.get("role").and_then(Value::as_str) == Some("user"))
        .map(|(index, _)| index);
    if let Some(last_user) = last_user {
        for message in &mut msgs[..last_user] {
            message.remove("reasoning_content");
        }
    }
    msgs
}

/// Hoist image blocks from tool messages into a following user message for
/// providers that cannot carry images inside a tool result.
///
/// Parity: `NodeConversation._hoist_tool_result_images`.
fn hoist_tool_result_images(msgs: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
    use std::collections::HashMap;

    let mut names_by_id: HashMap<String, String> = HashMap::new();
    for message in &msgs {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in tool_calls {
                let id = call.get("id").and_then(Value::as_str);
                let name = call
                    .get("function")
                    .and_then(Value::as_object)
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str);
                if let (Some(id), Some(name)) = (id, name) {
                    names_by_id.insert(id.to_string(), name.to_string());
                }
            }
        }
    }

    let mut out: Vec<Map<String, Value>> = Vec::new();
    let mut pending: Vec<(String, Vec<Value>)> = Vec::new();

    fn flush(out: &mut Vec<Map<String, Value>>, pending: &mut Vec<(String, Vec<Value>)>) {
        if pending.is_empty() {
            return;
        }
        let labels: Vec<String> = pending
            .iter()
            .map(|(name, images)| format!("{name} ({})", images.len()))
            .collect();
        let mut hoisted: Vec<Value> = vec![serde_json::json!({
            "type": "text",
            "text": format!(
                "[Image output of the tool call(s) above — {}. Delivered here because this model's API cannot carry images inside a tool result.]",
                labels.join(", ")
            ),
        })];
        for (_, images) in pending.iter() {
            hoisted.extend(images.iter().cloned());
        }
        let mut message = Map::new();
        message.insert("role".into(), Value::String("user".into()));
        message.insert("content".into(), Value::Array(hoisted));
        out.push(message);
        pending.clear();
    }

    for message in msgs {
        if message.get("role").and_then(Value::as_str) != Some("tool") {
            flush(&mut out, &mut pending);
            out.push(message);
            continue;
        }
        let Some(Value::Array(content)) = message.get("content") else {
            out.push(message);
            continue;
        };
        let text_blocks: Vec<&Value> = content
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .collect();
        let image_blocks: Vec<Value> = content
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) != Some("text"))
            .cloned()
            .collect();
        if image_blocks.is_empty() {
            out.push(message);
            continue;
        }
        let text = text_blocks
            .iter()
            .map(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            })
            .collect::<Vec<&str>>()
            .join("\n");
        let mut stripped = message.clone();
        stripped.insert("content".into(), Value::String(text));
        out.push(stripped);
        let name = message
            .get("tool_call_id")
            .and_then(Value::as_str)
            .and_then(|id| names_by_id.get(id).cloned())
            .unwrap_or_else(|| "tool".to_string());
        pending.push((name, image_blocks));
    }
    flush(&mut out, &mut pending);
    out
}

/// Drop orphaned/duplicate/positionally-invalid tool results and patch
/// missing results with a synthetic interruption error.
///
/// Parity: `NodeConversation._repair_orphaned_tool_calls`.
fn repair_orphaned_tool_calls(msgs: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
    let mut all_tool_call_ids = std::collections::HashSet::new();
    for message in &msgs {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in tool_calls {
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    all_tool_call_ids.insert(id.to_string());
                }
            }
        }
    }

    let mut repaired: Vec<Map<String, Value>> = Vec::new();
    let mut open_tool_calls: Vec<String> = Vec::new();
    let mut seen_tool_ids = std::collections::HashSet::new();

    for (index, message) in msgs.iter().enumerate() {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "tool" {
            let Some(tid) = message.get("tool_call_id").and_then(Value::as_str) else {
                continue;
            };
            if !all_tool_call_ids.contains(tid) {
                continue;
            }
            if seen_tool_ids.contains(tid) {
                continue;
            }
            if !open_tool_calls.iter().any(|open| open == tid) {
                continue;
            }
            open_tool_calls.retain(|open| open != tid);
            seen_tool_ids.insert(tid.to_string());
            repaired.push(message.clone());
            continue;
        }

        if !open_tool_calls.is_empty() {
            for stale_id in open_tool_calls.clone() {
                let real_result = msgs[index..].iter().find(|later| {
                    later.get("role").and_then(Value::as_str) == Some("tool")
                        && later.get("tool_call_id").and_then(Value::as_str)
                            == Some(stale_id.as_str())
                });
                match real_result {
                    Some(result) => repaired.push(result.clone()),
                    None => {
                        let mut stub = Map::new();
                        stub.insert("role".into(), Value::String("tool".into()));
                        stub.insert("tool_call_id".into(), Value::String(stale_id.clone()));
                        stub.insert(
                            "content".into(),
                            Value::String("ERROR: Tool execution was interrupted.".into()),
                        );
                        repaired.push(stub);
                    }
                }
                seen_tool_ids.insert(stale_id);
            }
            open_tool_calls.clear();
        }

        repaired.push(message.clone());

        if role == "assistant"
            && let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array)
        {
            for call in tool_calls {
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !seen_tool_ids.contains(id)
                    && !open_tool_calls.iter().any(|open| open == id)
                {
                    open_tool_calls.push(id.to_string());
                }
            }
        }
    }

    for stale_id in open_tool_calls {
        let mut stub = Map::new();
        stub.insert("role".into(), Value::String("tool".into()));
        stub.insert("tool_call_id".into(), Value::String(stale_id));
        stub.insert(
            "content".into(),
            Value::String("ERROR: Tool execution was interrupted.".into()),
        );
        repaired.push(stub);
    }
    repaired
}

/// Final pass ensuring the sequence is valid for strict APIs.
///
/// Parity: `NodeConversation._sanitize_for_api`.
fn sanitize_for_api(mut msgs: Vec<Map<String, Value>>) -> Vec<Map<String, Value>> {
    let mut cleaned: Vec<Map<String, Value>> = Vec::new();
    for message in msgs.drain(..) {
        let mut message = message;
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if role == "assistant"
            && message.get("tool_calls").is_some()
            && message.get("content").and_then(Value::as_str) == Some("")
        {
            message.insert("content".into(), Value::Null);
        }
        if role == "tool"
            && message
                .get("tool_call_id")
                .map(Value::is_null)
                .unwrap_or(true)
        {
            continue;
        }

        if let Some(previous) = cleaned.last_mut()
            && previous.get("role").and_then(Value::as_str) == Some("user")
            && role == "user"
        {
            let prev_content = previous.get("content").cloned().unwrap_or(Value::Null);
            let curr_content = message.get("content").cloned().unwrap_or(Value::Null);
            match (&prev_content, &curr_content) {
                (Value::String(prev), Value::String(curr)) => {
                    previous.insert("content".into(), Value::String(format!("{prev}\n{curr}")));
                }
                _ => {
                    fn to_blocks(content: &Value) -> Vec<Value> {
                        match content {
                            Value::Array(blocks) => blocks.clone(),
                            Value::String(text) if !text.is_empty() => {
                                vec![serde_json::json!({"type": "text", "text": text})]
                            }
                            _ => Vec::new(),
                        }
                    }
                    let mut blocks = to_blocks(&prev_content);
                    blocks.extend(to_blocks(&curr_content));
                    previous.insert("content".into(), Value::Array(blocks));
                }
            }
            continue;
        }

        cleaned.push(message);
    }

    while cleaned
        .first()
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str)
        .is_some_and(|role| role == "assistant" || role == "tool")
    {
        cleaned.remove(0);
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(seq: i64, text: &str) -> Message {
        Message::new(seq, MessageRole::User, text)
    }

    fn assistant(seq: i64, text: &str, calls: Vec<Map<String, Value>>) -> Message {
        let mut message = Message::new(seq, MessageRole::Assistant, text);
        message.tool_calls = Some(calls);
        message
    }

    fn tool_call(id: &str, name: &str, args: Value) -> Map<String, Value> {
        let mut call = Map::new();
        call.insert("id".into(), json!(id));
        call.insert(
            "function".into(),
            json!({"name": name, "arguments": args.to_string()}),
        );
        call
    }

    // Parity: conversation.py::Message.to_llm_dict
    #[test]
    fn message_projection_matches_upstream() {
        let text = user(0, "hello");
        assert_eq!(
            serde_json::Value::Object(text.to_llm_dict()),
            json!({"role": "user", "content": "hello"})
        );

        let call = assistant(1, "", vec![tool_call("t1", "search", json!({"q": "x"}))]);
        assert_eq!(
            serde_json::Value::Object(call.to_llm_dict()),
            json!({
                "role": "assistant",
                "tool_calls": [{"id":"t1","function":{"name":"search","arguments":"{\"q\":\"x\"}"}}],
                "content": null
            })
        );

        let mut result = Message::new(2, MessageRole::Tool, "boom");
        result.tool_use_id = Some("t1".into());
        result.is_error = true;
        assert_eq!(
            serde_json::Value::Object(result.to_llm_dict()),
            json!({"role":"tool","tool_call_id":"t1","content":"ERROR: boom"})
        );
    }

    #[test]
    fn message_storage_omits_defaults() {
        let message = user(3, "hi");
        let stored = message.to_storage_dict();
        assert_eq!(stored, json!({"seq":3,"role":"user","content":"hi"}));
        let back = Message::from_storage_value(&stored).unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn legacy_system_nudge_field_is_accepted() {
        let stored = json!({"seq":0,"role":"user","content":"x","is_system_nudge":true});
        let message = Message::from_storage_value(&stored).unwrap();
        assert!(message.is_system_reminder);
    }

    #[tokio::test]
    async fn add_tool_result_dedups_same_id() {
        let mut conv = NodeConversation::with_system_prompt("");
        conv.add_assistant_message("", Some(vec![tool_call("t1", "search", json!({}))]))
            .await
            .unwrap();
        let first = conv.add_tool_result("t1", "ok").await.unwrap();
        let second = conv.add_tool_result("t1", "different").await.unwrap();
        assert_eq!(first.seq, second.seq);
        assert_eq!(conv.message_count(), 2);
        assert_eq!(conv.messages()[1].content, "ok");
    }

    // Parity: conversation.py::_repair_orphaned_tool_calls
    #[test]
    fn orphaned_tool_results_are_dropped_and_missing_results_stubbed() {
        let mut missing = Map::new();
        missing.insert("role".into(), json!("assistant"));
        missing.insert("content".into(), json!(""));
        missing.insert(
            "tool_calls".into(),
            json!([{"id":"t1","function":{"name":"x","arguments":"{}"}}]),
        );
        let msgs = vec![missing];
        let repaired = repair_orphaned_tool_calls(msgs);
        assert_eq!(repaired.len(), 2);
        assert_eq!(repaired[1]["tool_call_id"], json!("t1"));
        assert_eq!(
            repaired[1]["content"],
            json!("ERROR: Tool execution was interrupted.")
        );

        // Result with no matching call anywhere is dropped.
        let orphan = json!({"role":"tool","tool_call_id":"ghost","content":"x"});
        let repaired = repair_orphaned_tool_calls(vec![orphan.as_object().unwrap().clone()]);
        assert!(repaired.is_empty());
    }

    #[test]
    fn duplicate_tool_results_keep_first() {
        let mut call = Map::new();
        call.insert("role".into(), json!("assistant"));
        call.insert("content".into(), json!(""));
        call.insert(
            "tool_calls".into(),
            json!([{"id":"t1","function":{"name":"x","arguments":"{}"}}]),
        );
        let first = json!({"role":"tool","tool_call_id":"t1","content":"first"});
        let second = json!({"role":"tool","tool_call_id":"t1","content":"second"});
        let repaired = repair_orphaned_tool_calls(vec![
            call.clone(),
            first.as_object().unwrap().clone(),
            second.as_object().unwrap().clone(),
        ]);
        assert_eq!(repaired.len(), 2);
        assert_eq!(repaired[1]["content"], json!("first"));
    }

    #[test]
    fn sanitize_merges_consecutive_user_messages() {
        let msgs = vec![
            json!({"role":"user","content":"a"})
                .as_object()
                .unwrap()
                .clone(),
            json!({"role":"user","content":"b"})
                .as_object()
                .unwrap()
                .clone(),
        ];
        let cleaned = sanitize_for_api(msgs);
        assert_eq!(cleaned.len(), 1);
        assert_eq!(cleaned[0]["content"], json!("a\nb"));
    }

    // Parity: conversation.py::_reasoning_for_this_turn
    #[test]
    fn reasoning_content_is_dropped_before_last_user() {
        let msgs = vec![
            json!({"role":"assistant","content":"a1","reasoning_content":"old"})
                .as_object()
                .unwrap()
                .clone(),
            json!({"role":"user","content":"u"})
                .as_object()
                .unwrap()
                .clone(),
            json!({"role":"assistant","content":"a2","reasoning_content":"new"})
                .as_object()
                .unwrap()
                .clone(),
        ];
        let kept = reasoning_for_this_turn(msgs);
        assert!(kept[0].get("reasoning_content").is_none());
        assert_eq!(kept[2]["reasoning_content"], json!("new"));
    }

    #[tokio::test]
    async fn token_estimate_and_compaction_threshold() {
        let mut config = LoopConfig {
            max_context_tokens: 300,
            compaction_buffer_tokens: 50,
            compaction_buffer_ratio: 0.0,
            ..LoopConfig::default()
        };
        config.compaction_warning_buffer_tokens = 100;
        let mut conv = NodeConversation::new("", &config, None, None, None);
        assert_eq!(conv.estimate_tokens(), 0);
        assert!(!conv.needs_compaction());
        // 1200 chars -> 400 estimated tokens (chars/3), over (300-50).
        conv.add_user_message("汉".repeat(1200)).await.unwrap();
        assert_eq!(conv.estimate_tokens(), 400);
        assert!(conv.needs_compaction());
        assert!(conv.compaction_warning());
        conv.update_token_count(10);
        assert_eq!(conv.estimate_tokens(), 10);
        assert!(!conv.needs_compaction());
    }

    #[tokio::test]
    async fn compact_preserves_client_input_and_recent_messages() {
        let mut conv = NodeConversation::with_system_prompt("sys");
        conv.add_user_message_with("first", false, true, None, false, false)
            .await
            .unwrap();
        conv.add_assistant_message("reply one", None).await.unwrap();
        conv.add_user_message_with("second", false, true, None, false, false)
            .await
            .unwrap();
        conv.add_assistant_message("reply two", None).await.unwrap();
        conv.add_user_message("recent").await.unwrap();
        conv.compact("SUMMARY", 1, false, None).await.unwrap();
        let messages = conv.messages();
        // Verbatim client input keeps its original order ahead of the
        // summary; the summary takes the slot just below the recent tail.
        assert_eq!(messages[0].content, "first");
        assert_eq!(messages[1].content, "second");
        assert_eq!(messages[2].content, "SUMMARY");
        assert_eq!(messages.last().unwrap().content, "recent");
        // Cached provider count is reset; the char heuristic reflects the
        // surviving messages (keep 1 recent + verbatim clients + summary).
        assert_eq!(conv.estimate_tokens(), 8);
    }

    #[tokio::test]
    async fn restore_filters_by_run_and_resurrects_partial() {
        let store = Arc::new(crate::store::MemoryConversationStore::new());
        let mut conv = NodeConversation::new(
            "sys",
            &LoopConfig::default(),
            None,
            Some(store.clone()),
            Some("run-a".into()),
        );
        conv.add_user_message("hello").await.unwrap();
        conv.add_assistant_message("hi", None).await.unwrap();
        conv.checkpoint_partial_assistant("partial!", None)
            .await
            .unwrap();
        assert_eq!(store.partial_count(), 1);

        let restored = NodeConversation::restore(store.clone(), None, Some("run-a"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.message_count(), 3);
        assert_eq!(restored.messages()[2].content, "partial!");
        assert!(restored.messages()[2].truncated);
        assert_eq!(restored.next_seq(), 3);

        let other = NodeConversation::restore(store, None, Some("run-b"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other.message_count(), 0);
    }

    #[tokio::test]
    async fn non_ascii_content_is_not_split_mid_character() {
        let mut conv = NodeConversation::with_system_prompt("");
        conv.add_user_message("你好，世界🌍").await.unwrap();
        assert_eq!(conv.messages()[0].content, "你好，世界🌍");
        assert_eq!(conv.messages()[0].content.chars().count(), 6);
        assert!(conv.export_summary().contains("你好，世界🌍"));
    }

    #[test]
    fn spillover_filename_formats() {
        assert_eq!(
            extract_spillover_filename("Full result at: /tmp/a.txt").as_deref(),
            Some("/tmp/a.txt")
        );
        assert_eq!(
            extract_spillover_filename("Old tool result (44,754 chars) at /tmp/b.txt. Use")
                .as_deref(),
            Some("/tmp/b.txt")
        );
        assert_eq!(
            extract_spillover_filename("saved to '/tmp/c.txt'").as_deref(),
            Some("/tmp/c.txt")
        );
        assert_eq!(extract_spillover_filename("nothing here"), None);
    }

    #[test]
    fn tool_call_history_summarizes_repeats() {
        let mut messages = vec![
            assistant(
                1,
                "",
                vec![tool_call("a", "web_search", json!({"query": "rust"}))],
            ),
            assistant(
                2,
                "",
                vec![tool_call("b", "web_search", json!({"query": "rust"}))],
            ),
        ];
        let mut error = Message::new(3, MessageRole::Tool, "bad\nthing");
        error.tool_use_id = Some("b".into());
        error.is_error = true;
        messages.push(error);
        let history = extract_tool_call_history(&messages, 30);
        assert!(history.contains("web_search (2x)"));
        assert!(history.contains("    - rust"));
        assert!(history.contains("ERRORS (do NOT retry these):"));
    }
}
