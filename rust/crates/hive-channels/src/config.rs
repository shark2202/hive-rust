//! `queen_mail` / `channels` configuration readers.
//!
//! Parity: `framework/config.py::get_queen_mail_config` and
//! `_claude_code_queen`, plus `channels.py::start_channels`'s `enabled` gate.
//! Missing or wrongly typed values keep their defaults; a `queens` that is
//! not a list means every queen takes part.
//!
//! `serde_json` is built with `preserve_order`, so `queen_mail.claude_code`
//! keeps the order it was written in, as Python's ordered dict does.

use std::fmt;

use hive_home::Home;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::directory::QueenDirectory;

/// One queen another queen may write to (`list_queens` row subset).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    /// Queen profile id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Display title.
    pub title: String,
}

/// A queen run by Claude Code, as `queen_mail.claude_code.<id>` configures
/// her.
///
/// Parity: `framework/config.py::ClaudeCodeQueenConfig`. `Debug` redacts the
/// API key the way upstream's `repr=False` does.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeQueenConfig {
    /// Queen profile id (`queen_mail.claude_code.<id>` key).
    pub queen_id: String,
    /// What other queens see in `list_queens`.
    pub name: String,
    /// Display title.
    pub title: String,
    /// The Claude Code program and any arguments before Hive's.
    pub command: Vec<String>,
    /// `"api_key"` (supported) or `"subscription"` (at the user's risk).
    pub auth: String,
    /// The Anthropic API key, when `auth` is `"api_key"`.
    pub api_key: Option<String>,
    /// `ANTHROPIC_BASE_URL` for her runs.
    pub api_base: Option<String>,
    /// Her `CLAUDE_CONFIG_DIR`; `None` uses
    /// `HIVE_HOME/claude_code/<id>/config`.
    pub config_dir: Option<String>,
    /// The folder she works in; `None` uses
    /// `HIVE_HOME/claude_code/<id>/workspace`.
    pub cwd: Option<String>,
    /// Passed to `--permission-mode` as is.
    pub permission_mode: String,
    /// Passed to `--allowedTools`.
    pub allowed_tools: Vec<String>,
    /// Passed to `--disallowedTools`.
    pub disallowed_tools: Vec<String>,
    /// Passed to `--add-dir`.
    pub add_dirs: Vec<String>,
    /// Passed to `--model`.
    pub model: Option<String>,
    /// Longest one turn of hers may run.
    pub timeout_minutes: i64,
    /// Appended to her system prompt after Hive's note.
    pub system_prompt: Option<String>,
    /// Extra environment variables, in source order.
    pub env: Vec<(String, String)>,
}

impl fmt::Debug for ClaudeCodeQueenConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeCodeQueenConfig")
            .field("queen_id", &self.queen_id)
            .field("name", &self.name)
            .field("title", &self.title)
            .field("command", &self.command)
            .field("auth", &self.auth)
            .field("api_key", &self.api_key.as_ref().map(|_| "«redacted»"))
            .field("api_base", &self.api_base)
            .field("config_dir", &self.config_dir)
            .field("cwd", &self.cwd)
            .field("permission_mode", &self.permission_mode)
            .field("allowed_tools", &self.allowed_tools)
            .field("disallowed_tools", &self.disallowed_tools)
            .field("add_dirs", &self.add_dirs)
            .field("model", &self.model)
            .field("timeout_minutes", &self.timeout_minutes)
            .field("system_prompt", &self.system_prompt)
            .field(
                "env_keys",
                &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Default for ClaudeCodeQueenConfig {
    fn default() -> Self {
        Self {
            queen_id: String::new(),
            name: String::new(),
            title: DEFAULT_CLAUDE_TITLE.to_string(),
            command: vec![DEFAULT_CLAUDE_COMMAND.to_string()],
            auth: "api_key".to_string(),
            api_key: None,
            api_base: None,
            config_dir: None,
            cwd: None,
            permission_mode: DEFAULT_CLAUDE_PERMISSION_MODE.to_string(),
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            add_dirs: Vec::new(),
            model: None,
            timeout_minutes: DEFAULT_CLAUDE_TIMEOUT_MINUTES,
            system_prompt: None,
            env: Vec::new(),
        }
    }
}

/// Default title of a Claude Code queen.
pub const DEFAULT_CLAUDE_TITLE: &str = "Claude Code";
/// Default program a Claude Code queen runs.
pub const DEFAULT_CLAUDE_COMMAND: &str = "claude";
/// Default `--permission-mode`.
pub const DEFAULT_CLAUDE_PERMISSION_MODE: &str = "default";
/// Default longest turn, in minutes.
pub const DEFAULT_CLAUDE_TIMEOUT_MINUTES: i64 = 30;
/// Default letters one queen may send a day.
pub const DEFAULT_DAILY_LIMIT: i64 = 100;
/// Default chain depth.
pub const DEFAULT_MAX_DEPTH: i64 = 8;
/// Default Claude Code turns that may run at once.
pub const DEFAULT_MAX_PARALLEL_TURNS: i64 = 2;

/// The `queen_mail` section, with upstream's defaults.
///
/// Parity: `framework/config.py::QueenMailConfig`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueenMailConfig {
    /// Off by default.
    pub enabled: bool,
    /// Who takes part; `None` means every queen not removed from the catalog.
    pub queens: Option<Vec<String>>,
    /// Letters one queen may send in a day (replies don't count).
    pub daily_limit: i64,
    /// Hops (a letter or reply) in one chain.
    pub max_depth: i64,
    /// Queens run by Claude Code, in source order.
    pub claude_code: Vec<ClaudeCodeQueenConfig>,
    /// Claude Code turns that may run at once.
    pub max_parallel_turns: i64,
}

impl Default for QueenMailConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            queens: None,
            daily_limit: DEFAULT_DAILY_LIMIT,
            max_depth: DEFAULT_MAX_DEPTH,
            claude_code: Vec::new(),
            max_parallel_turns: DEFAULT_MAX_PARALLEL_TURNS,
        }
    }
}

impl QueenMailConfig {
    /// Whether `queen_id` may write and be written to. Claude Code queens take
    /// part whatever `queens` says.
    ///
    /// Parity: `QueenMailConfig.includes`.
    pub fn includes(&self, queen_id: &str) -> bool {
        if !self.enabled {
            return false;
        }
        if self.claude(queen_id).is_some() {
            return true;
        }
        match &self.queens {
            None => true,
            Some(queens) => queens.iter().any(|listed| listed == queen_id),
        }
    }

    /// The Claude Code queen `queen_id` names.
    pub fn claude(&self, queen_id: &str) -> Option<&ClaudeCodeQueenConfig> {
        self.claude_code
            .iter()
            .find(|queen| queen.queen_id == queen_id)
    }

    /// The queens `queen_id` may write to: every queen taking part but her.
    ///
    /// Parity: `queen_mail.py::QueenMail.correspondents`. Hive queens come
    /// from the catalog in catalog order, then Claude Code queens in
    /// configuration order.
    pub fn correspondents(
        &self,
        queen_id: Option<&str>,
        directory: &dyn QueenDirectory,
    ) -> Vec<Contact> {
        if !self.enabled {
            return Vec::new();
        }
        let mut contacts: Vec<Contact> = directory
            .list()
            .into_iter()
            .filter(|queen| {
                Some(queen.id.as_str()) != queen_id
                    && self.claude(&queen.id).is_none()
                    && self.includes(&queen.id)
            })
            .map(|mut queen| {
                if queen.name.is_empty() {
                    queen.name = queen.id.clone();
                }
                queen
            })
            .collect();
        contacts.extend(
            self.claude_code
                .iter()
                .filter(|queen| Some(queen.queen_id.as_str()) != queen_id)
                .map(|queen| Contact {
                    id: queen.queen_id.clone(),
                    name: queen.name.clone(),
                    title: queen.title.clone(),
                }),
        );
        contacts
    }
}

fn text_value(raw: &Map<String, Value>, key: &str, fallback: Option<&str>) -> Option<String> {
    match raw.get(key) {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        _ => fallback.map(str::to_string),
    }
}

/// Python's `texts()`: keep the non-empty strings of a JSON list.
fn texts_value(raw: &Map<String, Value>, key: &str) -> Vec<String> {
    match raw.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn command_value(raw: &Map<String, Value>) -> Vec<String> {
    if let Some(Value::String(text)) = raw.get("command")
        && !text.trim().is_empty()
    {
        return vec![text.clone()];
    }
    let command = texts_value(raw, "command");
    if command.is_empty() {
        vec![DEFAULT_CLAUDE_COMMAND.to_string()]
    } else {
        command
    }
}

/// Python's `isinstance(value, int) and not isinstance(value, bool) and value >= 1`.
fn positive_value(raw: &Map<String, Value>, key: &str, fallback: i64) -> i64 {
    match raw.get(key) {
        Some(Value::Number(number)) => number
            .as_i64()
            .filter(|value| *value >= 1)
            .unwrap_or(fallback),
        _ => fallback,
    }
}

/// One `queen_mail.claude_code` entry with upstream's defaults.
///
/// Parity: `config.py::_claude_code_queen`.
pub fn claude_code_queen(queen_id: &str, raw: &Map<String, Value>) -> ClaudeCodeQueenConfig {
    let auth = match raw.get("auth") {
        Some(Value::String(auth)) if auth == "api_key" || auth == "subscription" => auth.clone(),
        _ => "api_key".to_string(),
    };
    let env = match raw.get("env") {
        Some(Value::Object(entries)) => entries
            .iter()
            .filter_map(|(key, value)| match value {
                Value::String(text) => Some((key.clone(), text.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    ClaudeCodeQueenConfig {
        queen_id: queen_id.to_string(),
        name: text_value(raw, "name", Some(queen_id)).unwrap_or_else(|| queen_id.to_string()),
        title: text_value(raw, "title", Some(DEFAULT_CLAUDE_TITLE))
            .unwrap_or_else(|| DEFAULT_CLAUDE_TITLE.to_string()),
        command: command_value(raw),
        auth,
        api_key: text_value(raw, "api_key", None),
        api_base: text_value(raw, "api_base", None),
        config_dir: text_value(raw, "config_dir", None),
        cwd: text_value(raw, "cwd", None),
        permission_mode: text_value(raw, "permission_mode", Some(DEFAULT_CLAUDE_PERMISSION_MODE))
            .unwrap_or_else(|| DEFAULT_CLAUDE_PERMISSION_MODE.to_string()),
        allowed_tools: texts_value(raw, "allowed_tools"),
        disallowed_tools: texts_value(raw, "disallowed_tools"),
        add_dirs: texts_value(raw, "add_dirs"),
        model: text_value(raw, "model", None),
        timeout_minutes: positive_value(raw, "timeout_minutes", DEFAULT_CLAUDE_TIMEOUT_MINUTES),
        system_prompt: text_value(raw, "system_prompt", None),
        env,
    }
}

/// Read the `queen_mail` section from an already-parsed configuration object.
///
/// Parity: `config.py::get_queen_mail_config`.
pub fn queen_mail_config(root: &Value) -> QueenMailConfig {
    let Some(section) = root.get("queen_mail").and_then(Value::as_object) else {
        return QueenMailConfig::default();
    };
    let default = QueenMailConfig::default();
    let queens = match section.get("queens") {
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) if !text.is_empty() => Some(text.clone()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    };
    let claude_code = match section.get("claude_code") {
        Some(Value::Object(entries)) => entries
            .iter()
            .filter(|(queen_id, _)| !queen_id.is_empty())
            .filter_map(|(queen_id, entry)| {
                entry
                    .as_object()
                    .map(|entry| claude_code_queen(queen_id, entry))
            })
            .collect(),
        _ => Vec::new(),
    };
    QueenMailConfig {
        enabled: matches!(section.get("enabled"), Some(Value::Bool(true))),
        queens,
        daily_limit: positive_value(section, "daily_limit", default.daily_limit),
        max_depth: positive_value(section, "max_depth", default.max_depth),
        max_parallel_turns: positive_value(
            section,
            "max_parallel_turns",
            default.max_parallel_turns,
        ),
        claude_code,
    }
}

/// Read `<HIVE_HOME>/configuration.json`'s `queen_mail` section.
pub fn load_queen_mail_config(home: &Home) -> QueenMailConfig {
    queen_mail_config(&Value::Object(hive_conf::load(home)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_when_absent() {
        let config = queen_mail_config(&json!({}));
        assert!(!config.enabled);
        assert_eq!(config.queens, None);
        assert_eq!(config.daily_limit, 100);
        assert_eq!(config.max_depth, 8);
        assert_eq!(config.max_parallel_turns, 2);
        assert!(config.claude_code.is_empty());
        assert!(!config.includes("queen_growth"));
    }

    #[test]
    fn enabled_is_only_json_true() {
        assert!(!queen_mail_config(&json!({"queen_mail": {"enabled": 1}})).enabled);
        assert!(!queen_mail_config(&json!({"queen_mail": {"enabled": "yes"}})).enabled);
        assert!(queen_mail_config(&json!({"queen_mail": {"enabled": true}})).enabled);
    }

    #[test]
    fn queens_list_and_limits_are_validated() {
        let config = queen_mail_config(&json!({
            "queen_mail": {
                "enabled": true,
                "queens": ["queen_growth", "", 3, "queen_sales"],
                "daily_limit": 0,
                "max_depth": 2.0,
                "max_parallel_turns": 5
            }
        }));
        assert_eq!(
            config.queens,
            Some(vec!["queen_growth".to_string(), "queen_sales".to_string()])
        );
        assert_eq!(config.daily_limit, 100); // 0 is not >= 1
        assert_eq!(config.max_depth, 8); // 2.0 is not a JSON integer
        assert_eq!(config.max_parallel_turns, 5);

        let non_list =
            queen_mail_config(&json!({"queen_mail": {"enabled": true, "queens": "all"}}));
        assert_eq!(non_list.queens, None);
        assert!(non_list.includes("anything"));
    }

    #[test]
    fn claude_code_entry_parses_defaults_and_overrides() {
        let config = queen_mail_config(&json!({
            "queen_mail": {
                "enabled": true,
                "queens": [],
                "claude_code": {
                    "claude_helper": {
                        "name": "Claude",
                        "api_key": "sk-ant-test",
                        "permission_mode": "acceptEdits",
                        "allowed_tools": ["Read", "", 1],
                        "add_dirs": ["/tmp/项目"],
                        "timeout_minutes": 0,
                        "env": {"LANG": "zh_CN.UTF-8", "BAD": 1},
                        "auth": "weird"
                    }
                }
            }
        }));
        let queen = config.claude("claude_helper").unwrap();
        assert_eq!(queen.name, "Claude");
        assert_eq!(queen.title, "Claude Code");
        assert_eq!(queen.command, vec!["claude".to_string()]);
        assert_eq!(queen.auth, "api_key");
        assert_eq!(queen.api_key.as_deref(), Some("sk-ant-test"));
        assert_eq!(queen.permission_mode, "acceptEdits");
        assert_eq!(queen.allowed_tools, vec!["Read".to_string()]);
        assert_eq!(queen.add_dirs, vec!["/tmp/项目".to_string()]);
        assert_eq!(queen.timeout_minutes, 30);
        assert_eq!(
            queen.env,
            vec![("LANG".to_string(), "zh_CN.UTF-8".to_string())]
        );
        // Claude Code queens take part even when `queens` is an empty list.
        assert!(config.includes("claude_helper"));
        assert!(!config.includes("queen_growth"));
        // Debug never prints the key.
        assert!(!format!("{queen:?}").contains("sk-ant-test"));
    }

    #[test]
    fn claude_code_order_and_command_forms() {
        let config = queen_mail_config(&json!({
            "queen_mail": {
                "enabled": true,
                "claude_code": {
                    "queen_b": {"command": "claude-next"},
                    "queen_a": {"command": ["claude", "--flag"], "auth": "subscription"}
                }
            }
        }));
        let ids: Vec<&str> = config
            .claude_code
            .iter()
            .map(|queen| queen.queen_id.as_str())
            .collect();
        assert_eq!(ids, vec!["queen_b", "queen_a"]);
        assert_eq!(
            config.claude("queen_b").unwrap().command,
            vec!["claude-next"]
        );
        assert_eq!(
            config.claude("queen_a").unwrap().command,
            vec!["claude".to_string(), "--flag".to_string()]
        );
        assert_eq!(config.claude("queen_a").unwrap().auth, "subscription");
    }

    #[test]
    fn correspondents_exclude_self_and_claude_from_hive() {
        struct FakeDirectory(Vec<Contact>);
        impl QueenDirectory for FakeDirectory {
            fn list(&self) -> Vec<Contact> {
                self.0.clone()
            }
            fn name_of(&self, queen_id: &str) -> String {
                queen_id.to_string()
            }
        }
        let directory = FakeDirectory(vec![
            Contact {
                id: "queen_growth".into(),
                name: "Growth".into(),
                title: "growth queen".into(),
            },
            Contact {
                id: "claude_helper".into(),
                name: "Claude".into(),
                title: "".into(),
            },
            Contact {
                id: "queen_sales".into(),
                name: "".into(),
                title: "sales".into(),
            },
        ]);
        let config = queen_mail_config(&json!({
            "queen_mail": {
                "enabled": true,
                "claude_code": {"claude_helper": {"name": "Claude"}}
            }
        }));
        let contacts = config.correspondents(Some("queen_growth"), &directory);
        assert_eq!(
            contacts,
            vec![
                Contact {
                    id: "queen_sales".into(),
                    name: "queen_sales".into(),
                    title: "sales".into()
                },
                Contact {
                    id: "claude_helper".into(),
                    name: "Claude".into(),
                    title: "Claude Code".into()
                }
            ]
        );
        // A queen excluded by `queens` does not appear, but a listed one does.
        let filtered = queen_mail_config(&json!({
            "queen_mail": {"enabled": true, "queens": ["queen_growth"]}
        }));
        assert_eq!(
            filtered.correspondents(None, &directory),
            vec![Contact {
                id: "queen_growth".into(),
                name: "Growth".into(),
                title: "growth queen".into()
            }]
        );
        // Feature off means nobody.
        let off = queen_mail_config(&json!({}));
        assert!(off.correspondents(None, &directory).is_empty());
    }

    #[test]
    fn non_ascii_values_survive_parsing() {
        let config = queen_mail_config(&json!({
            "queen_mail": {
                "enabled": true,
                "claude_code": {
                    "claude_女王": {
                        "name": "女王",
                        "title": "克劳德",
                        "system_prompt": "用中文回答",
                        "env": {"GREETING": "你好"}
                    }
                }
            }
        }));
        let queen = config.claude("claude_女王").unwrap();
        assert_eq!(queen.name, "女王");
        assert_eq!(queen.title, "克劳德");
        assert_eq!(queen.system_prompt.as_deref(), Some("用中文回答"));
        assert_eq!(
            queen.env,
            vec![("GREETING".to_string(), "你好".to_string())]
        );
    }
}
