//! Opt-in LLM turn recorder (`~/.hive/llm_logs/<ts>.jsonl`).
//!
//! Trace: DATA-05. Parity: `framework/tracker/llm_debug_logger.py`.
//!
//! A silent no-op unless `HIVE_ENABLE_LLM_LOGS` is truthy (`"1"`/`"true"`).
//! Two record kinds, distinguished by `_kind`:
//!
//! * `session_header` — first turn of an `execution_id`, re-emitted whenever
//!   `system_prompt`/`tools` change.
//! * `turn` — one per LLM call, with a content-addressed message delta
//!   (`message_hashes` = full ordered sequence, `new_messages` = hash → body).
//!
//! Errors are swallowed: this must never break the agent.
//!
//! Deviation (ADR-003): upstream re-reads the env and opens the file lazily on
//! every call; here the opt-in decision and log directory are resolved once at
//! construction (`from_env`), which is observable only if the process mutates
//! `HIVE_ENABLE_LLM_LOGS` after startup.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Map, Value};

use crate::pyjson;
use crate::sha256::sha256_hex16;
use crate::timeutil::now_utc_iso;

/// One tool schema as shown to the LLM.
#[derive(Clone, Debug, Default)]
pub struct LlmTool {
    /// Tool name.
    pub name: String,
    /// Description.
    pub description: String,
    /// JSON schema.
    pub parameters: Value,
}

/// One LLM turn to record.
#[derive(Clone, Debug)]
pub struct LlmTurn<'a> {
    /// Node that issued the call.
    pub node_id: &'a str,
    /// Stream id.
    pub stream_id: &'a str,
    /// Execution/session correlation id.
    pub execution_id: &'a str,
    /// Iteration number.
    pub iteration: i64,
    /// System prompt (captured in the header).
    pub system_prompt: &'a str,
    /// Ordered messages for this turn.
    pub messages: &'a [Value],
    /// Assistant text.
    pub assistant_text: &'a str,
    /// Tool calls.
    pub tool_calls: &'a [Value],
    /// Tool results.
    pub tool_results: &'a [Value],
    /// Token counts object.
    pub token_counts: Value,
    /// Tool schemas (captured in the header).
    pub tools: &'a [LlmTool],
}

#[derive(Debug, Default)]
struct LoggerState {
    file: Option<fs::File>,
    header_hash: HashMap<String, String>,
    seen_messages: HashMap<String, BTreeSet<String>>,
}

fn lock_state(state: &Mutex<LoggerState>) -> MutexGuard<'_, LoggerState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Opt-in LLM debug writer.
#[derive(Debug)]
pub struct LlmDebugLogger {
    base_dir: PathBuf,
    enabled: bool,
    state: Mutex<LoggerState>,
}

impl LlmDebugLogger {
    /// Build with an explicit directory and opt-in flag (tests, desktop).
    pub fn new(base_dir: impl Into<PathBuf>, enabled: bool) -> Self {
        Self {
            base_dir: base_dir.into(),
            enabled,
            state: Mutex::new(LoggerState::default()),
        }
    }

    /// Resolve `HIVE_HOME/llm_logs` and the opt-in env gate.
    ///
    /// `None` when `HIVE_HOME` cannot be resolved (no home directory).
    pub fn from_env() -> Option<Self> {
        let home = hive_home::resolve().ok()?;
        let enabled =
            env_truthy("HIVE_ENABLE_LLM_LOGS") && std::env::var_os("PYTEST_CURRENT_TEST").is_none();
        Some(Self::new(home.llm_logs_dir(), enabled))
    }

    /// Whether logging is enabled.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The log directory.
    pub fn base_dir(&self) -> &std::path::Path {
        &self.base_dir
    }

    /// Write header/turn records. Never raises; silently returns on any error.
    pub fn log_llm_turn(&self, turn: &LlmTurn<'_>) {
        if !self.enabled {
            return;
        }
        let mut state = lock_state(&self.state);
        if state.file.is_none() {
            state.file = open_log(&self.base_dir);
        }
        let Some(mut file) = state.file.take() else {
            return;
        };

        let timestamp = now_utc_iso();
        let serialized_tools = serialize_tools(turn.tools);
        let header_value = {
            let mut header = Map::new();
            header.insert(
                "system_prompt".to_string(),
                Value::String(turn.system_prompt.to_string()),
            );
            header.insert("tools".to_string(), Value::Array(serialized_tools.clone()));
            Value::Object(header)
        };
        let header_hash = content_hash(&header_value);
        if state.header_hash.get(turn.execution_id) != Some(&header_hash) {
            let mut record = Map::new();
            record.insert(
                "_kind".to_string(),
                Value::String("session_header".to_string()),
            );
            record.insert("timestamp".to_string(), Value::String(timestamp.clone()));
            record.insert(
                "execution_id".to_string(),
                Value::String(turn.execution_id.to_string()),
            );
            record.insert(
                "node_id".to_string(),
                Value::String(turn.node_id.to_string()),
            );
            record.insert(
                "stream_id".to_string(),
                Value::String(turn.stream_id.to_string()),
            );
            record.insert(
                "header_hash".to_string(),
                Value::String(header_hash.clone()),
            );
            record.insert(
                "system_prompt".to_string(),
                Value::String(turn.system_prompt.to_string()),
            );
            record.insert("tools".to_string(), Value::Array(serialized_tools));
            write_line(&mut file, &Value::Object(record));
            state
                .header_hash
                .insert(turn.execution_id.to_string(), header_hash.clone());
        }

        let seen = state
            .seen_messages
            .entry(turn.execution_id.to_string())
            .or_default();
        let mut message_hashes = Vec::with_capacity(turn.messages.len());
        let mut new_messages = Map::new();
        for message in turn.messages {
            let hash = content_hash(message);
            message_hashes.push(Value::String(hash.clone()));
            if !seen.contains(&hash) {
                seen.insert(hash.clone());
                new_messages.insert(hash, message.clone());
            }
        }

        let mut record = Map::new();
        record.insert("_kind".to_string(), Value::String("turn".to_string()));
        record.insert("timestamp".to_string(), Value::String(timestamp));
        record.insert(
            "execution_id".to_string(),
            Value::String(turn.execution_id.to_string()),
        );
        record.insert(
            "node_id".to_string(),
            Value::String(turn.node_id.to_string()),
        );
        record.insert(
            "stream_id".to_string(),
            Value::String(turn.stream_id.to_string()),
        );
        record.insert("iteration".to_string(), Value::from(turn.iteration));
        record.insert("header_hash".to_string(), Value::String(header_hash));
        record.insert("message_hashes".to_string(), Value::Array(message_hashes));
        record.insert("new_messages".to_string(), Value::Object(new_messages));
        record.insert(
            "assistant_text".to_string(),
            Value::String(turn.assistant_text.to_string()),
        );
        record.insert(
            "tool_calls".to_string(),
            Value::Array(turn.tool_calls.to_vec()),
        );
        record.insert(
            "tool_results".to_string(),
            Value::Array(turn.tool_results.to_vec()),
        );
        record.insert("token_counts".to_string(), turn.token_counts.clone());
        write_line(&mut file, &Value::Object(record));
        state.file = Some(file);
    }
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            let normalized = value.trim().to_lowercase();
            normalized == "1" || normalized == "true"
        })
        .unwrap_or(false)
}

fn open_log(base_dir: &std::path::Path) -> Option<fs::File> {
    fs::create_dir_all(base_dir).ok()?;
    let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let path = base_dir.join(format!("{timestamp}.jsonl"));
    OpenOptions::new().create(true).append(true).open(path).ok()
}

fn serialize_tools(tools: &[LlmTool]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            let parameters = if tool.parameters.is_null() {
                Value::Object(Map::new())
            } else {
                tool.parameters.clone()
            };
            let mut record = Map::new();
            record.insert("name".to_string(), Value::String(tool.name.clone()));
            record.insert(
                "description".to_string(),
                Value::String(tool.description.clone()),
            );
            record.insert("parameters".to_string(), parameters);
            Value::Object(record)
        })
        .collect()
}

/// `sha256(json.dumps(payload, default=str, sort_keys=True,
/// ensure_ascii=False)).hexdigest()[:16]`.
fn content_hash(payload: &Value) -> String {
    sha256_hex16(pyjson::dumps_sorted(payload, false).as_bytes())
}

/// `json.dumps(record, default=str) + "\n"` (ASCII-escaped).
fn write_line(file: &mut fs::File, record: &Value) {
    let mut line = pyjson::dumps(record, true);
    line.push('\n');
    let _ = file.write_all(line.as_bytes());
    let _ = file.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn read_lines(dir: &std::path::Path) -> Vec<Value> {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default();
        entries.sort();
        let Some(path) = entries.first() else {
            return Vec::new();
        };
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn turn<'a>(
        messages: &'a [Value],
        system_prompt: &'a str,
        tools: &'a [LlmTool],
    ) -> LlmTurn<'a> {
        LlmTurn {
            node_id: "node-1",
            stream_id: "stream-1",
            execution_id: "exec-1",
            iteration: 1,
            system_prompt,
            messages,
            assistant_text: "hello",
            tool_calls: &[],
            tool_results: &[],
            token_counts: json!({"input": 1, "output": 2}),
            tools,
        }
    }

    // Parity: framework/tracker/llm_debug_logger.py::log_llm_turn
    #[test]
    fn disabled_logger_writes_nothing() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let logger = LlmDebugLogger::new(temp.path().join("llm_logs"), false);
        assert!(!logger.enabled());
        nopanic(&logger, &[]);
        assert!(fs::read_dir(temp.path().join("llm_logs")).is_err());
    }

    fn nopanic(logger: &LlmDebugLogger, messages: &[Value]) {
        logger.log_llm_turn(&turn(messages, "sys", &[]));
    }

    // Parity: framework/tracker/llm_debug_logger.py::log_llm_turn
    #[test]
    fn header_once_and_message_delta() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let dir = temp.path().join("llm_logs");
        let logger = LlmDebugLogger::new(dir.clone(), true);
        let first_messages = vec![json!({"role": "user", "content": "one"})];
        logger.log_llm_turn(&turn(&first_messages, "sys", &[]));
        let second_messages = vec![
            json!({"role": "user", "content": "one"}),
            json!({"role": "assistant", "content": "two"}),
        ];
        logger.log_llm_turn(&turn(&second_messages, "sys", &[]));

        let lines = read_lines(&dir);
        assert_eq!(lines.len(), 3, "header + two turns: {lines:?}");
        assert_eq!(lines[0]["_kind"], "session_header");
        assert_eq!(lines[1]["_kind"], "turn");
        assert_eq!(lines[2]["_kind"], "turn");
        assert_eq!(lines[0]["header_hash"], lines[1]["header_hash"]);
        assert_eq!(lines[0]["header_hash"], lines[2]["header_hash"]);
        assert_eq!(lines[1]["new_messages"].as_object().map(Map::len), Some(1));
        assert_eq!(lines[2]["new_messages"].as_object().map(Map::len), Some(1));
        assert_eq!(lines[2]["message_hashes"].as_array().map(Vec::len), Some(2));
        for hash in lines[2]["message_hashes"]
            .as_array()
            .unwrap_or_else(|| panic!("hashes"))
        {
            let text = hash.as_str().unwrap_or_default();
            assert_eq!(text.len(), 16);
            assert!(text.chars().all(|ch| ch.is_ascii_hexdigit()));
        }
    }

    // Parity: framework/tracker/llm_debug_logger.py::log_llm_turn
    #[test]
    fn changed_prompt_reemits_header() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let dir = temp.path().join("llm_logs");
        let logger = LlmDebugLogger::new(dir.clone(), true);
        let messages = vec![json!({"role": "user"})];
        logger.log_llm_turn(&turn(&messages, "first", &[]));
        logger.log_llm_turn(&turn(&messages, "second", &[]));
        let lines = read_lines(&dir);
        let headers = lines
            .iter()
            .filter(|line| line["_kind"] == "session_header")
            .count();
        assert_eq!(headers, 2);
        assert_ne!(lines[0]["header_hash"], lines[2]["header_hash"]);
    }

    // Parity: framework/tracker/llm_debug_logger.py::_serialize_tools
    #[test]
    fn tools_are_serialized_once_in_the_header() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let dir = temp.path().join("llm_logs");
        let logger = LlmDebugLogger::new(dir.clone(), true);
        let tools = vec![LlmTool {
            name: "web_search".to_string(),
            description: "Search".to_string(),
            parameters: json!({"type": "object"}),
        }];
        let messages = vec![json!({"role": "user"})];
        logger.log_llm_turn(&turn(&messages, "sys", &tools));
        let lines = read_lines(&dir);
        assert_eq!(lines[0]["tools"][0]["name"], "web_search");
        assert_eq!(lines[0]["tools"][0]["parameters"]["type"], "object");
        assert!(lines[1].get("tools").is_none());
    }

    // Parity: framework/tracker/llm_debug_logger.py::_write_line
    #[test]
    fn non_ascii_is_ascii_escaped() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let dir = temp.path().join("llm_logs");
        let logger = LlmDebugLogger::new(dir.clone(), true);
        let messages = vec![json!({"role": "user", "content": "héllo 😀"})];
        logger.log_llm_turn(&turn(&messages, "sys", &[]));
        let raw = fs::read_to_string(
            fs::read_dir(&dir)
                .unwrap_or_else(|error| panic!("readdir: {error}"))
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .next()
                .unwrap_or_else(|| panic!("file")),
        )
        .unwrap_or_else(|error| panic!("read: {error}"));
        assert!(raw.contains("h\\u00e9llo"), "{raw}");
        assert!(raw.contains("\\ud83d\\ude00"), "{raw}");
        assert!(!raw.contains('😀'));
    }

    // Parity: framework/tracker/llm_debug_logger.py::_content_hash
    #[test]
    fn content_hash_is_stable_and_sorted() {
        let left = json!({"b": 1, "a": {"d": 2, "c": 3}});
        let right = json!({"a": {"c": 3, "d": 2}, "b": 1});
        assert_eq!(content_hash(&left), content_hash(&right));
        assert_eq!(content_hash(&left).len(), 16);
    }

    // Parity: framework/tracker/llm_debug_logger.py (never raises)
    #[test]
    fn unencodable_directory_never_panics() {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let blocker = temp.path().join("not_a_dir");
        fs::write(&blocker, b"x").unwrap_or_else(|error| panic!("write: {error}"));
        let logger = LlmDebugLogger::new(blocker, true);
        let messages = vec![json!({"role": "user"})];
        logger.log_llm_turn(&turn(&messages, "sys", &[]));
    }
}
