//! Reflection tools, conclusions and the turn-count trigger.
//!
//! Trace: DATA-08. Parity: `framework/agents/queen/reflection_agent.py`,
//! `framework/config.py::get_memory_reflection_config`; reference
//! `go_hive/go-hive/internal/memory/reflection.go`.
//!
//! The reflection loop itself is model-driven and lives in the runtime. This
//! module owns the parts with observable behaviour: the memory tools the
//! reflection calls (list/read/write/delete through the memory log), the
//! conclusions read back from changed files, and the counter that decides
//! when a short or long reflection runs.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde_json::{Map, Value};

use crate::log::{WriteOptions, retire, write};
use crate::memory::{
    GLOBAL_MEMORY_CATEGORIES, MAX_FILE_SIZE_BYTES, MAX_FILES, format_memory_manifest,
    init_memory_dir, scan_memory_files,
};

pub use hive_conf::memory::{
    MEMORY_REFLECTION_MODELS, MemoryReflectionConfig as ReflectionConfig, memory_reflection_config,
};

/// One named memory scope and its directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeDir {
    pub scope: String,
    pub dir: PathBuf,
}

/// Human-readable scope label (`queen (ada)` for a named queen scope).
///
/// Parity: `reflection_agent.py::_scope_label`.
pub fn scope_label(scope: &str, queen_id: Option<&str>) -> String {
    if scope == "queen"
        && let Some(id) = queen_id
        && !id.is_empty()
    {
        return format!("queen ({id})");
    }
    scope.to_string()
}

/// Resolve and validate a requested memory scope.
///
/// Parity: `reflection_agent.py::_resolve_memory_scope`.
pub fn resolve_memory_scope(
    args: &Map<String, Value>,
    dirs: &[ScopeDir],
) -> Result<String, String> {
    let raw = args.get("scope");
    let scope = match raw {
        None | Some(Value::Null) => {
            if dirs.len() == 1 {
                dirs[0].scope.clone()
            } else {
                "global".to_string()
            }
        }
        Some(value) => {
            let scope = py_string(value).trim().to_lowercase();
            if scope.is_empty() {
                "global".to_string()
            } else {
                scope
            }
        }
    };
    if dirs.iter().any(|entry| entry.scope == scope) {
        return Ok(scope);
    }
    let mut available: Vec<&str> = dirs.iter().map(|entry| entry.scope.as_str()).collect();
    available.sort_unstable();
    Err(format!(
        "Invalid scope '{scope}'. Available scopes: {}.",
        available.join(", ")
    ))
}

fn py_string(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

fn string_arg(args: &Map<String, Value>, key: &str) -> String {
    match args.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(value) => py_string(value),
    }
}

fn dir_for_scope<'a>(dirs: &'a [ScopeDir], scope: &str) -> Option<&'a Path> {
    dirs.iter()
        .find(|entry| entry.scope == scope)
        .map(|entry| entry.dir.as_path())
}

/// Format a manifest grouped by scope.
///
/// Parity: `reflection_agent.py::_format_multi_scope_manifest`.
pub fn format_multi_scope_manifest(dirs: &[ScopeDir], queen_id: Option<&str>) -> String {
    let blocks = dirs
        .iter()
        .map(|entry| {
            let files = scan_memory_files(&entry.dir);
            let body = if files.is_empty() {
                "(no memory files yet)".to_string()
            } else {
                format_memory_manifest(&files)
            };
            format!(
                "## Scope: {}\n\n{body}",
                scope_label(&entry.scope, queen_id)
            )
        })
        .collect::<Vec<_>>();
    blocks.join("\n\n")
}

fn py_repr(text: &str) -> String {
    let mut out = String::from("'");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 || ch == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out.push('\'');
    out
}

/// Resolve `filename` inside `memory_dir`, refusing path components.
///
/// Parity: `reflection_agent.py::_safe_memory_path`.
pub fn safe_memory_path(filename: &str, memory_dir: &Path) -> Result<PathBuf, String> {
    if filename.is_empty() || filename.trim() != filename {
        return Err(format!("Invalid filename: {}", py_repr(filename)));
    }
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(format!(
            "Invalid filename: path components not allowed: {}",
            py_repr(filename)
        ));
    }
    let root = match fs::canonicalize(memory_dir) {
        Ok(root) => root,
        Err(_) => {
            let _ = init_memory_dir(memory_dir);
            fs::canonicalize(memory_dir).unwrap_or_else(|_| memory_dir.to_path_buf())
        }
    };
    let candidate = root.join(filename);
    let resolved = fs::canonicalize(&candidate).unwrap_or(candidate);
    if !resolved.starts_with(&root) {
        return Err(format!(
            "Path escapes memory directory: {}",
            py_repr(filename)
        ));
    }
    Ok(resolved)
}

fn count_markdown_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
                && entry.file_name().to_string_lossy().ends_with(".md")
        })
        .count()
}

/// Options carried by a reflection tool call.
#[derive(Clone, Debug, Default)]
pub struct ToolOptions {
    /// Housekeeping pass: a rewrite keeps the day the file was confirmed.
    pub reorganised: bool,
    /// Clock for replayed conversations; `None` is the wall clock.
    pub now: Option<DateTime<Local>>,
}

/// Run one reflection memory tool. Writes and deletions go through the memory
/// log as the reflection's; a file the owner wrote cannot be changed or
/// retired.
///
/// Parity: `reflection_agent.py::_execute_tool`.
pub fn execute_tool(
    name: &str,
    args: &Map<String, Value>,
    dirs: &[ScopeDir],
    queen_id: Option<&str>,
    options: &ToolOptions,
) -> String {
    match name {
        "list_memory_files" => {
            if args.get("scope").is_some_and(|value| !value.is_null()) {
                let scope = match resolve_memory_scope(args, dirs) {
                    Ok(scope) => scope,
                    Err(error) => return format!("ERROR: {error}"),
                };
                let files = match dir_for_scope(dirs, &scope) {
                    Some(dir) => scan_memory_files(dir),
                    None => Vec::new(),
                };
                if files.is_empty() {
                    return format!("(no {scope} memory files yet)");
                }
                format_memory_manifest(&files)
            } else {
                format_multi_scope_manifest(dirs, queen_id)
            }
        }
        "read_memory_file" => {
            let filename = string_arg(args, "filename");
            let scope = match resolve_memory_scope(args, dirs) {
                Ok(scope) => scope,
                Err(error) => return format!("ERROR: {error}"),
            };
            let Some(dir) = dir_for_scope(dirs, &scope) else {
                return format!("ERROR: scope '{scope}' has no directory");
            };
            let path = match safe_memory_path(&filename, dir) {
                Ok(path) => path,
                Err(error) => return format!("ERROR: {error}"),
            };
            if !path.is_file() {
                return format!("ERROR: File not found in {scope}: {filename}");
            }
            match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) => format!("ERROR: {error}"),
            }
        }
        "write_memory_file" => {
            let filename = string_arg(args, "filename");
            let content = string_arg(args, "content");
            let scope = match resolve_memory_scope(args, dirs) {
                Ok(scope) => scope,
                Err(error) => return format!("ERROR: {error}"),
            };
            let Some(scope_dir) = dir_for_scope(dirs, &scope) else {
                return format!("ERROR: scope '{scope}' has no directory");
            };
            if !filename.ends_with(".md") {
                return "ERROR: Filename must end with .md".to_string();
            }
            let fm = crate::memory::parse_frontmatter(&content);
            let mem_type = fm
                .get("type")
                .map(|kind| kind.trim().to_lowercase())
                .unwrap_or_default();
            if !mem_type.is_empty() && !GLOBAL_MEMORY_CATEGORIES.contains(&mem_type.as_str()) {
                return format!(
                    "ERROR: Invalid memory type '{mem_type}'. Allowed types: {}.",
                    GLOBAL_MEMORY_CATEGORIES.join(", ")
                );
            }
            if content.len() > MAX_FILE_SIZE_BYTES {
                return format!("ERROR: Content exceeds {MAX_FILE_SIZE_BYTES} byte limit.");
            }
            let path = match safe_memory_path(&filename, scope_dir) {
                Ok(path) => path,
                Err(error) => return format!("ERROR: {error}"),
            };
            if !path.exists() && count_markdown_files(scope_dir) >= MAX_FILES {
                return format!(
                    "ERROR: File cap reached in {scope} ({MAX_FILES}). Delete a file first."
                );
            }
            let mut write_options = WriteOptions::new("reflection");
            write_options.reorganised = options.reorganised;
            write_options.now = options.now;
            match write(scope_dir, &filename, &content, &write_options) {
                Ok(_) => format!(
                    "Wrote {scope}:{filename} ({} chars).",
                    content.chars().count()
                ),
                Err(error) => format!("ERROR: {error}"),
            }
        }
        "delete_memory_file" => {
            let filename = string_arg(args, "filename");
            let scope = match resolve_memory_scope(args, dirs) {
                Ok(scope) => scope,
                Err(error) => return format!("ERROR: {error}"),
            };
            let Some(scope_dir) = dir_for_scope(dirs, &scope) else {
                return format!("ERROR: scope '{scope}' has no directory");
            };
            let path = match safe_memory_path(&filename, scope_dir) {
                Ok(path) => path,
                Err(error) => return format!("ERROR: {error}"),
            };
            if !path.is_file() {
                return format!("ERROR: File not found in {scope}: {filename}");
            }
            match retire(
                scope_dir,
                &filename,
                "reflection",
                &string_arg(args, "reason"),
                options.now,
            ) {
                Ok(()) => format!("Deleted {scope}:{filename}."),
                Err(error) => format!("ERROR: {error}"),
            }
        }
        other => format!("ERROR: Unknown tool: {other}"),
    }
}

/// One reflection pass's outcome.
#[derive(Clone, Debug, Default)]
pub struct LoopResult {
    pub success: bool,
    pub changed_files: Vec<String>,
    pub last_text: String,
}

/// One durable learning a reflection persisted into a memory file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReflectionConclusion {
    pub scope: String,
    pub filename: String,
    pub text: String,
}

/// How many changed files the soul sediment considers per pass.
pub const MAX_REFLECTION_CONCLUSIONS: usize = 3;
/// Alias kept for parity with the Go port's constant name.
#[allow(non_upper_case_globals)]
pub const MaxReflectionConclusions: usize = MAX_REFLECTION_CONCLUSIONS;

fn memory_conclusion_text(content: &str) -> String {
    if let Some(description) = crate::memory::parse_frontmatter(content).get("description") {
        let description = description.trim();
        if !description.is_empty() {
            return description.to_string();
        }
    }
    let re = regex::Regex::new(r"(?s)^---\s*\n.*?\n---\s*\n?").expect("valid frontmatter regex");
    let body = re.replace(content, "");
    for line in body.split('\n') {
        let line = line.trim().trim_start_matches(&['>', '-', '*'][..]).trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        return line.to_string();
    }
    String::new()
}

/// Read back the memory files a successful reflection changed and return their
/// one-line conclusions: the frontmatter description, or the first body line.
///
/// Parity-exempt: the upstream reflection only writes memory; this read-back
/// is the port's seam for sedimenting a pass into the queen's soul.
pub fn conclusions_from_reflection(
    result: &LoopResult,
    dirs: &[ScopeDir],
) -> Vec<ReflectionConclusion> {
    if !result.success || result.changed_files.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for changed in &result.changed_files {
        if out.len() >= MAX_REFLECTION_CONCLUSIONS {
            break;
        }
        let Some((scope, filename)) = changed.split_once(':') else {
            continue;
        };
        if filename.is_empty() {
            continue;
        }
        let Some(dir) = dir_for_scope(dirs, scope) else {
            continue;
        };
        let Ok(path) = safe_memory_path(filename, dir) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let text = memory_conclusion_text(&content);
        if text.is_empty() {
            continue;
        }
        let key = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !seen.insert(key) {
            continue;
        }
        out.push(ReflectionConclusion {
            scope: scope.to_string(),
            filename: filename.to_string(),
            text,
        });
    }
    out
}

/// Alias kept for parity with the Go port's name.
#[allow(non_snake_case)]
pub fn ConclusionsFromReflection(
    result: &LoopResult,
    dirs: &[ScopeDir],
) -> Vec<ReflectionConclusion> {
    conclusions_from_reflection(result, dirs)
}

/// Which reflection passes a trigger asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReflectionPass {
    pub short: bool,
    pub long: bool,
}

/// The turn counter behind `subscribe_reflection_triggers`.
///
/// A queen turn (`park_reason` `turn_done` or `ask_user`) every
/// `every_turns` triggers a short reflection; every `long_every` reflections
/// also runs the long housekeeping pass. Compaction triggers a long pass.
/// While a pass is running, further triggers are skipped.
#[derive(Clone, Debug, Default)]
pub struct ReflectionTrigger {
    turns: i64,
    reflections: i64,
    running: bool,
}

impl ReflectionTrigger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn turns(&self) -> i64 {
        self.turns
    }

    pub fn reflections(&self) -> i64 {
        self.reflections
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Mark the running pass finished, so the next trigger may start.
    pub fn finish(&mut self) {
        self.running = false;
    }

    /// Observe one queen turn event.
    ///
    /// Parity: `reflection_agent.py::_on_turn_done`.
    pub fn on_turn_done(
        &mut self,
        config: &ReflectionConfig,
        stream_id: &str,
        park_reason: &str,
    ) -> Option<ReflectionPass> {
        if stream_id != "queen" || !matches!(park_reason, "turn_done" | "ask_user") {
            return None;
        }
        self.turns += 1;
        let every_turns = config.every_turns.max(1);
        if self.turns % every_turns != 0 {
            return None;
        }
        if self.running {
            return None;
        }
        self.reflections += 1;
        let long_every = config.long_every.max(1);
        let is_long = self.reflections % long_every == 0;
        self.running = true;
        Some(ReflectionPass {
            short: true,
            long: is_long,
        })
    }

    /// Observe a compaction event: a long reflection runs.
    ///
    /// Parity: `reflection_agent.py::_on_compaction`.
    pub fn on_compaction(&mut self, stream_id: &str) -> Option<ReflectionPass> {
        if stream_id != "queen" || self.running {
            return None;
        }
        self.running = true;
        Some(ReflectionPass {
            short: false,
            long: true,
        })
    }
}

/// The `memory_reflection` section with defaults for missing/invalid values.
pub fn reflection_config(home: &hive_home::Home) -> ReflectionConfig {
    memory_reflection_config(home)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::parse_frontmatter;
    use serde_json::json;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn global_dirs(root: &Path) -> Vec<ScopeDir> {
        vec![ScopeDir {
            scope: "global".into(),
            dir: root.join("global"),
        }]
    }

    fn two_dirs(root: &Path) -> Vec<ScopeDir> {
        vec![
            ScopeDir {
                scope: "global".into(),
                dir: root.join("global"),
            },
            ScopeDir {
                scope: "queen".into(),
                dir: root.join("queen"),
            },
        ]
    }

    #[test]
    fn scope_resolution_matches_the_single_and_multi_scope_rules() {
        let dirs = two_dirs(Path::new("/store"));
        assert_eq!(
            resolve_memory_scope(&args(json!({})), &dirs).unwrap(),
            "global"
        );
        assert_eq!(
            resolve_memory_scope(&args(json!({"scope": " QUEEN "})), &dirs).unwrap(),
            "queen"
        );
        assert_eq!(
            resolve_memory_scope(&args(json!({"scope": "  "})), &dirs).unwrap(),
            "global"
        );
        let error = resolve_memory_scope(&args(json!({"scope": "colony"})), &dirs).unwrap_err();
        assert_eq!(
            error,
            "Invalid scope 'colony'. Available scopes: global, queen."
        );

        let one = vec![ScopeDir {
            scope: "queen".into(),
            dir: PathBuf::from("/store/queen"),
        }];
        assert_eq!(
            resolve_memory_scope(&args(json!({})), &one).unwrap(),
            "queen"
        );
    }

    #[test]
    fn safe_memory_path_refuses_components_and_escape() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("global");
        fs::create_dir_all(&root).unwrap();
        assert_eq!(
            safe_memory_path("tea.md", &root).unwrap(),
            fs::canonicalize(&root).unwrap().join("tea.md")
        );
        for bad in [
            "",
            " tea.md",
            "tea.md ",
            "sub/tea.md",
            "sub\\tea.md",
            "..",
            "a..b",
        ] {
            assert!(safe_memory_path(bad, &root).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn tools_write_read_list_and_delete_through_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = global_dirs(dir.path());
        let options = ToolOptions::default();

        let write_args = args(json!({
            "filename": "tea.md",
            "content": "---\nname: Tea\ndescription: What Ava drinks\ntype: preference\n---\n\nAva drinks oolong.\n"
        }));
        let result = execute_tool("write_memory_file", &write_args, &dirs, None, &options);
        assert_eq!(result, "Wrote global:tea.md (84 chars).");
        let written = fs::read_to_string(dir.path().join("global").join("tea.md")).unwrap();
        let fm = parse_frontmatter(&written);
        assert_eq!(fm.get("author").map(String::as_str), Some("reflection"));

        let read = execute_tool(
            "read_memory_file",
            &args(json!({"filename": "tea.md"})),
            &dirs,
            None,
            &options,
        );
        assert!(read.contains("Ava drinks oolong."));
        assert!(read.contains("author: reflection"));

        let list = execute_tool(
            "list_memory_files",
            &args(json!({"scope": "global"})),
            &dirs,
            None,
            &options,
        );
        assert_eq!(list, "[preference] tea.md: What Ava drinks");
        let multi = execute_tool("list_memory_files", &args(json!({})), &dirs, None, &options);
        assert!(multi.starts_with("## Scope: global\n\n[preference] tea.md"));

        let delete = execute_tool(
            "delete_memory_file",
            &args(json!({"filename": "tea.md", "reason": "stale"})),
            &dirs,
            None,
            &options,
        );
        assert_eq!(delete, "Deleted global:tea.md.");
        assert!(!dir.path().join("global").join("tea.md").exists());
        assert_eq!(crate::log::retired(&dir.path().join("global")).len(), 1);
        assert_eq!(
            execute_tool(
                "list_memory_files",
                &args(json!({"scope": "global"})),
                &dirs,
                None,
                &options
            ),
            "(no global memory files yet)"
        );
    }

    #[test]
    fn tools_refuse_invalid_types_missing_files_and_owner_files() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = global_dirs(dir.path());
        let options = ToolOptions::default();

        let bad_type = execute_tool(
            "write_memory_file",
            &args(json!({
                "filename": "tea.md",
                "content": "---\ntype: someday\n---\nbody\n"
            })),
            &dirs,
            None,
            &options,
        );
        assert_eq!(
            bad_type,
            "ERROR: Invalid memory type 'someday'. Allowed types: profile, preference, environment, feedback."
        );
        assert_eq!(
            execute_tool(
                "write_memory_file",
                &args(json!({"filename": "tea.txt", "content": "x"})),
                &dirs,
                None,
                &options
            ),
            "ERROR: Filename must end with .md"
        );
        assert_eq!(
            execute_tool(
                "read_memory_file",
                &args(json!({"filename": "ghost.md"})),
                &dirs,
                None,
                &options
            ),
            "ERROR: File not found in global: ghost.md"
        );

        // The owner's file is protected even from the reflection.
        let owner_options = WriteOptions::new("owner");
        write(
            &dir.path().join("global"),
            "mine.md",
            "---\nname: Mine\n---\nbody\n",
            &owner_options,
        )
        .unwrap();
        let refused = execute_tool(
            "write_memory_file",
            &args(json!({"filename": "mine.md", "content": "---\nname: Mine\n---\nnew\n"})),
            &dirs,
            None,
            &options,
        );
        assert!(refused.starts_with("ERROR: mine.md was written by the owner"));
        assert!(
            execute_tool(
                "delete_memory_file",
                &args(json!({"filename": "mine.md"})),
                &dirs,
                None,
                &options
            )
            .starts_with("ERROR: mine.md was written by the owner")
        );
    }

    #[test]
    fn tool_char_count_is_in_characters_not_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = global_dirs(dir.path());
        let content = "---\nname: 迁移\n---\n数据库迁移\n";
        let result = execute_tool(
            "write_memory_file",
            &args(json!({"filename": "cjk.md", "content": content})),
            &dirs,
            None,
            &ToolOptions::default(),
        );
        assert_eq!(
            result,
            format!("Wrote global:cjk.md ({} chars).", content.chars().count())
        );
    }

    #[test]
    fn conclusions_prefer_descriptions_cap_and_dedupe() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global");
        fs::create_dir_all(&global).unwrap();
        fs::write(
            global.join("a.md"),
            "---\ndescription: Ava drinks tea\n---\nbody\n",
        )
        .unwrap();
        fs::write(
            global.join("b.md"),
            "---\nname: B\n---\n> The first body line\n",
        )
        .unwrap();
        fs::write(
            global.join("c.md"),
            "---\ndescription: Ava drinks tea\n---\nduplicate\n",
        )
        .unwrap();
        fs::write(global.join("d.md"), "---\ndescription: Fourth\n---\nbody\n").unwrap();
        let result = LoopResult {
            success: true,
            changed_files: vec![
                "global:a.md".into(),
                "global:b.md".into(),
                "global:c.md".into(),
                "global:d.md".into(),
                "global:missing.md".into(),
            ],
            last_text: String::new(),
        };
        let conclusions = conclusions_from_reflection(&result, &global_dirs(dir.path()));
        assert_eq!(
            conclusions
                .iter()
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Ava drinks tea", "The first body line", "Fourth"]
        );
        assert_eq!(
            ConclusionsFromReflection(&result, &global_dirs(dir.path())).len(),
            3
        );
        let failed = LoopResult {
            success: false,
            ..result
        };
        assert!(conclusions_from_reflection(&failed, &global_dirs(dir.path())).is_empty());
    }

    #[test]
    fn trigger_counts_turns_and_runs_a_long_pass_every_n_reflections() {
        let config = ReflectionConfig {
            every_turns: 3,
            long_every: 2,
            model: "worker".into(),
        };
        let mut trigger = ReflectionTrigger::new();
        assert_eq!(trigger.on_turn_done(&config, "colony", "turn_done"), None);
        assert_eq!(trigger.on_turn_done(&config, "queen", "idle"), None);
        assert_eq!(trigger.on_turn_done(&config, "queen", "turn_done"), None);
        assert_eq!(trigger.on_turn_done(&config, "queen", "ask_user"), None);
        let pass = trigger.on_turn_done(&config, "queen", "turn_done").unwrap();
        assert_eq!(
            pass,
            ReflectionPass {
                short: true,
                long: false
            }
        );
        assert_eq!((trigger.turns(), trigger.reflections()), (3, 1));
        assert!(trigger.is_running());
        // A running pass suppresses further triggers; its turn still counts.
        assert_eq!(trigger.on_compaction("queen"), None);
        assert_eq!(trigger.on_turn_done(&config, "queen", "turn_done"), None);
        trigger.finish();
        assert_eq!(trigger.on_turn_done(&config, "queen", "turn_done"), None);
        let pass = trigger.on_turn_done(&config, "queen", "turn_done").unwrap();
        assert_eq!(
            pass,
            ReflectionPass {
                short: true,
                long: true
            }
        );
        assert_eq!(trigger.reflections(), 2);
    }

    #[test]
    fn compaction_triggers_a_long_pass_unless_running() {
        let mut trigger = ReflectionTrigger::new();
        assert_eq!(
            trigger.on_compaction("queen"),
            Some(ReflectionPass {
                short: false,
                long: true
            })
        );
        assert_eq!(trigger.on_compaction("queen"), None);
        assert_eq!(trigger.on_compaction("colony"), None);
        trigger.finish();
        assert_eq!(
            trigger.on_compaction("queen").map(|pass| pass.long),
            Some(true)
        );
    }

    #[test]
    fn reflection_config_comes_from_the_configuration_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = hive_home::Home::new(dir.path().join("home"));
        fs::create_dir_all(&home.root).unwrap();
        fs::write(
            home.configuration_file(),
            r#"{"memory_reflection": {"every_turns": 3, "long_every": 2, "model": "main"}}"#,
        )
        .unwrap();
        assert_eq!(
            reflection_config(&home),
            ReflectionConfig {
                every_turns: 3,
                long_every: 2,
                model: "main".into()
            }
        );
        fs::write(
            home.configuration_file(),
            r#"{"memory_reflection": {"every_turns": 0, "long_every": true, "model": "nope"}}"#,
        )
        .unwrap();
        assert_eq!(reflection_config(&home), ReflectionConfig::default());
    }
}
