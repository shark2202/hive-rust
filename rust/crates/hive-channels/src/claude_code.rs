//! Queens run by Claude Code: their conversations, command lines,
//! environments, results and transcripts.
//!
//! Parity: `framework/server/claude_code_queens.py` and
//! `framework/server/queen_mail_mcp.py`. Reference
//! `go_hive/go-hive/internal/claudecode`.
//!
//! No process is started here: [`TurnRunner`] is the seam a caller implements
//! to run one `claude -p` turn (tests use a fake). Everything else — the
//! `claude_code:<queen>:<session>` conversation refs, the
//! `HIVE_HOME/claude_code/<queen>/conversations.json` session mapping, the
//! argument vector, the environment allowlist and the JSON result/transcript
//! parsers — is pure and offline (R-020).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use hive_foundation::atomicfs;
use hive_home::Home;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::config::ClaudeCodeQueenConfig;
use crate::queen_mail::Clause;

/// The conversation-ref prefix.
pub const REF_PREFIX: &str = "claude_code:";

/// The tools of the `hive` MCP server, as Claude Code names them.
pub const MCP_TOOLS: [&str; 2] = ["mcp__hive__list_queens", "mcp__hive__message_queen"];

/// How much of one tool call's input a transcript keeps.
pub const TOOL_INPUT_CHARS: usize = 600;
/// How much of one tool result a transcript keeps.
pub const TOOL_RESULT_CHARS: usize = 2000;

/// The environment variables her runs inherit (paths, locale, temp folders,
/// proxies): what a program needs to run and reach the network, nothing that
/// signs in.
const INHERITED: [&str; 40] = [
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "OS",
    "TEMP",
    "TMP",
    "TMPDIR",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "USERNAME",
    "USERDOMAIN",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "LANGUAGE",
    "TZ",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "LC_ALL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];

const INHERITED_PREFIXES: [&str; 2] = ["LC_", "XDG_"];

/// Whether `reference` names a Claude Code conversation rather than a Hive
/// session.
///
/// Parity: `claude_code_queens.py::is_conversation_ref`.
pub fn is_conversation_ref(reference: &str) -> bool {
    reference.starts_with(REF_PREFIX)
}

/// Name one conversation of a Claude Code queen.
///
/// Parity: `claude_code_queens.py::conversation_ref`.
pub fn conversation_ref(queen_id: &str, session_id: &str) -> String {
    format!("{REF_PREFIX}{queen_id}:{session_id}")
}

/// Read the queen id out of a conversation ref, splitting on the last colon
/// (queen ids may contain colons).
///
/// Parity: `claude_code_queens.py::_find`'s `ref[len(REF_PREFIX):].rsplit(":", 1)[0]`.
pub fn queen_id_of_ref(reference: &str) -> Option<String> {
    let rest = reference.strip_prefix(REF_PREFIX)?;
    Some(match rest.rsplit_once(':') {
        Some((queen_id, _)) => queen_id.to_string(),
        None => rest.to_string(),
    })
}

/// What Hive tells her about letters, before her own `system_prompt`.
///
/// Parity: `claude_code_queens.py::_system_prompt`.
pub fn system_note(name: &str) -> String {
    format!(
        "You are {name}, one of the queens of a Hive: agents who write to each other. Other queens write you \
letters; each arrives as \"[Name(queen_id)]: text\", and so does a reply to a letter of yours. What you end \
your turn with goes back to the queen this conversation is with, so just answer. To write to a queen \
yourself, use list_queens and message_queen (the hive MCP server); her answer comes back later as a new \
message in this conversation."
    )
}

/// Resolve a program name the way `shutil.which` does.
pub trait ProgramResolver: Send + Sync {
    /// The absolute program path, or `None` when it is not on `PATH`.
    fn resolve(&self, program: &str) -> Option<String>;
}

/// A resolver that searches `PATH` (and `PATHEXT` on Windows).
#[derive(Clone, Copy, Debug, Default)]
pub struct PathProgramResolver;

impl ProgramResolver for PathProgramResolver {
    fn resolve(&self, program: &str) -> Option<String> {
        if program.trim().is_empty() {
            return None;
        }
        if program.contains(['/', '\\']) {
            let path = Path::new(program);
            return executable(path).then(|| program.to_string());
        }
        let path = std::env::var_os("PATH")?;
        for directory in std::env::split_paths(&path) {
            if let Some(found) = resolve_in(&directory, program) {
                return Some(found.to_string_lossy().into_owned());
            }
        }
        None
    }
}

fn resolve_in(directory: &Path, program: &str) -> Option<PathBuf> {
    let candidate = directory.join(program);
    if executable(&candidate) {
        return Some(candidate);
    }
    #[cfg(windows)]
    {
        let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
        for extension in extensions.split(';') {
            if extension.is_empty() {
                continue;
            }
            let candidate = directory.join(format!("{program}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The command line of one turn.
///
/// Parity: `claude_code_queens.py::ClaudeCodeQueens._args`.
pub fn claude_args(
    config: &ClaudeCodeQueenConfig,
    session_id: &str,
    started: bool,
    mcp_config: Option<&Path>,
    resolver: &dyn ProgramResolver,
) -> Vec<String> {
    let command = if config.command.is_empty() {
        vec!["claude".to_string()]
    } else {
        config.command.clone()
    };
    let program = resolver
        .resolve(&command[0])
        .unwrap_or_else(|| command[0].clone());
    let mut args = Vec::with_capacity(command.len() + 16);
    args.push(program);
    args.extend(command[1..].iter().cloned());
    args.extend([
        "-p".to_string(),
        "--output-format".to_string(),
        "json".to_string(),
    ]);
    if started {
        args.extend(["--resume".to_string(), session_id.to_string()]);
    } else {
        args.extend(["--session-id".to_string(), session_id.to_string()]);
    }
    args.extend([
        "--permission-mode".to_string(),
        config.permission_mode.clone(),
    ]);

    let mut allowed = config.allowed_tools.clone();
    if let Some(path) = mcp_config {
        args.extend([
            "--mcp-config".to_string(),
            path.display().to_string(),
            "--strict-mcp-config".to_string(),
        ]);
        if config.permission_mode != "bypassPermissions" {
            for tool in MCP_TOOLS {
                if !allowed.iter().any(|allowed_tool| allowed_tool == tool) {
                    allowed.push(tool.to_string());
                }
            }
        }
    }
    if !allowed.is_empty() {
        args.push("--allowedTools".to_string());
        args.extend(allowed);
    }
    if !config.disallowed_tools.is_empty() {
        args.push("--disallowedTools".to_string());
        args.extend(config.disallowed_tools.iter().cloned());
    }
    if !config.add_dirs.is_empty() {
        args.push("--add-dir".to_string());
        args.extend(config.add_dirs.iter().cloned());
    }
    if let Some(model) = config.model.as_ref().filter(|model| !model.is_empty()) {
        args.extend(["--model".to_string(), model.clone()]);
    }
    let mut note = system_note(&config.name);
    if let Some(prompt) = config
        .system_prompt
        .as_ref()
        .filter(|prompt| !prompt.is_empty())
    {
        note.push_str("\n\n");
        note.push_str(prompt);
    }
    args.extend(["--append-system-prompt".to_string(), note]);
    args
}

/// The environment of her runs: an allowlist of what a program needs, never
/// Hive's own secrets. `Err` carries the reply the writer is told when she
/// should pay with an API key and has none.
///
/// Parity: `claude_code_queens.py::ClaudeCodeQueens._env`.
pub fn claude_env(
    config: &ClaudeCodeQueenConfig,
    home: &Home,
    environ: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in environ {
        let upper = key.to_uppercase();
        if INHERITED.contains(&upper.as_str())
            || INHERITED_PREFIXES
                .iter()
                .any(|prefix| upper.starts_with(*prefix))
        {
            values.insert(key.clone(), value.clone());
        }
    }
    let config_dir = match config.config_dir.as_ref().filter(|dir| !dir.is_empty()) {
        Some(dir) => dir.clone(),
        None => claude_home(home, &config.queen_id)
            .join("config")
            .display()
            .to_string(),
    };
    values.insert("CLAUDE_CONFIG_DIR".to_string(), config_dir);
    if config.auth == "subscription" {
        // A Claude plan signed in in her config folder; the caller logs the
        // warning once (upstream `_warned`).
    } else if let Some(api_key) = config.api_key.as_ref().filter(|key| !key.is_empty()) {
        values.insert("ANTHROPIC_API_KEY".to_string(), api_key.clone());
        if let Some(api_base) = config.api_base.as_ref().filter(|base| !base.is_empty()) {
            values.insert("ANTHROPIC_BASE_URL".to_string(), api_base.clone());
        }
    } else {
        return Err(format!(
            "(Her reply failed: she has no API key. Set queen_mail.claude_code.{}.api_key in configuration.json, \
or \"auth\": \"subscription\" to use a Claude plan signed in at your own risk.)",
            config.queen_id
        ));
    }
    for (key, value) in &config.env {
        values.insert(key.clone(), value.clone());
    }
    Ok(values.into_iter().collect())
}

/// The `hive` MCP server's environment for one conversation.
///
/// Parity: `claude_code_queens.py::_mcp_config`'s `env` block.
pub fn mcp_server_env(base_url: &str, token: &str, from_ref: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HIVE_QUEEN_MAIL_URL".to_string(), base_url.to_string()),
        ("HIVE_QUEEN_MAIL_TOKEN".to_string(), token.to_string()),
        ("HIVE_QUEEN_MAIL_FROM".to_string(), from_ref.to_string()),
    ])
}

/// The MCP config document (`{"mcpServers": {"hive": ...}}`) written for a
/// run. `command`/`args` name the `queen_mail_mcp` entry point.
pub fn mcp_config_document(
    base_url: &str,
    token: &str,
    from_ref: &str,
    command: &str,
    args: &[String],
) -> Value {
    serde_json::json!({
        "mcpServers": {
            "hive": {
                "type": "stdio",
                "command": command,
                "args": args,
                "env": mcp_server_env(base_url, token, from_ref),
            }
        }
    })
}

/// The result object `--output-format json` prints: the whole stdout, or its
/// last JSON line should anything precede it.
///
/// Parity: `claude_code_queens.py::_parse_result`.
pub fn parse_claude_result(stdout: &str) -> Option<Value> {
    let trimmed = stdout.trim();
    if let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    for line in stdout.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(value @ Value::Object(_)) = serde_json::from_str::<Value>(line) {
            return Some(value);
        }
    }
    None
}

fn value_as_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

// Parity-exempt: display-only JSON rendering for transcript tool inputs.
fn python_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("\"{}\"", escape_json(text)),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_json).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(object) => format!(
            "{{{}}}",
            object
                .iter()
                .map(|(key, value)| format!("\"{}\": {}", escape_json(key), python_json(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

fn clip_text(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    let mut clipped: String = chars[..limit.saturating_sub(1)].iter().collect();
    clipped.push('…');
    clipped
}

fn result_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                let object = part.as_object()?;
                if object.get("type").and_then(Value::as_str) != Some("text") {
                    return None;
                }
                Some(value_as_text(object.get("text")))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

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

/// One entry of a Claude Code session file as the dashboard shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    /// The record's timestamp (`""` when absent).
    pub at: String,
    /// `letter` (what she was handed), `text` (what she said), `tool` or
    /// `result`.
    pub kind: String,
    /// The text (clipped for tool input/results).
    pub text: String,
    /// The tool name, for `tool` entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Whether a `result` entry is an error.
    #[serde(default, skip_serializing_if = "is_false")]
    pub error: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Read one of Claude Code's session files as dashboard entries, in order.
/// Thinking, subagents' turns and bookkeeping are left out.
///
/// Parity: `claude_code_queens.py::_read_transcript`.
pub fn read_transcript(path: &Path) -> Vec<TranscriptEntry> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut entries = Vec::new();
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(record) = record.as_object() else {
            continue;
        };
        let record_type = record.get("type").and_then(Value::as_str).unwrap_or("");
        if record_type != "user" && record_type != "assistant" {
            continue;
        }
        if truthy(record.get("isMeta")) || truthy(record.get("isSidechain")) {
            continue;
        }
        let Some(message) = record.get("message").and_then(Value::as_object) else {
            continue;
        };
        let at = value_as_text(record.get("timestamp"));
        match message.get("content") {
            Some(Value::String(text)) => {
                let part = Value::Object(Map::from_iter([
                    ("type".to_string(), Value::String("text".into())),
                    ("text".to_string(), Value::String(text.clone())),
                ]));
                append_transcript_part(&mut entries, &at, record_type, &part);
            }
            Some(Value::Array(parts)) => {
                for part in parts {
                    if part.is_object() {
                        append_transcript_part(&mut entries, &at, record_type, part);
                    }
                }
            }
            _ => {}
        }
    }
    entries
}

fn append_transcript_part(
    entries: &mut Vec<TranscriptEntry>,
    at: &str,
    record_type: &str,
    part: &Value,
) {
    let Some(object) = part.as_object() else {
        return;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("text") => {
            let text = value_as_text(object.get("text"));
            if text.trim().is_empty() {
                return;
            }
            entries.push(TranscriptEntry {
                at: at.to_string(),
                kind: if record_type == "user" {
                    "letter".to_string()
                } else {
                    "text".to_string()
                },
                text,
                tool: None,
                error: false,
            });
        }
        Some("tool_use") => entries.push(TranscriptEntry {
            at: at.to_string(),
            kind: "tool".to_string(),
            text: clip_text(
                &python_json(object.get("input").unwrap_or(&Value::Null)),
                TOOL_INPUT_CHARS,
            ),
            tool: Some(value_as_text(object.get("name"))),
            error: false,
        }),
        Some("tool_result") => entries.push(TranscriptEntry {
            at: at.to_string(),
            kind: "result".to_string(),
            text: clip_text(&result_text(object.get("content")), TOOL_RESULT_CHARS),
            tool: None,
            error: matches!(object.get("is_error"), Some(Value::Bool(true))),
        }),
        _ => {}
    }
}

/// `HIVE_HOME/claude_code/<queen id>`.
pub fn claude_home(home: &Home, queen_id: &str) -> PathBuf {
    let segment = if valid_path_segment(queen_id) {
        queen_id
    } else {
        "__invalid__"
    };
    home.root.join("claude_code").join(segment)
}

/// Keep an id that becomes a directory or file name to one path segment.
pub fn valid_path_segment(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

/// The prompt one turn is handed: the inputs' texts joined by blank lines.
///
/// Parity: `claude_code_queens.py::ClaudeCodeQueens._work`'s
/// `"\n\n".join(item.text for item in batch)`.
pub fn batch_prompt(inputs: &[Input]) -> String {
    inputs
        .iter()
        .map(|input| input.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The persisted shape of one conversation in `conversations.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredConversation {
    /// The queen this conversation is with.
    pub peer: String,
    /// Where what she says goes when no letter in the turn says otherwise.
    pub reply_to: String,
    /// Whether her Claude Code session exists (resume rather than start).
    #[serde(default)]
    pub started: bool,
}

/// One letter waiting for her next turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// The letter/reply text (already phrased by queen mail).
    pub text: String,
    /// The hop id.
    pub hop: String,
    /// Chain depth.
    pub depth: i64,
    /// For a letter: the writer's session it came from.
    pub reply_to: Option<String>,
}

/// One of her conversations with a writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    /// `claude_code:<queen>:<session>`.
    pub reference: String,
    /// The queen id.
    pub queen_id: String,
    /// Her Claude Code session id.
    pub session_id: String,
    /// The queen this conversation is with.
    pub peer: String,
    /// The writer's latest return address.
    pub reply_to: String,
    /// Whether the session exists (resume rather than start).
    pub started: bool,
    /// What set off the turn now queued (memory only, as upstream).
    pub cause: Option<Clause>,
    /// Letters waiting for the next turn, in arrival order.
    pub queue: Vec<Input>,
}

/// One turn's inputs, resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnBatch {
    /// The conversation ref.
    pub reference: String,
    /// The queen id.
    pub queen_id: String,
    /// Her Claude Code session id.
    pub session_id: String,
    /// The queen this conversation is with.
    pub peer: String,
    /// Whether the session exists.
    pub started: bool,
    /// The newest input's hop and the deepest input's depth.
    pub cause: Option<Clause>,
    /// Where her words go.
    pub route: String,
    /// The prompt: the inputs' texts joined by blank lines.
    pub prompt: String,
}

/// What a turn runner returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnResult {
    /// What she ended the turn with, or why it failed.
    pub text: String,
    /// The corrected "session exists" state, when the runner learned it.
    pub started: Option<bool>,
}

/// A seam for running one `claude -p` turn. Implementations may spawn a
/// process; tests use a fake, and this crate never spawns one.
#[async_trait]
pub trait TurnRunner: Send + Sync {
    /// Run `prompt` in `session_id`, resuming when `started`.
    async fn run(
        &self,
        config: &ClaudeCodeQueenConfig,
        session_id: &str,
        started: bool,
        prompt: &str,
        mcp_config: Option<&Path>,
    ) -> TurnResult;
}

/// What her words go back as: [`crate::queen_mail::QueenMail::deliver_reply`]
/// takes these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeTurn {
    /// The conversation ref (the reply's `from_ref`).
    pub reference: String,
    /// The queen id.
    pub queen_id: String,
    /// The queen this conversation is with.
    pub peer: String,
    /// Where the reply goes.
    pub route: String,
    /// What she said (or why it failed).
    pub text: String,
    /// What set the turn off.
    pub cause: Option<Clause>,
}

/// The Claude Code queens' conversations and session mapping, persisted at
/// `HIVE_HOME/claude_code/<queen>/conversations.json`.
///
/// Parity: `claude_code_queens.py::ClaudeCodeQueens` (the conversation
/// dictionary and `_load`/`_save`) and the queue half of `_take`/`_work`.
pub struct ClaudeConversations {
    home: Home,
    inner: Mutex<Inner>,
}

struct Inner {
    loaded: BTreeSet<String>,
    conversations: Vec<Conversation>,
}

impl fmt::Debug for ClaudeConversations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeConversations")
            .field("home", &self.home.root)
            .finish_non_exhaustive()
    }
}

impl ClaudeConversations {
    /// Root the records at a Hive home.
    pub fn new(home: Home) -> Self {
        Self {
            home,
            inner: Mutex::new(Inner {
                loaded: BTreeSet::new(),
                conversations: Vec::new(),
            }),
        }
    }

    /// The Hive home.
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// `HIVE_HOME/claude_code/<queen id>`.
    pub fn queen_home(&self, queen_id: &str) -> PathBuf {
        claude_home(&self.home, queen_id)
    }

    /// `conversations.json` for one queen.
    pub fn conversations_file(&self, queen_id: &str) -> PathBuf {
        self.queen_home(queen_id).join("conversations.json")
    }

    /// Claude Code's file for one of her sessions, under the project folder
    /// of wherever it ran.
    ///
    /// Parity: `claude_code_queens.py::_session_file`.
    pub fn session_file(
        &self,
        config: &ClaudeCodeQueenConfig,
        session_id: &str,
    ) -> Option<PathBuf> {
        if !valid_path_segment(session_id) {
            return None;
        }
        let config_dir = match config.config_dir.as_ref().filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => self.queen_home(&config.queen_id).join("config"),
        };
        let projects = config_dir.join("projects");
        let entries = fs::read_dir(&projects).ok()?;
        let mut matches: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.path().join(format!("{session_id}.jsonl")))
            .filter(|path| path.is_file())
            .collect();
        matches.sort();
        matches.into_iter().next()
    }

    /// What was said and done in one conversation; `None` when the ref is
    /// unknown, `Some([])` when the transcript file is missing.
    ///
    /// Parity: `claude_code_queens.py::transcript`.
    pub fn transcript(
        &self,
        config: &ClaudeCodeQueenConfig,
        session_id: &str,
    ) -> Option<Vec<TranscriptEntry>> {
        let reference = conversation_ref(&config.queen_id, session_id);
        let _ = self.find(&reference)?;
        Some(
            self.session_file(config, session_id)
                .map(|path| read_transcript(&path))
                .unwrap_or_default(),
        )
    }

    /// Her conversations, newest session id first.
    pub fn conversations(&self, queen_id: &str) -> Vec<Conversation> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, queen_id);
        let mut conversations: Vec<Conversation> = inner
            .conversations
            .iter()
            .filter(|conversation| conversation.queen_id == queen_id)
            .cloned()
            .collect();
        conversations.sort_by(|left, right| right.session_id.cmp(&left.session_id));
        conversations
    }

    /// The conversation `reference` names.
    pub fn find(&self, reference: &str) -> Option<Conversation> {
        let queen_id = queen_id_of_ref(reference)?;
        if queen_id.is_empty() {
            return None;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, &queen_id);
        inner
            .conversations
            .iter()
            .find(|conversation| conversation.reference == reference)
            .cloned()
    }

    /// The queen behind a conversation ref.
    pub fn queen_of(&self, reference: &str) -> Option<String> {
        self.find(reference)
            .map(|conversation| conversation.queen_id)
    }

    /// What set off the turn now queued (or last run) in `reference`.
    pub fn cause_of(&self, reference: &str) -> Option<Clause> {
        self.find(reference)
            .and_then(|conversation| conversation.cause)
    }

    /// Hand a letter from `writer` to `queen_id`, in her conversation with
    /// `writer`; returns its ref. Her answer goes to `reply_to`.
    ///
    /// Parity: `claude_code_queens.py::ClaudeCodeQueens.letter`.
    pub fn letter(
        &self,
        queen_id: &str,
        writer: &str,
        reply_to: &str,
        text: &str,
        hop: &str,
        depth: i64,
    ) -> io::Result<String> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, queen_id);
        let index = inner.conversations.iter().position(|conversation| {
            conversation.queen_id == queen_id && conversation.peer == writer
        });
        let index = match index {
            Some(index) => index,
            None => {
                let session_id = Uuid::new_v4().to_string();
                let reference = conversation_ref(queen_id, &session_id);
                inner.conversations.push(Conversation {
                    reference: reference.clone(),
                    queen_id: queen_id.to_string(),
                    session_id,
                    peer: writer.to_string(),
                    reply_to: reply_to.to_string(),
                    started: false,
                    cause: None,
                    queue: Vec::new(),
                });
                inner.conversations.len() - 1
            }
        };
        inner.conversations[index].reply_to = reply_to.to_string();
        save_locked(&self.home, &inner, queen_id)?;
        let reference = inner.conversations[index].reference.clone();
        inner.conversations[index].queue.push(Input {
            text: text.to_string(),
            hop: hop.to_string(),
            depth,
            reply_to: Some(reply_to.to_string()),
        });
        Ok(reference)
    }

    /// Hand a reply from another queen into conversation `reference`; `false`
    /// when the ref is unknown.
    ///
    /// Parity: `claude_code_queens.py::ClaudeCodeQueens.reply`.
    pub fn reply(&self, reference: &str, text: &str, hop: &str, depth: i64) -> bool {
        let Some(queen_id) = queen_id_of_ref(reference) else {
            return false;
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, &queen_id);
        let Some(conversation) = inner
            .conversations
            .iter_mut()
            .find(|conversation| conversation.reference == reference)
        else {
            return false;
        };
        conversation.queue.push(Input {
            text: text.to_string(),
            hop: hop.to_string(),
            depth,
            reply_to: None,
        });
        true
    }

    /// Whether `reference` has letters waiting.
    pub fn has_pending(&self, reference: &str) -> bool {
        self.find(reference)
            .map(|conversation| !conversation.queue.is_empty())
            .unwrap_or(false)
    }

    /// How many letters wait in `reference`.
    pub fn pending_count(&self, reference: &str) -> usize {
        self.find(reference)
            .map(|conversation| conversation.queue.len())
            .unwrap_or(0)
    }

    /// Take the letters waiting in `reference` as one turn's batch.
    ///
    /// Parity: `claude_code_queens.py::ClaudeCodeQueens._work` (the batch's
    /// cause, route and prompt).
    pub fn take_batch(&self, reference: &str) -> Option<TurnBatch> {
        let queen_id = queen_id_of_ref(reference)?;
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, &queen_id);
        let conversation = inner
            .conversations
            .iter_mut()
            .find(|conversation| conversation.reference == reference)?;
        if conversation.queue.is_empty() {
            return None;
        }
        let batch = std::mem::take(&mut conversation.queue);
        let cause = Clause::new(
            batch.last()?.hop.clone(),
            batch.iter().map(|input| input.depth).max().unwrap_or(0),
        );
        conversation.cause = Some(cause.clone());
        let route = batch
            .iter()
            .rev()
            .find_map(|input| input.reply_to.clone())
            .unwrap_or_else(|| conversation.reply_to.clone());
        let prompt = batch_prompt(&batch);
        Some(TurnBatch {
            reference: conversation.reference.clone(),
            queen_id: conversation.queen_id.clone(),
            session_id: conversation.session_id.clone(),
            peer: conversation.peer.clone(),
            started: conversation.started,
            cause: Some(cause),
            route,
            prompt,
        })
    }

    /// Record whether her Claude Code session exists (and persist it).
    pub fn set_started(&self, reference: &str, started: bool) -> io::Result<()> {
        let Some(queen_id) = queen_id_of_ref(reference) else {
            return Ok(());
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, &queen_id);
        let Some(conversation) = inner
            .conversations
            .iter_mut()
            .find(|conversation| conversation.reference == reference)
        else {
            return Ok(());
        };
        conversation.started = started;
        save_locked(&self.home, &inner, &queen_id)
    }

    /// Record what set off the turn now running in `reference` (memory only).
    pub fn set_cause(&self, reference: &str, cause: Option<Clause>) {
        let Some(queen_id) = queen_id_of_ref(reference) else {
            return;
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        load_locked(&self.home, &mut inner, &queen_id);
        if let Some(conversation) = inner
            .conversations
            .iter_mut()
            .find(|conversation| conversation.reference == reference)
        {
            conversation.cause = cause;
        }
    }

    /// Run one batch through a [`TurnRunner`] and record the session state.
    ///
    /// Parity: `claude_code_queens.py::_work`'s `_turn` call and the
    /// `started` bookkeeping.
    pub async fn run_batch(
        &self,
        runner: &dyn TurnRunner,
        config: &ClaudeCodeQueenConfig,
        batch: &TurnBatch,
        mcp_config: Option<&Path>,
    ) -> io::Result<ClaudeTurn> {
        let result = runner
            .run(
                config,
                &batch.session_id,
                batch.started,
                &batch.prompt,
                mcp_config,
            )
            .await;
        if let Some(started) = result.started {
            self.set_started(&batch.reference, started)?;
        }
        Ok(ClaudeTurn {
            reference: batch.reference.clone(),
            queen_id: batch.queen_id.clone(),
            peer: batch.peer.clone(),
            route: batch.route.clone(),
            text: result.text,
            cause: batch.cause.clone(),
        })
    }
}

fn load_locked(home: &Home, inner: &mut Inner, queen_id: &str) {
    if !inner.loaded.insert(queen_id.to_string()) {
        return;
    }
    let path = claude_home(home, queen_id).join("conversations.json");
    let Ok(bytes) = fs::read(&path) else {
        return;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    let Some(conversations) = value.get("conversations").and_then(Value::as_object) else {
        return;
    };
    for (session_id, entry) in conversations {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let (Some(peer), Some(reply_to)) = (
            entry.get("peer").and_then(Value::as_str),
            entry.get("reply_to").and_then(Value::as_str),
        ) else {
            continue;
        };
        if session_id.is_empty() {
            continue;
        }
        let reference = conversation_ref(queen_id, session_id);
        if inner
            .conversations
            .iter()
            .any(|conversation| conversation.reference == reference)
        {
            continue;
        }
        inner.conversations.push(Conversation {
            reference,
            queen_id: queen_id.to_string(),
            session_id: session_id.clone(),
            peer: peer.to_string(),
            reply_to: reply_to.to_string(),
            started: matches!(entry.get("started"), Some(Value::Bool(true))),
            cause: None,
            queue: Vec::new(),
        });
    }
}

fn save_locked(home: &Home, inner: &Inner, queen_id: &str) -> io::Result<()> {
    let mut conversations = Map::new();
    for conversation in inner
        .conversations
        .iter()
        .filter(|conversation| conversation.queen_id == queen_id)
    {
        conversations.insert(
            conversation.session_id.clone(),
            serde_json::json!({
                "peer": conversation.peer,
                "reply_to": conversation.reply_to,
                "started": conversation.started,
            }),
        );
    }
    let document = serde_json::json!({"conversations": Value::Object(conversations)});
    let data = serde_json::to_vec_pretty(&document).map_err(io::Error::other)?;
    let path = claude_home(home, queen_id).join("conversations.json");
    atomicfs::write_file(&path, &data, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::claude_code_queen;

    struct FakeResolver(Option<&'static str>);

    impl ProgramResolver for FakeResolver {
        fn resolve(&self, _program: &str) -> Option<String> {
            self.0.map(str::to_string)
        }
    }

    fn config(value: Value) -> ClaudeCodeQueenConfig {
        claude_code_queen("claude_helper", value.as_object().unwrap())
    }

    #[test]
    fn conversation_refs_split_on_the_last_colon() {
        assert_eq!(
            conversation_ref("claude_helper", "s-1"),
            "claude_code:claude_helper:s-1"
        );
        assert!(is_conversation_ref("claude_code:q:s"));
        assert!(!is_conversation_ref("s-1"));
        assert_eq!(
            queen_id_of_ref("claude_code:queen:with:colon:s-1").as_deref(),
            Some("queen:with:colon")
        );
        assert_eq!(queen_id_of_ref("claude_code:q").as_deref(), Some("q"));
        assert_eq!(queen_id_of_ref("plain"), None);
    }

    #[test]
    fn arguments_match_the_upstream_order() {
        let queen = config(serde_json::json!({
            "name": "Claude",
            "command": ["claude", "--flag"],
            "permission_mode": "acceptEdits",
            "allowed_tools": ["Read"],
            "disallowed_tools": ["Bash"],
            "add_dirs": ["/tmp/项目"],
            "model": "claude-sonnet",
            "system_prompt": "用中文回答"
        }));
        let args = claude_args(
            &queen,
            "s-1",
            false,
            Some(Path::new("/tmp/mcp.json")),
            &FakeResolver(Some("/usr/bin/claude")),
        );
        let expected = vec![
            "/usr/bin/claude",
            "--flag",
            "-p",
            "--output-format",
            "json",
            "--session-id",
            "s-1",
            "--permission-mode",
            "acceptEdits",
            "--mcp-config",
            "/tmp/mcp.json",
            "--strict-mcp-config",
            "--allowedTools",
            "Read",
            "mcp__hive__list_queens",
            "mcp__hive__message_queen",
            "--disallowedTools",
            "Bash",
            "--add-dir",
            "/tmp/项目",
            "--model",
            "claude-sonnet",
            "--append-system-prompt",
        ];
        assert_eq!(&args[..expected.len()], expected.as_slice());
        let note = args.last().unwrap();
        assert!(note.starts_with("You are Claude, one of the queens"));
        assert!(note.ends_with("\n\n用中文回答"));

        // A resumed run uses --resume; bypass mode does not add MCP tools.
        let resumed = config(serde_json::json!({
            "permission_mode": "bypassPermissions",
            "system_prompt": ""
        }));
        let args = claude_args(
            &resumed,
            "s-2",
            true,
            Some(Path::new("/tmp/mcp.json")),
            &FakeResolver(None),
        );
        assert_eq!(args[0], "claude");
        assert!(args.windows(2).any(|pair| pair == ["--resume", "s-2"]));
        assert!(!args.iter().any(|arg| arg == "mcp__hive__list_queens"));
        assert_eq!(args.last().unwrap(), &system_note("claude_helper"));
    }

    #[test]
    fn environment_allowlist_excludes_secrets_and_sorts() {
        let home = Home::new("/tmp/hive-home");
        let queen = config(serde_json::json!({
            "name": "Claude",
            "api_key": "sk-ant-secret",
            "api_base": "https://gateway.example",
            "env": {"GREETING": "你好", "PATH": "/override"}
        }));
        let environ = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("HOME".to_string(), "/home/u".to_string()),
            ("LC_CTYPE".to_string(), "UTF-8".to_string()),
            ("ANTHROPIC_API_KEY".to_string(), "leak".to_string()),
            ("AWS_SECRET_ACCESS_KEY".to_string(), "leak".to_string()),
        ];
        let env = claude_env(&queen, &home, &environ).unwrap();
        let map: BTreeMap<_, _> = env.iter().cloned().collect();
        assert_eq!(
            map.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-ant-secret")
        );
        assert_eq!(
            map.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://gateway.example")
        );
        assert_eq!(map.get("GREETING").map(String::as_str), Some("你好"));
        assert_eq!(map.get("PATH").map(String::as_str), Some("/override"));
        assert_eq!(
            map.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/tmp/hive-home/claude_code/claude_helper/config")
        );
        assert!(!map.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(env.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    }

    #[test]
    fn missing_api_key_is_a_reply_and_subscription_needs_none() {
        let home = Home::new("/tmp/hive-home");
        let queen = config(serde_json::json!({"name": "Claude"}));
        let error = claude_env(&queen, &home, &[]).unwrap_err();
        assert!(error.contains("she has no API key"));
        assert!(error.contains("queen_mail.claude_code.claude_helper.api_key"));

        let subscription = config(serde_json::json!({"auth": "subscription"}));
        let env = claude_env(&subscription, &home, &[]).unwrap();
        assert!(!env.iter().any(|(key, _)| key == "ANTHROPIC_API_KEY"));
        assert!(env.iter().any(|(key, _)| key == "CLAUDE_CONFIG_DIR"));
    }

    #[test]
    fn mcp_document_names_the_entry_point_and_token() {
        let document = mcp_config_document(
            "http://127.0.0.1:8080",
            "token-1",
            "claude_code:claude_helper:s-1",
            "/usr/bin/hive",
            &["queen-mail-mcp".to_string()],
        );
        assert_eq!(document["mcpServers"]["hive"]["type"], "stdio");
        assert_eq!(
            document["mcpServers"]["hive"]["env"]["HIVE_QUEEN_MAIL_FROM"],
            "claude_code:claude_helper:s-1"
        );
        assert_eq!(document["mcpServers"]["hive"]["args"][0], "queen-mail-mcp");
    }

    #[test]
    fn result_parsing_takes_the_whole_stdout_or_last_json_line() {
        assert!(parse_claude_result("").is_none());
        let whole = parse_claude_result(r#"{"is_error": false, "result": "你好"}"#).unwrap();
        assert_eq!(whole["result"], "你好");
        let lines = "warning: noisy\n{\"result\": \"first\"}\nnot json\n{\"result\": \"last\"}";
        assert_eq!(parse_claude_result(lines).unwrap()["result"], "last");
        assert!(parse_claude_result("[1, 2, 3]").is_none());
    }

    #[test]
    fn transcript_keeps_user_assistant_parts_and_drops_bookkeeping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let lines = [
            serde_json::json!({"type": "user", "timestamp": "t1", "message": {"content": "你好"}}),
            serde_json::json!({"type": "assistant", "isMeta": true, "message": {"content": "hidden"}}),
            serde_json::json!({"type": "assistant", "isSidechain": true, "message": {"content": "hidden"}}),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "t2",
                "message": {"content": [
                    {"type": "text", "text": "  看这里 "},
                    {"type": "text", "text": "   "},
                    {"type": "tool_use", "name": "read_file", "input": {"path": "/tmp/狐狸.txt"}},
                    {"type": "tool_result", "content": [{"type": "text", "text": "结果"}], "is_error": false}
                ]}
            }),
            serde_json::json!({"type": "system", "message": {"content": "ignored"}}),
        ]
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(&path, lines).unwrap();
        let entries = read_transcript(&path);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].kind, "letter");
        assert_eq!(entries[0].text, "你好");
        assert_eq!(entries[1].kind, "text");
        assert_eq!(entries[1].text, "  看这里 ");
        assert_eq!(entries[2].kind, "tool");
        assert_eq!(entries[2].tool.as_deref(), Some("read_file"));
        assert!(entries[2].text.contains("狐狸"));
        assert_eq!(entries[3].kind, "result");
        assert_eq!(entries[3].text, "结果");
        assert!(!entries[3].error);
        assert!(read_transcript(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn clip_keeps_limit_minus_one_code_points_and_ellipsis() {
        assert_eq!(clip_text("你好世界", 4), "你好世界");
        assert_eq!(clip_text("你好世界", 3), "你好…");
    }

    #[test]
    fn conversations_persist_and_reload_with_unicode_peer() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        // A hand-made record from a previous server round-trips on load.
        fs::create_dir_all(home.root.join("claude_code/claude_helper")).unwrap();
        fs::write(
            home.root.join("claude_code/claude_helper/conversations.json"),
            br#"{"conversations": {"s-old": {"peer": "queen_old", "reply_to": "s-0", "started": true}}}"#,
        )
        .unwrap();
        let store = ClaudeConversations::new(Home::new(dir.path()));
        let reference = store
            .letter(
                "claude_helper",
                "queen_女王",
                "s-origin",
                "第一封",
                "hop_1",
                1,
            )
            .unwrap();
        assert!(reference.starts_with("claude_code:claude_helper:"));
        let session_id = reference.rsplit(':').next().unwrap().to_string();
        assert!(Uuid::parse_str(&session_id).is_ok());
        // A fresh store reads both the hand-made record and the new one.
        let reloaded = ClaudeConversations::new(Home::new(dir.path()));
        let loaded = reloaded.find(&reference).unwrap();
        assert_eq!(loaded.peer, "queen_女王");
        assert_eq!(loaded.reply_to, "s-origin");
        assert!(!loaded.started);
        assert_eq!(
            reloaded
                .queen_of("claude_code:claude_helper:s-old")
                .as_deref(),
            Some("claude_helper")
        );
        // Non-object / missing-field entries are skipped.
        assert!(reloaded.find("claude_code:claude_helper:nope").is_none());
        assert!(reloaded.find("claude_code:claude_helper:s-bad").is_none());
    }

    #[test]
    fn batched_turns_use_the_newest_route_and_deepest_cause() {
        let dir = tempfile::tempdir().unwrap();
        let store = ClaudeConversations::new(Home::new(dir.path()));
        let reference = store
            .letter("claude_helper", "queen_growth", "s-1", "one", "hop_1", 2)
            .unwrap();
        assert!(store.reply(&reference, "reply", "hop_2", 5));
        assert!(store.has_pending(&reference));
        assert_eq!(store.pending_count(&reference), 2);
        let batch = store.take_batch(&reference).unwrap();
        assert_eq!(batch.prompt, "one\n\nreply");
        assert_eq!(batch.cause, Some(Clause::new("hop_2", 5)));
        assert_eq!(batch.route, "s-1");
        assert!(!batch.started);
        assert!(store.take_batch(&reference).is_none());
        assert_eq!(store.cause_of(&reference), Some(Clause::new("hop_2", 5)));
        assert!(!store.reply("claude_code:claude_helper:unknown", "x", "hop", 1));
    }

    #[test]
    fn session_file_finds_the_first_sorted_project() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        let store = ClaudeConversations::new(home);
        let queen = config(serde_json::json!({
            "name": "Claude",
            "config_dir": dir.path().join("config").display().to_string()
        }));
        let projects = dir.path().join("config/projects");
        fs::create_dir_all(projects.join("b-project")).unwrap();
        fs::create_dir_all(projects.join("a-project")).unwrap();
        fs::write(projects.join("b-project/s-1.jsonl"), "{}").unwrap();
        fs::write(projects.join("a-project/s-1.jsonl"), "{}").unwrap();
        let found = store.session_file(&queen, "s-1").unwrap();
        assert_eq!(found, projects.join("a-project/s-1.jsonl"));
        assert!(store.session_file(&queen, "../s-1").is_none());
        assert!(store.session_file(&queen, "s-2").is_none());
    }

    struct FakeRunner;

    #[async_trait]
    impl TurnRunner for FakeRunner {
        async fn run(
            &self,
            _config: &ClaudeCodeQueenConfig,
            session_id: &str,
            _started: bool,
            prompt: &str,
            _mcp_config: Option<&Path>,
        ) -> TurnResult {
            assert!(prompt.contains("你好"));
            assert!(!session_id.is_empty());
            TurnResult {
                text: "她的回答".to_string(),
                started: Some(true),
            }
        }
    }

    #[tokio::test]
    async fn turn_runner_seam_records_started_and_returns_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let store = ClaudeConversations::new(Home::new(dir.path()));
        let reference = store
            .letter("claude_helper", "queen_growth", "s-1", "你好", "hop_1", 1)
            .unwrap();
        let batch = store.take_batch(&reference).unwrap();
        let queen = config(serde_json::json!({"name": "Claude"}));
        let turn = store
            .run_batch(&FakeRunner, &queen, &batch, None)
            .await
            .unwrap();
        assert_eq!(turn.text, "她的回答");
        assert_eq!(turn.route, "s-1");
        assert_eq!(turn.reference, reference);
        assert!(store.find(&reference).unwrap().started);
        // The started flag is persisted.
        let reloaded = ClaudeConversations::new(Home::new(dir.path()));
        assert!(reloaded.find(&reference).unwrap().started);
    }

    #[test]
    fn conversation_summaries_are_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = ClaudeConversations::new(Home::new(dir.path()));
        let first = store
            .letter("claude_helper", "queen_a", "s-a", "one", "hop_1", 1)
            .unwrap();
        let second = store
            .letter("claude_helper", "queen_b", "s-b", "two", "hop_2", 1)
            .unwrap();
        let conversations = store.conversations("claude_helper");
        assert_eq!(conversations.len(), 2);
        // The newest UUIDv4 string sorts first, matching the reference's
        // newest-session-id order.
        let mut session_ids = vec![first, second]
            .into_iter()
            .map(|reference| reference.rsplit(':').next().unwrap().to_string())
            .collect::<Vec<_>>();
        session_ids.sort_by(|left, right| right.cmp(left));
        assert_eq!(conversations[0].session_id, session_ids[0]);
    }

    #[test]
    fn path_segments_reject_traversal() {
        assert!(valid_path_segment("claude_helper"));
        assert!(valid_path_segment("女王"));
        assert!(!valid_path_segment("../x"));
        assert!(!valid_path_segment("a/b"));
        assert!(!valid_path_segment(".."));
    }
}
