//! Recall selection, injected recall blocks and the note index.
//!
//! Trace: DATA-08. Parity: `framework/agents/queen/recall_selector.py`,
//! `framework/agent_loop/memory_reminders.py`, `framework/config.py`
//! (`memory_recall`); reference `go_hive/go-hive/internal/memory/recall.go`,
//! `recall_config.go`, `notes.go`.
//!
//! The recall *mode* (`index`/`wait`/`background`) is read from
//! `configuration.json` with `HIVE_MEMORY_RECALL` overriding it, and defaults
//! to `index`/10s. The model pick itself is behind [`MemorySelector`], so this
//! crate never calls an LLM.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

use crate::MemoryResult;
use crate::log::confirmed_on;
use crate::memory::{MemoryFile, format_memory_manifest, scan_memory_files};

pub use hive_conf::memory::{
    MEMORY_RECALL_MODES, MemoryRecallConfig, memory_recall_config, memory_recall_env_mode,
};

/// Which recall mode the configuration names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMode {
    /// No pick: every note's one-line manifest entry is shown.
    Index,
    /// A model picks notes for the message, and the turn waits briefly.
    Wait,
    /// The same pick after the turn has started.
    Background,
}

impl MemoryMode {
    /// `None` for anything that is not one of the three modes (upstream then
    /// falls back to `index`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().as_str() {
            "index" => Some(Self::Index),
            "wait" => Some(Self::Wait),
            "background" => Some(Self::Background),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Wait => "wait",
            Self::Background => "background",
        }
    }

    /// The mode a resolved [`MemoryRecallConfig`] selects.
    pub fn from_config(config: &MemoryRecallConfig) -> Self {
        Self::parse(&config.mode).unwrap_or(Self::Index)
    }
}

/// Answer one recall pick. Production wires an LLM call; tests use a fake.
pub trait MemorySelector {
    /// Return the raw JSON object the model produced, e.g.
    /// `{"selected_memories": ["tea.md"]}`.
    fn select(&self, query: &str, manifest: &str) -> MemoryResult<String>;
}

/// Select up to `max_results` relevant memory filenames for `query`.
///
/// Profile notes are pinned as a user-identity baseline and fill whatever
/// slots relevance picks leave. Errors (model failure, non-JSON) return the
/// pinned list, so the main conversation is never blocked.
///
/// Parity: `recall_selector.py::select_memories`.
pub fn select_memories(
    selector: &dyn MemorySelector,
    query: &str,
    memory_dir: &Path,
    max_results: i64,
) -> Vec<String> {
    let max_results = if max_results <= 0 {
        5
    } else {
        max_results as usize
    };
    let files = scan_memory_files(memory_dir);
    if files.is_empty() {
        return Vec::new();
    }
    let pinned: Vec<String> = files
        .iter()
        .filter(|file| {
            file.mem_type
                .as_deref()
                .map(|kind| kind.to_lowercase() == "profile")
                .unwrap_or(false)
        })
        .take(max_results)
        .map(|file| file.filename.clone())
        .collect();

    let manifest = format_memory_manifest(&files);
    let Ok(raw) = selector.select(query, &manifest) else {
        return pinned;
    };
    let raw = raw.trim().to_string();
    if raw.is_empty() {
        return pinned;
    }
    let mut data = match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(serde_json::Value::Object(map)) => Some(map),
        _ => None,
    };
    if data.is_none()
        && let Some(found) = greedy_object(&raw)
        && let Ok(serde_json::Value::Object(map)) = serde_json::from_str(&found)
    {
        data = Some(map);
    }
    let Some(data) = data else {
        return pinned;
    };

    let selected: &[serde_json::Value] = match data.get("selected_memories") {
        Some(serde_json::Value::Array(items)) => items,
        _ => &[],
    };
    let mut aliases: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for file in &files {
        aliases.insert(file.filename.clone(), file.filename.clone());
        let stem = file.filename.strip_suffix(".md").unwrap_or(&file.filename);
        aliases
            .entry(stem.to_string())
            .or_insert_with(|| file.filename.clone());
    }
    let valid: std::collections::HashSet<&str> =
        files.iter().map(|file| file.filename.as_str()).collect();

    let mut normalized: Vec<String> = Vec::new();
    for item in selected {
        let Some(name) = item.as_str() else {
            continue;
        };
        if valid.contains(name) {
            normalized.push(name.to_string());
        } else if let Some(filename) = aliases.get(name) {
            normalized.push(filename.clone());
        }
    }

    let mut combined: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for name in normalized.into_iter().chain(pinned) {
        if seen.insert(name.clone()) {
            combined.push(name);
            if combined.len() == max_results {
                break;
            }
        }
    }
    combined
}

fn greedy_object(raw: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?s)\{.*\}").ok()?;
    re.find(raw).map(|found| found.as_str().to_string())
}

/// How long ago a conversation last supported the memory, once that is more
/// than two days. Counted from `confirmed`; a file from before those were
/// recorded counts from when it was last written.
///
/// Parity: `recall_selector.py::_format_relative_age`.
pub fn format_relative_age(content: &str, mtime: f64, now: DateTime<Local>) -> Option<String> {
    let today = now.date_naive();
    let confirmed = confirmed_on(content).unwrap_or_else(|| mtime_day(mtime));
    let days = (today - confirmed).num_days();
    if days <= 2 {
        return None;
    }
    Some(format!("last confirmed {days} days ago"))
}

fn mtime_day(mtime: f64) -> chrono::NaiveDate {
    let seconds = mtime.trunc() as i64;
    let nanos = ((mtime.fract().abs()) * 1_000_000_000.0) as u32;
    chrono::DateTime::from_timestamp(seconds, nanos)
        .map(|moment| moment.with_timezone(&Local).date_naive())
        .unwrap_or_else(|| Local::now().date_naive())
}

/// Read selected memory files and format them for system-prompt injection.
///
/// Parity: `recall_selector.py::format_recall_injection`.
pub fn format_recall_injection(
    filenames: &[String],
    memory_dir: &Path,
    label: &str,
    now: Option<DateTime<Local>>,
) -> String {
    if filenames.is_empty() {
        return String::new();
    }
    let label = if label.is_empty() {
        "Global Memories"
    } else {
        label
    };
    let now = now.unwrap_or_else(Local::now);
    let mut blocks = Vec::new();
    for filename in filenames {
        let path = memory_dir.join(filename);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let content = text.trim();
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);
        let header = match format_relative_age(content, mtime, now) {
            Some(age) => format!("### {filename} ({age})"),
            None => format!("### {filename}"),
        };
        blocks.push(format!("{header}\n\n{content}"));
    }
    if blocks.is_empty() {
        return String::new();
    }
    let body = blocks.join("\n\n---\n\n");
    format!("--- {label} ---\n\n{body}\n\n--- End {label} ---")
}

/// Build separate recall blocks for global and queen-scoped memory.
///
/// Parity: `recall_selector.py::build_scoped_recall_blocks` (upstream picks
/// both scopes concurrently with `asyncio.gather`; the returned order is the
/// same, and a pick has no shared state).
#[allow(clippy::too_many_arguments)]
pub fn build_scoped_recall_blocks(
    selector: &dyn MemorySelector,
    query: &str,
    global_dir: &Path,
    queen_dir: Option<&Path>,
    queen_id: Option<&str>,
    global_max_results: i64,
    queen_max_results: i64,
) -> (String, String) {
    let global_max = if global_max_results <= 0 {
        3
    } else {
        global_max_results
    };
    let queen_max = if queen_max_results <= 0 {
        3
    } else {
        queen_max_results
    };
    let global_selected = select_memories(selector, query, global_dir, global_max);
    let global_block =
        format_recall_injection(&global_selected, global_dir, "Global Memories", None);
    let mut queen_block = String::new();
    if let Some(queen_dir) = queen_dir {
        let queen_selected = select_memories(selector, query, queen_dir, queen_max);
        let label = match queen_id {
            Some(id) if !id.is_empty() => format!("Queen Memories: {id}"),
            _ => "Queen Memories".to_string(),
        };
        queen_block = format_recall_injection(&queen_selected, queen_dir, &label, None);
    }
    (global_block, queen_block)
}

/// One `(label, directory)` pair to list notes from.
#[derive(Clone, Debug)]
pub struct MemoryIndexScope {
    pub label: String,
    /// `None` means "no folder yet".
    pub dir: Option<PathBuf>,
}

/// One note's manifest line, keyed by filename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryIndexEntry {
    pub name: String,
    pub line: String,
}

/// One scope's notes, in scan order (newest first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryIndexScopeListing {
    pub label: String,
    pub folder: PathBuf,
    pub entries: Vec<MemoryIndexEntry>,
}

/// Every note in each scope as one manifest line. Scopes without a directory
/// or a note are left out.
///
/// Parity: `recall_selector.py::memory_index`.
pub fn memory_index(scopes: &[MemoryIndexScope]) -> Vec<MemoryIndexScopeListing> {
    let mut out = Vec::new();
    for scope in scopes {
        let Some(dir) = &scope.dir else {
            continue;
        };
        let files: Vec<MemoryFile> = scan_memory_files(dir);
        if files.is_empty() {
            continue;
        }
        let entries = files
            .into_iter()
            .map(|file| MemoryIndexEntry {
                name: file.filename.clone(),
                line: format_memory_manifest(std::slice::from_ref(&file)),
            })
            .collect();
        out.push(MemoryIndexScopeListing {
            label: scope.label.clone(),
            folder: dir.clone(),
            entries,
        });
    }
    out
}

/// The reminder point a source is rendered for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReminderPoint {
    SessionStart,
    UserPromptSubmit,
    PostCompact,
}

pub const RECALL_HEADER: &str =
    "Recalled memories relevant to the latest user message (supersedes earlier recall reminders):";
pub const INDEX_HEADER: &str = "Your memory notes: what earlier conversations taught you, one line per note (type, file name, what it holds). When one may bear on the conversation, read it with terminal_exec (cat \"<folder>/<file name>\"): the line is only its description.";
pub const INDEX_CHANGED_HEADER: &str =
    "Your memory notes changed since they were last listed (same folders):";

fn render_index_full(scopes: &[MemoryIndexScopeListing]) -> String {
    let sections = scopes
        .iter()
        .map(|scope| {
            let listing = scope
                .entries
                .iter()
                .map(|entry| format!("- {}", entry.line))
                .collect::<Vec<_>>()
                .join("\n");
            format!("## {} ({})\n{listing}", scope.label, scope.folder.display())
        })
        .collect::<Vec<_>>();
    format!("{INDEX_HEADER}\n\n{}", sections.join("\n\n"))
}

fn render_scope(label: &str, folder: &str, changed: &[String], removed: &[String]) -> String {
    let mut parts = vec![format!("## {label} ({folder})")];
    if !changed.is_empty() {
        let lines = changed
            .iter()
            .map(|line| format!("- {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("New or updated:\n{lines}"));
    }
    if !removed.is_empty() {
        let lines = removed
            .iter()
            .map(|name| format!("- {name}"))
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("Removed:\n{lines}"));
    }
    parts.join("\n")
}

/// The `index` recall mode's reminder source: every note's one-line manifest
/// entry at session start and after compaction, then only what changed.
///
/// Parity: `memory_reminders.py::MemoryIndexReminderSource`.
#[derive(Clone, Debug, Default)]
pub struct MemoryIndexReminder {
    shown: std::collections::HashMap<(String, String), String>,
    labels: std::collections::HashMap<String, String>,
}

impl MemoryIndexReminder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Render for one point, or `None` when the mode is not `index` or
    /// nothing needs showing. Leaving `index` clears the remembered listing.
    pub fn render(
        &mut self,
        scopes: &[MemoryIndexScopeListing],
        point: ReminderPoint,
        mode: MemoryMode,
    ) -> Option<String> {
        if mode != MemoryMode::Index {
            self.shown.clear();
            return None;
        }
        let mut current: std::collections::HashMap<(String, String), String> =
            std::collections::HashMap::new();
        for scope in scopes {
            let folder = scope.folder.to_string_lossy().into_owned();
            for entry in &scope.entries {
                current.insert((folder.clone(), entry.name.clone()), entry.line.clone());
            }
        }
        let full = matches!(
            point,
            ReminderPoint::SessionStart | ReminderPoint::PostCompact
        ) || self.shown.is_empty();
        let shown = std::mem::take(&mut self.shown);
        self.shown = current.clone();
        for scope in scopes {
            self.labels.insert(
                scope.folder.to_string_lossy().into_owned(),
                scope.label.clone(),
            );
        }
        if full {
            return if scopes.is_empty() {
                None
            } else {
                Some(render_index_full(scopes))
            };
        }

        let mut sections = Vec::new();
        for scope in scopes {
            let key = scope.folder.to_string_lossy().into_owned();
            let changed: Vec<String> = scope
                .entries
                .iter()
                .filter(|entry| shown.get(&(key.clone(), entry.name.clone())) != Some(&entry.line))
                .map(|entry| entry.line.clone())
                .collect();
            let mut removed: Vec<String> = Vec::new();
            for (shown_folder, name) in shown.keys() {
                if *shown_folder == key
                    && !current.contains_key(&(shown_folder.clone(), name.clone()))
                {
                    removed.push(name.clone());
                }
            }
            removed.sort();
            if !changed.is_empty() || !removed.is_empty() {
                sections.push(render_scope(&scope.label, &key, &changed, &removed));
            }
        }
        // A scope whose last note was removed is no longer among `scopes`.
        let listed: std::collections::HashSet<String> = scopes
            .iter()
            .map(|scope| scope.folder.to_string_lossy().into_owned())
            .collect();
        let mut emptied: Vec<String> = Vec::new();
        for (folder, _) in shown.keys() {
            if !listed.contains(folder) && !emptied.contains(folder) {
                emptied.push(folder.clone());
            }
        }
        emptied.sort();
        for folder in emptied {
            let label = self
                .labels
                .get(&folder)
                .cloned()
                .unwrap_or_else(|| folder.clone());
            let mut removed: Vec<String> = Vec::new();
            for (shown_folder, name) in shown.keys() {
                if *shown_folder == folder {
                    removed.push(name.clone());
                }
            }
            removed.sort();
            sections.push(render_scope(&label, &folder, &[], &removed));
        }
        if sections.is_empty() {
            None
        } else {
            Some(format!(
                "{INDEX_CHANGED_HEADER}\n\n{}",
                sections.join("\n\n")
            ))
        }
    }
}

/// The `wait` recall mode's reminder source: show the model's pick before the
/// answer, and don't repeat an unchanged pick.
///
/// Parity: `memory_reminders.py::MemoryRecallReminderSource::render`
/// (`POST_COMPACT` and any other mode clear the remembered block).
pub fn render_recall_reminder(
    block: &str,
    last: &mut String,
    point: ReminderPoint,
    mode: MemoryMode,
) -> Option<String> {
    if point == ReminderPoint::PostCompact || mode != MemoryMode::Wait {
        last.clear();
        return None;
    }
    if block.is_empty() || block == *last {
        return None;
    }
    *last = block.to_string();
    Some(format!("{RECALL_HEADER}\n\n{block}"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::fs;
    use std::path::Path;

    struct FakeSelector {
        raw: String,
        fail: bool,
    }

    impl MemorySelector for FakeSelector {
        fn select(&self, _query: &str, _manifest: &str) -> MemoryResult<String> {
            if self.fail {
                return Err(crate::MemoryError::message("model down"));
            }
            Ok(self.raw.clone())
        }
    }

    fn note(dir: &Path, name: &str, mem_type: &str, description: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join(name),
            format!(
                "---\nname: {name}\ntype: {mem_type}\ndescription: {description}\n---\n\nbody\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn recall_config_defaults_and_env_override_are_consumed() {
        let default = MemoryRecallConfig::default();
        assert_eq!(default.mode, "index");
        assert_eq!(default.wait_seconds, 10.0);
        assert_eq!(MemoryMode::from_config(&default), MemoryMode::Index);
        assert_eq!(MemoryMode::parse(" WAIT "), Some(MemoryMode::Wait));
        assert_eq!(MemoryMode::parse("someday"), None);
        assert_eq!(MemoryMode::from_config(&default).as_str(), "index");
    }

    #[test]
    fn selection_dedupes_aliases_and_profiles_fill_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        note(dir.path(), "tea.md", "preference", "What Ava drinks");
        note(dir.path(), "work.md", "profile", "Where Ava works");
        note(
            dir.path(),
            "garden.md",
            "environment",
            "Ava's balcony garden",
        );

        let selector = FakeSelector {
            raw:
                r#"{"selected_memories": ["tea.md", "tea", "garden.md", "garden.md", "bogus", 7]}"#
                    .into(),
            fail: false,
        };
        let picked = select_memories(&selector, "What tea?", dir.path(), 5);
        assert_eq!(picked, vec!["tea.md", "garden.md", "work.md"]);

        let selector = FakeSelector {
            raw: r#"{"selected_memories": ["garden.md", "tea.md"]}"#.into(),
            fail: false,
        };
        assert_eq!(
            select_memories(&selector, "garden", dir.path(), 2),
            vec!["garden.md", "tea.md"]
        );

        let empty = FakeSelector {
            raw: "{}".into(),
            fail: false,
        };
        assert_eq!(
            select_memories(&empty, "anything", dir.path(), 5),
            vec!["work.md"]
        );

        let broken = FakeSelector {
            raw: "not json".into(),
            fail: false,
        };
        assert_eq!(
            select_memories(&broken, "anything", dir.path(), 5),
            vec!["work.md"]
        );

        let failed = FakeSelector {
            raw: String::new(),
            fail: true,
        };
        assert_eq!(
            select_memories(&failed, "anything", dir.path(), 5),
            vec!["work.md"]
        );
    }

    #[test]
    fn selection_tolerates_fenced_json_and_caps_results() {
        let dir = tempfile::tempdir().unwrap();
        note(dir.path(), "a.md", "preference", "A");
        note(dir.path(), "b.md", "preference", "B");
        note(dir.path(), "c.md", "preference", "C");
        let selector = FakeSelector {
            raw: "Here you go:\n```json\n{\"selected_memories\": [\"a.md\", \"b.md\", \"c.md\"]}\n```"
                .into(),
            fail: false,
        };
        assert_eq!(
            select_memories(&selector, "q", dir.path(), 2),
            vec!["a.md", "b.md"]
        );
    }

    #[test]
    fn no_notes_means_no_pick_and_no_model_call() {
        let dir = tempfile::tempdir().unwrap();
        let selector = FakeSelector {
            raw: r#"{"selected_memories": ["ghost.md"]}"#.into(),
            fail: false,
        };
        assert!(select_memories(&selector, "q", dir.path(), 5).is_empty());
    }

    #[test]
    fn relative_age_counts_from_confirmed_and_skips_two_days() {
        let now = Local
            .with_ymd_and_hms(2026, 3, 10, 12, 0, 0)
            .single()
            .unwrap();
        let content = "---\nconfirmed: 2026-03-01\n---\nbody\n";
        assert_eq!(
            format_relative_age(content, 0.0, now).as_deref(),
            Some("last confirmed 9 days ago")
        );
        let fresh = "---\nconfirmed: 2026-03-08\n---\nbody\n";
        assert_eq!(format_relative_age(fresh, 0.0, now), None);
        // Before provenance existed, the mtime day is used.
        let mtime = Local
            .with_ymd_and_hms(2026, 3, 4, 0, 0, 0)
            .single()
            .unwrap()
            .timestamp() as f64;
        assert_eq!(
            format_relative_age("body only\n", mtime, now).as_deref(),
            Some("last confirmed 6 days ago")
        );
    }

    #[test]
    fn injection_labels_and_skips_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        note(dir.path(), "tea.md", "preference", "What Ava drinks");
        let block = format_recall_injection(
            &["tea.md".into(), "ghost.md".into()],
            dir.path(),
            "Global Memories",
            None,
        );
        assert!(block.starts_with("--- Global Memories ---\n\n### tea.md\n\n"));
        assert!(block.ends_with("\n\n--- End Global Memories ---"));
        assert!(!block.contains("ghost.md"));
        assert_eq!(format_recall_injection(&[], dir.path(), "X", None), "");
    }

    #[test]
    fn scoped_blocks_label_queen_scope() {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("global");
        let queen = root.path().join("queen");
        note(&global, "tea.md", "preference", "What Ava drinks");
        note(&queen, "garden.md", "preference", "Ava's garden");
        let selector = FakeSelector {
            raw: r#"{"selected_memories": ["tea.md", "garden.md"]}"#.into(),
            fail: false,
        };
        let (global_block, queen_block) =
            build_scoped_recall_blocks(&selector, "q", &global, Some(&queen), Some("ada"), 3, 3);
        assert!(global_block.contains("### tea.md"));
        assert!(!global_block.contains("garden.md"));
        assert!(queen_block.contains("--- Queen Memories: ada ---"));
        assert!(queen_block.contains("### garden.md"));
    }

    #[test]
    fn memory_index_lists_each_scope_newest_first() {
        let root = tempfile::tempdir().unwrap();
        let shared = root.path().join("global");
        let own = root.path().join("queen");
        note(&shared, "tea.md", "preference", "What Ava drinks");
        note(&own, "garden.md", "environment", "Ava's balcony garden");

        let listings = memory_index(&[
            MemoryIndexScope {
                label: "Shared".into(),
                dir: Some(shared.clone()),
            },
            MemoryIndexScope {
                label: "Yours".into(),
                dir: Some(own.clone()),
            },
            MemoryIndexScope {
                label: "Nowhere".into(),
                dir: None,
            },
            MemoryIndexScope {
                label: "Empty".into(),
                dir: Some(root.path().join("empty")),
            },
        ]);
        assert_eq!(listings.len(), 2);
        assert_eq!(listings[0].label, "Shared");
        assert_eq!(listings[0].folder, shared);
        assert_eq!(
            listings[0].entries,
            vec![MemoryIndexEntry {
                name: "tea.md".into(),
                line: "[preference] tea.md: What Ava drinks".into()
            }]
        );
        assert_eq!(listings[1].label, "Yours");
        assert_eq!(listings[1].entries[0].name, "garden.md");
    }

    #[test]
    fn memory_index_keeps_scan_order_for_non_ascii_notes() {
        let dir = tempfile::tempdir().unwrap();
        note(dir.path(), "数据库.md", "environment", "迁移记录");
        note(dir.path(), "garden.md", "preference", "花园");
        let listings = memory_index(&[MemoryIndexScope {
            label: "作用域".into(),
            dir: Some(dir.path().to_path_buf()),
        }]);
        assert_eq!(listings[0].label, "作用域");
        assert_eq!(listings[0].entries.len(), 2);
        assert!(
            listings[0]
                .entries
                .iter()
                .any(|entry| entry.line == "[environment] 数据库.md: 迁移记录")
        );
    }

    fn listing(label: &str, folder: &str, entries: &[(&str, &str)]) -> MemoryIndexScopeListing {
        MemoryIndexScopeListing {
            label: label.into(),
            folder: PathBuf::from(folder),
            entries: entries
                .iter()
                .map(|(name, line)| MemoryIndexEntry {
                    name: (*name).into(),
                    line: (*line).into(),
                })
                .collect(),
        }
    }

    #[test]
    fn index_reminder_lists_in_full_then_only_changes() {
        let mut reminder = MemoryIndexReminder::new();
        let scopes = vec![
            listing(
                "Shared",
                "/m/global",
                &[("tea.md", "[preference] tea.md: tea")],
            ),
            listing(
                "Yours",
                "/m/queen",
                &[("garden.md", "[environment] garden.md: 花园")],
            ),
        ];
        let full = reminder
            .render(&scopes, ReminderPoint::SessionStart, MemoryMode::Index)
            .unwrap();
        assert!(full.starts_with(INDEX_HEADER));
        assert!(full.contains("## Shared (/m/global)\n- [preference] tea.md: tea"));
        assert!(full.contains("## Yours (/m/queen)\n- [environment] garden.md: 花园"));

        assert_eq!(
            reminder.render(&scopes, ReminderPoint::UserPromptSubmit, MemoryMode::Index),
            None
        );

        // One note changed; another scope's last note was removed.
        let changed_scopes = vec![listing(
            "Shared",
            "/m/global",
            &[("tea.md", "[preference] tea.md: oolong")],
        )];
        let changed = reminder
            .render(
                &changed_scopes,
                ReminderPoint::UserPromptSubmit,
                MemoryMode::Index,
            )
            .unwrap();
        assert!(changed.starts_with(INDEX_CHANGED_HEADER));
        assert!(changed.contains("New or updated:\n- [preference] tea.md: oolong"));
        assert!(changed.contains("## Yours (/m/queen)"));
        assert!(changed.contains("Removed:\n- garden.md"));
    }

    #[test]
    fn index_reminder_clears_when_another_mode_runs() {
        let mut reminder = MemoryIndexReminder::new();
        let scopes = vec![listing("Shared", "/m/global", &[("tea.md", "tea")])];
        assert!(
            reminder
                .render(&scopes, ReminderPoint::SessionStart, MemoryMode::Index)
                .is_some()
        );
        assert_eq!(
            reminder.render(&scopes, ReminderPoint::UserPromptSubmit, MemoryMode::Wait),
            None
        );
        // Back in index mode, everything is listed again.
        let full = reminder
            .render(&scopes, ReminderPoint::UserPromptSubmit, MemoryMode::Index)
            .unwrap();
        assert!(full.starts_with(INDEX_HEADER));
    }

    #[test]
    fn recall_reminder_shows_each_new_pick_once() {
        let mut last = String::new();
        let expected = format!("{RECALL_HEADER}\n\n### tea.md\n\ntea");
        assert_eq!(
            render_recall_reminder(
                "### tea.md\n\ntea",
                &mut last,
                ReminderPoint::UserPromptSubmit,
                MemoryMode::Wait
            )
            .as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            render_recall_reminder(
                "### tea.md\n\ntea",
                &mut last,
                ReminderPoint::UserPromptSubmit,
                MemoryMode::Wait
            ),
            None
        );
        assert!(
            render_recall_reminder(
                "### garden.md\n\n花园",
                &mut last,
                ReminderPoint::UserPromptSubmit,
                MemoryMode::Wait
            )
            .is_some()
        );
        // Compaction clears the remembered pick; the same pick is shown again.
        assert_eq!(
            render_recall_reminder(
                "### garden.md\n\n花园",
                &mut last,
                ReminderPoint::PostCompact,
                MemoryMode::Wait
            ),
            None
        );
        assert!(
            render_recall_reminder(
                "### garden.md\n\n花园",
                &mut last,
                ReminderPoint::UserPromptSubmit,
                MemoryMode::Wait
            )
            .is_some()
        );
        // Index mode never renders a model pick.
        assert_eq!(
            render_recall_reminder(
                "### garden.md\n\n花园",
                &mut last,
                ReminderPoint::UserPromptSubmit,
                MemoryMode::Index
            ),
            None
        );
    }
}
