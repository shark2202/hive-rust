//! A queen's soul: her short, first-person self-description.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/soul.py`,
//! `framework/config.py::get_soul_config`. Reference:
//! `go_hive/go-hive/internal/queen` (`soul.go`, `soul_config.go`).
//!
//! Layout under `queens/<queen_id>/soul/`:
//! `soul.json` (current version), `history/v<n>.json`, `proposals/<id>.json`,
//! `log.jsonl` (one line per version). Files are written atomically and the
//! queen id is validated before it reaches the filesystem (R-016).
//!
//! The reflection that *writes* the soul is model-driven and lives in the
//! runtime; this module owns the data model, limits, edit application and the
//! prompt rendering.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{Datelike as _, Local, NaiveDate, SecondsFormat};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{QueenError, QueenResult};

/// The current-version filename.
pub const SOUL_FILE: &str = "soul.json";

/// One configured soul section: what it holds, and how much.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoulSection {
    pub key: String,
    pub title: String,
    /// Characters the section may hold, across its items.
    pub limit: i64,
    /// Items older than this many days are dropped at the next reflection.
    pub max_age_days: Option<i64>,
    /// Verbatim quotes each change to this section needs.
    pub evidence: i64,
}

/// A queen's soul configuration (`configuration.json` `soul.queens.<id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoulConfig {
    pub queen_id: String,
    /// `review`: changes wait for approval; `auto`: they apply at once.
    pub mode: String,
    /// Local hour after which the day's reflection runs.
    pub hour: i64,
    /// `queen` (her own model) or `worker`.
    pub model: String,
    pub max_edits: i64,
    pub bootstrap_edits: i64,
    pub include_titles: Vec<String>,
    pub exclude_titles: Vec<String>,
    pub source_file: Option<String>,
    pub source_keys: Vec<String>,
    pub bootstrap_memories: Vec<String>,
    pub sections: Vec<SoulSection>,
    pub header: String,
    pub session_chars: i64,
    pub message_chars: i64,
}

/// The default section table and header (`_DEFAULT_SOUL_SECTIONS`).
pub fn default_soul_sections() -> Vec<SoulSection> {
    vec![
        SoulSection {
            key: "now".into(),
            title: "Now: what's on my mind, what I'm working on".into(),
            limit: 300,
            max_age_days: Some(14),
            evidence: 1,
        },
        SoulSection {
            key: "people".into(),
            title: "Me and them".into(),
            limit: 800,
            max_age_days: None,
            evidence: 2,
        },
        SoulSection {
            key: "threads".into(),
            title: "Open threads and promises".into(),
            limit: 600,
            max_age_days: None,
            evidence: 1,
        },
        SoulSection {
            key: "views".into(),
            title: "What I think, and why".into(),
            limit: 600,
            max_age_days: None,
            evidence: 2,
        },
        SoulSection {
            key: "changes".into(),
            title: "How I've changed".into(),
            limit: 400,
            max_age_days: None,
            evidence: 2,
        },
    ]
}

/// The default line above the soul in her prompt.
pub const DEFAULT_SOUL_HEADER: &str = "These are your own notes about yourself, written by you from what has happened to you. Where they disagree with your identity above, your identity comes first.";

impl SoulConfig {
    /// The defaults for a queen with no explicit overrides.
    pub fn default_for(queen_id: &str) -> Self {
        Self {
            queen_id: queen_id.to_string(),
            mode: "review".into(),
            hour: 4,
            model: "queen".into(),
            max_edits: 5,
            bootstrap_edits: 30,
            include_titles: Vec::new(),
            exclude_titles: Vec::new(),
            source_file: None,
            source_keys: Vec::new(),
            bootstrap_memories: Vec::new(),
            sections: default_soul_sections(),
            header: DEFAULT_SOUL_HEADER.into(),
            session_chars: 12_000,
            message_chars: 400,
        }
    }
}

fn count(value: Option<&Value>, fallback: i64, low: i64, high: Option<i64>) -> i64 {
    // Python `isinstance(value, int) and not isinstance(value, bool)`: JSON
    // numbers that are integers count; booleans and integral floats do not.
    match value.and_then(Value::as_i64) {
        Some(number) if number >= low && high.is_none_or(|high| number <= high) => number,
        _ => fallback,
    }
}

fn patterns(raw: Option<&Value>) -> Vec<String> {
    raw.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The queen's `soul` entry, or `None` when she has none configured.
///
/// Parity: `framework/config.py::get_soul_config`.
pub fn soul_config(home: &hive_home::Home, queen_id: &str) -> Option<SoulConfig> {
    let soul = hive_conf::section(home, "soul")?;
    let queens = soul.get("queens")?.as_object()?;
    let raw = queens.get(queen_id)?.as_object()?;
    if raw.get("enabled") == Some(&Value::Bool(false)) {
        return None;
    }
    let default = SoulConfig::default_for(queen_id);

    let mut sections: Vec<SoulSection> = Vec::new();
    if let Some(entries) = raw.get("sections").and_then(Value::as_array) {
        for entry in entries {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let key = entry
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let title = entry
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if key.is_empty() || title.is_empty() {
                continue;
            }
            let max_age = entry
                .get("max_age_days")
                .and_then(Value::as_i64)
                .filter(|days| *days >= 1);
            sections.push(SoulSection {
                key: key.to_string(),
                title: title.to_string(),
                limit: count(entry.get("limit"), 400, 1, None),
                max_age_days: max_age,
                evidence: count(entry.get("evidence"), 1, 1, None),
            });
        }
    }
    let keys: Vec<&str> = sections
        .iter()
        .map(|section| section.key.as_str())
        .collect();
    let unique: HashSet<&str> = keys.iter().copied().collect();
    if sections.is_empty() || unique.len() != keys.len() {
        sections = default.sections.clone();
    }

    let sources = raw.get("sources").and_then(Value::as_object);
    let source_file = sources
        .and_then(|sources| sources.get("file"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let source_keys = sources
        .and_then(|sources| sources.get("keys"))
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(Value::as_str)
                .filter(|key| !key.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mode = raw
        .get("mode")
        .and_then(Value::as_str)
        .filter(|mode| matches!(*mode, "review" | "auto"))
        .unwrap_or(&default.mode)
        .to_string();
    let model = raw
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| matches!(*model, "queen" | "worker"))
        .unwrap_or(&default.model)
        .to_string();
    let header = raw
        .get("header")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .unwrap_or(&default.header)
        .to_string();

    Some(SoulConfig {
        queen_id: queen_id.to_string(),
        mode,
        hour: count(raw.get("hour"), default.hour, 0, Some(23)),
        model,
        max_edits: count(raw.get("max_edits"), default.max_edits, 1, None),
        bootstrap_edits: count(raw.get("bootstrap_edits"), default.bootstrap_edits, 1, None),
        include_titles: patterns(raw.get("include_titles")),
        exclude_titles: patterns(raw.get("exclude_titles")),
        source_file,
        source_keys,
        bootstrap_memories: patterns(raw.get("bootstrap_memories")),
        sections,
        header,
        session_chars: count(raw.get("session_chars"), default.session_chars, 1, None),
        message_chars: count(raw.get("message_chars"), default.message_chars, 1, None),
    })
}

/// One soul item: a line of text and the day it is about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub date: String,
}

/// A soul version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Soul {
    #[serde(default)]
    pub version: i64,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub sections: IndexMap<String, Vec<Item>>,
}

impl Soul {
    pub fn items(&self, key: &str) -> &[Item] {
        self.sections.get(key).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether every section is empty (upstream `is_empty`).
    pub fn is_empty(&self) -> bool {
        !self.sections.values().any(|items| !items.is_empty())
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Lenient construction from stored JSON (never fails).
    pub fn from_value(data: &Value) -> Self {
        let Some(object) = data.as_object() else {
            return Self::default();
        };
        let mut sections: IndexMap<String, Vec<Item>> = IndexMap::new();
        if let Some(raw_sections) = object.get("sections").and_then(Value::as_object) {
            for (key, items) in raw_sections {
                let items = items.as_array().cloned().unwrap_or_default();
                let mut parsed: Vec<Item> = Vec::new();
                for item in items {
                    let Some(item) = item.as_object() else {
                        continue;
                    };
                    let text = py_str(item.get("text"));
                    let text = text.trim();
                    if text.is_empty() {
                        continue;
                    }
                    parsed.push(Item {
                        text: text.to_string(),
                        date: py_str(item.get("date")),
                    });
                }
                sections.insert(key.clone(), parsed);
            }
        }
        Self {
            version: object.get("version").and_then(Value::as_i64).unwrap_or(0),
            updated_at: py_str(object.get("updated_at")),
            sections,
        }
    }
}

fn py_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(_) => String::new(),
    }
}

/// One change a reflection proposes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub op: EditOp,
    pub section: String,
    #[serde(default)]
    pub text: String,
    /// update/remove: the item's text when the change was proposed.
    #[serde(default)]
    pub old: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub reason: String,
    /// remove: dropped because it grew older than its section keeps things.
    #[serde(default)]
    pub expired: bool,
}

/// The three edit operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditOp {
    #[default]
    Add,
    Update,
    Remove,
}

/// What a change rests on: a verbatim quote and where it comes from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    #[serde(default)]
    pub quote: String,
    #[serde(default)]
    pub r#where: String,
}

/// The changes one reflection proposed, and what became of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub base_version: i64,
    #[serde(default)]
    pub edits: Vec<Edit>,
    #[serde(default)]
    pub summary: String,
    /// `pending`, `applied` or `dismissed`.
    #[serde(default)]
    pub status: String,
    /// Indexes of the edits that were applied.
    #[serde(default)]
    pub applied: Vec<usize>,
    /// The chats (and memory files) it read.
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub bootstrap: bool,
    /// Fixed questions answered before and after these changes.
    #[serde(default)]
    pub probes: Vec<Map<String, Value>>,
}

impl Proposal {
    /// A new pending proposal with a fresh id.
    pub fn new(base_version: i64, edits: Vec<Edit>, summary: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            created_at: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            base_version,
            edits,
            summary: summary.to_string(),
            status: "pending".into(),
            ..Self::default()
        }
    }
}

fn queen_id_or_error(queen_id: &str) -> QueenResult<()> {
    hive_types::QueenId::try_new(queen_id.to_string())?;
    Ok(())
}

/// `queens/<queen_id>/soul`.
pub fn soul_dir(home: &hive_home::Home, queen_id: &str) -> QueenResult<PathBuf> {
    queen_id_or_error(queen_id)?;
    Ok(home.queen_dir(queen_id).join("soul"))
}

fn write_json(path: &Path, value: &Value) -> QueenResult<()> {
    let data = serde_json::to_vec_pretty(value)?;
    hive_foundation::atomicfs::write_file(path, &data, None)?;
    Ok(())
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Load the current soul (a missing/invalid file reads as an empty soul).
pub fn load(home: &hive_home::Home, queen_id: &str) -> QueenResult<Soul> {
    let dir = soul_dir(home, queen_id)?;
    Ok(read_json(&dir.join(SOUL_FILE))
        .map(|value| Soul::from_value(&value))
        .unwrap_or_default())
}

/// Load a specific historical version.
pub fn load_version(
    home: &hive_home::Home,
    queen_id: &str,
    version: i64,
) -> QueenResult<Option<Soul>> {
    let dir = soul_dir(home, queen_id)?;
    Ok(
        read_json(&dir.join("history").join(format!("v{version}.json")))
            .map(|value| Soul::from_value(&value)),
    )
}

/// Characters used by a section.
pub fn section_chars(items: &[Item]) -> i64 {
    items
        .iter()
        .map(|item| item.text.chars().count() as i64)
        .sum()
}

/// What keeps `soul` from being saved under `cfg`: sections over their limit.
///
/// Parity: `soul.py::problems`.
pub fn problems(cfg: &SoulConfig, soul: &Soul) -> Vec<String> {
    let mut out = Vec::new();
    for section in &cfg.sections {
        let used = section_chars(soul.items(&section.key));
        if used > section.limit {
            out.push(format!(
                "{}: {}/{} characters",
                section.title, used, section.limit
            ));
        }
    }
    out
}

fn now_iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

/// Make `sections` the current soul, as a new version.
///
/// Parity: `soul.py::save`. Raises `SoulError` when over a limit.
pub fn save(
    home: &hive_home::Home,
    cfg: &SoulConfig,
    sections: IndexMap<String, Vec<Item>>,
    author: &str,
    note: &str,
    edits: Option<&[Edit]>,
) -> QueenResult<Soul> {
    let current = load(home, cfg.queen_id.as_str())?;
    let soul = Soul {
        version: current.version + 1,
        updated_at: now_iso(),
        sections,
    };
    let found = problems(cfg, &soul);
    if !found.is_empty() {
        return Err(QueenError::soul(found.join("; ")));
    }
    let root = soul_dir(home, cfg.queen_id.as_str())?;
    write_json(
        &root.join("history").join(format!("v{}.json", soul.version)),
        &soul.to_value(),
    )?;
    write_json(&root.join(SOUL_FILE), &soul.to_value())?;
    let entry = serde_json::json!({
        "version": soul.version,
        "at": soul.updated_at,
        "author": author,
        "note": note,
        "edits": edits.unwrap_or(&[]),
    });
    fs::create_dir_all(&root)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("log.jsonl"))?;
    writeln!(file, "{entry}")?;
    Ok(soul)
}

/// One log entry in `history()` order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoulHistoryEntry {
    pub version: i64,
    pub at: String,
    pub author: String,
    pub note: String,
    pub changes: usize,
}

/// Every version, newest first.
///
/// Parity: `soul.py::history`.
pub fn history(home: &hive_home::Home, queen_id: &str) -> QueenResult<Vec<SoulHistoryEntry>> {
    let path = soul_dir(home, queen_id)?.join("log.jsonl");
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(Vec::new());
    };
    let mut entries: Vec<SoulHistoryEntry> = Vec::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let edits = value
            .get("edits")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        entries.push(SoulHistoryEntry {
            version: value.get("version").and_then(Value::as_i64).unwrap_or(0),
            at: py_str(value.get("at")),
            author: py_str(value.get("author")),
            note: py_str(value.get("note")),
            changes: edits,
        });
    }
    entries.reverse();
    Ok(entries)
}

/// Roll a queen back to a historical version, as a new version.
///
/// Parity: `soul.py::rollback`.
pub fn rollback(
    home: &hive_home::Home,
    cfg: &SoulConfig,
    version: i64,
    author: &str,
) -> QueenResult<Soul> {
    let Some(old) = load_version(home, cfg.queen_id.as_str(), version)? else {
        return Err(QueenError::soul(format!("there is no version {version}")));
    };
    save(
        home,
        cfg,
        old.sections,
        author,
        &format!("back to version {version}"),
        None,
    )
}

/// Persist a proposal under `proposals/<id>.json`.
pub fn save_proposal(
    home: &hive_home::Home,
    queen_id: &str,
    proposal: &Proposal,
) -> QueenResult<()> {
    if proposal.id.is_empty() || proposal.id.contains(['/', '\\']) || proposal.id.starts_with('.') {
        return Err(QueenError::soul("invalid proposal id"));
    }
    let dir = soul_dir(home, queen_id)?.join("proposals");
    write_json(
        &dir.join(format!("{}.json", proposal.id)),
        &serde_json::to_value(proposal)?,
    )?;
    Ok(())
}

/// Load a proposal, rejecting ids that could leave the proposals folder.
///
/// Parity: `soul.py::load_proposal`.
pub fn load_proposal(
    home: &hive_home::Home,
    queen_id: &str,
    proposal_id: &str,
) -> QueenResult<Option<Proposal>> {
    if proposal_id.contains(['/', '\\']) || proposal_id.starts_with('.') {
        return Ok(None);
    }
    let Some(value) = read_json(
        &soul_dir(home, queen_id)?
            .join("proposals")
            .join(format!("{proposal_id}.json")),
    ) else {
        return Ok(None);
    };
    Ok(serde_json::from_value(value).ok())
}

/// The newest proposal still waiting for a decision.
///
/// Parity: `soul.py::pending_proposal`.
pub fn pending_proposal(home: &hive_home::Home, queen_id: &str) -> QueenResult<Option<Proposal>> {
    let folder = soul_dir(home, queen_id)?.join("proposals");
    let Ok(entries) = fs::read_dir(&folder) else {
        return Ok(None);
    };
    let mut stems: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let stem = name.strip_suffix(".json")?.to_string();
            Some(stem)
        })
        .collect();
    stems.sort();
    for stem in stems.into_iter().rev() {
        if let Some(proposal) = load_proposal(home, queen_id, &stem)?
            && proposal.status == "pending"
        {
            return Ok(Some(proposal));
        }
    }
    Ok(None)
}

/// Apply `edits` to `soul`'s sections. Removals and updates run before adds
/// and find their item by its exact text.
///
/// Parity: `soul.py::apply_edits`.
pub fn apply_edits(soul: &Soul, edits: &[Edit]) -> QueenResult<IndexMap<String, Vec<Item>>> {
    let mut sections: IndexMap<String, Vec<Item>> = soul.sections.clone();
    let mut ordered: Vec<(usize, &Edit)> = edits.iter().enumerate().collect();
    // `sorted(..., key=lambda e: e[1].op == "add")`: non-add first, adds last.
    ordered.sort_by_key(|(_, edit)| edit.op == EditOp::Add);
    for (index, edit) in ordered {
        let items = sections.entry(edit.section.clone()).or_default();
        match edit.op {
            EditOp::Add => {
                items.push(Item {
                    text: edit.text.trim().to_string(),
                    date: edit.date.clone(),
                });
                continue;
            }
            EditOp::Remove | EditOp::Update => {}
        }
        let Some(position) = items.iter().position(|item| item.text == edit.old) else {
            return Err(QueenError::soul(format!(
                "change {} no longer applies: its item has been changed or removed since",
                index + 1
            )));
        };
        if edit.op == EditOp::Remove {
            items.remove(position);
        } else {
            let date = if edit.date.is_empty() {
                items[position].date.clone()
            } else {
                edit.date.clone()
            };
            items[position] = Item {
                text: edit.text.trim().to_string(),
                date,
            };
        }
    }
    Ok(sections)
}

/// Apply the accepted edits of a proposal (`None` accepts all, empty dismisses).
///
/// Parity: `soul.py::decide`.
pub fn decide(
    home: &hive_home::Home,
    cfg: &SoulConfig,
    mut proposal: Proposal,
    accept: Option<&[usize]>,
    author: &str,
) -> QueenResult<Option<Soul>> {
    let chosen: Vec<usize> = match accept {
        None => (0..proposal.edits.len()).collect(),
        Some(indexes) => indexes
            .iter()
            .copied()
            .filter(|index| *index < proposal.edits.len())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    };
    let soul = if chosen.is_empty() {
        None
    } else {
        let edits: Vec<Edit> = chosen
            .iter()
            .map(|index| proposal.edits[*index].clone())
            .collect();
        let what = if proposal.bootstrap {
            "first draft".to_string()
        } else {
            format!("reflection {}", proposal.id)
        };
        Some(save(
            home,
            cfg,
            apply_edits(&load(home, cfg.queen_id.as_str())?, &edits)?,
            author,
            &format!(
                "{what}: {} of {} changes",
                edits.len(),
                proposal.edits.len()
            ),
            Some(&edits),
        )?)
    };
    proposal.status = if chosen.is_empty() {
        "dismissed"
    } else {
        "applied"
    }
    .to_string();
    proposal.applied = chosen;
    save_proposal(home, cfg.queen_id.as_str(), &proposal)?;
    Ok(soul)
}

fn short_date(day: &str) -> String {
    match NaiveDate::parse_from_str(day, "%Y-%m-%d") {
        Ok(date) => format!("{}/{}", date.month(), date.day()),
        Err(_) => day.to_string(),
    }
}

/// The soul as it rides her prompt, or `""` when it is empty.
///
/// Parity: `soul.py::render`.
pub fn render(cfg: &SoulConfig, soul: &Soul) -> String {
    if soul.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = vec!["<soul>".to_string(), cfg.header.clone()];
    for section in &cfg.sections {
        let items = soul.items(&section.key);
        if items.is_empty() {
            continue;
        }
        lines.push(String::new());
        lines.push(format!("## {}", section.title));
        for item in items {
            let mut line = format!("- {}", item.text);
            if !item.date.is_empty() {
                line.push_str(&format!(" ({})", short_date(&item.date)));
            }
            lines.push(line);
        }
    }
    lines.push("</soul>".to_string());
    lines.join("\n")
}

/// Her soul for the system prompt; `""` without one.
///
/// Parity: `soul.py::prompt_for` (the Python version caches on file mtimes;
/// this port re-reads, which is observable only as extra IO).
pub fn prompt_for(home: &hive_home::Home, queen_id: Option<&str>) -> String {
    let Some(queen_id) = queen_id.filter(|id| !id.is_empty()) else {
        return String::new();
    };
    let Some(cfg) = soul_config(home, queen_id) else {
        return String::new();
    };
    match load(home, queen_id) {
        Ok(soul) => render(&cfg, &soul),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn home(dir: &tempfile::TempDir) -> hive_home::Home {
        hive_home::Home::new(dir.path().join("home"))
    }

    fn write_config(home: &hive_home::Home, value: Value) {
        fs::create_dir_all(&home.root).unwrap();
        fs::write(home.configuration_file(), value.to_string()).unwrap();
    }

    fn cfg() -> SoulConfig {
        SoulConfig::default_for("queen_growth")
    }

    fn sections(pairs: &[(&str, &str)]) -> IndexMap<String, Vec<Item>> {
        let mut sections = IndexMap::new();
        for (key, text) in pairs {
            sections.insert(
                (*key).to_string(),
                vec![Item {
                    text: (*text).to_string(),
                    date: "2026-11-30".into(),
                }],
            );
        }
        sections
    }

    #[test]
    fn config_missing_or_disabled_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        assert!(soul_config(&home, "queen_growth").is_none());
        write_config(
            &home,
            json!({"soul": {"queens": {"queen_growth": {"enabled": false}}}}),
        );
        assert!(soul_config(&home, "queen_growth").is_none());
    }

    #[test]
    fn config_overrides_and_invalid_values_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        write_config(
            &home,
            json!({"soul": {"queens": {"queen_growth": {
                "mode": "auto",
                "hour": 25,
                "model": "worker",
                "max_edits": 0,
                "header": "HEAD",
                "include_titles": ["a", "", 3],
                "sources": {"file": "channels/x.json", "keys": ["k", ""]},
                "sections": [
                    {"key": "now", "title": "Now", "limit": 120, "max_age_days": 3, "evidence": 2},
                    {"key": "", "title": "bad"}
                ],
                "session_chars": 2.0
            }}}}),
        );
        let config = soul_config(&home, "queen_growth").unwrap();
        assert_eq!(config.mode, "auto");
        assert_eq!(config.hour, 4);
        assert_eq!(config.model, "worker");
        assert_eq!(config.max_edits, 5);
        assert_eq!(config.header, "HEAD");
        assert_eq!(config.include_titles, vec!["a"]);
        assert_eq!(config.source_file.as_deref(), Some("channels/x.json"));
        assert_eq!(config.source_keys, vec!["k"]);
        assert_eq!(config.session_chars, 12_000);
        assert_eq!(config.sections.len(), 1);
        assert_eq!(config.sections[0].limit, 120);
        assert_eq!(config.sections[0].max_age_days, Some(3));
        assert_eq!(config.sections[0].evidence, 2);
    }

    #[test]
    fn config_duplicate_sections_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        write_config(
            &home,
            json!({"soul": {"queens": {"queen_growth": {"sections": [
                {"key": "now", "title": "A"},
                {"key": "now", "title": "B"}
            ]}}}}),
        );
        let config = soul_config(&home, "queen_growth").unwrap();
        assert_eq!(config.sections, default_soul_sections());
    }

    #[test]
    fn soul_from_value_is_lenient() {
        let value = json!({
            "version": 2.5,
            "updated_at": 7,
            "sections": {
                "now": [
                    {"text": "  keep me  ", "date": "2026-11-30"},
                    {"text": "   "},
                    "not an object",
                    {"text": "second", "date": 5}
                ],
                "empty": []
            }
        });
        let soul = Soul::from_value(&value);
        assert_eq!(soul.version, 0);
        assert_eq!(soul.updated_at, "7");
        assert_eq!(soul.items("now").len(), 2);
        assert_eq!(soul.items("now")[0].text, "keep me");
        assert_eq!(soul.items("now")[1].date, "5");
        assert!(!soul.is_empty());
        assert!(Soul::from_value(&json!(null)).is_empty());
    }

    #[test]
    fn save_and_history_with_limits() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let config = cfg();
        let first = save(
            &home,
            &config,
            sections(&[("now", "first")]),
            "owner",
            "draft",
            None,
        )
        .unwrap();
        assert_eq!(first.version, 1);
        assert!(
            soul_dir(&home, "queen_growth")
                .unwrap()
                .join("history/v1.json")
                .exists()
        );

        let second = save(
            &home,
            &config,
            sections(&[("now", "second")]),
            "reflection",
            "update",
            None,
        )
        .unwrap();
        assert_eq!(second.version, 2);
        let entries = history(&home, "queen_growth").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].version, 2);
        assert_eq!(entries[1].author, "owner");

        let too_long = "x".repeat(301);
        let error = save(
            &home,
            &config,
            sections(&[("now", &too_long)]),
            "owner",
            "bad",
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("Now: what's on my mind"));
    }

    #[test]
    fn render_formats_dates_and_skips_empty_sections() {
        let config = cfg();
        let soul = Soul {
            version: 1,
            updated_at: "now".into(),
            sections: sections(&[("now", "ship 🚀"), ("views", "证据")]),
        };
        let text = render(&config, &soul);
        assert!(text.starts_with("<soul>\n"));
        assert!(text.contains("## Now: what's on my mind, what I'm working on"));
        assert!(text.contains("- ship 🚀 (11/30)"));
        assert!(text.contains("## What I think, and why"));
        assert!(!text.contains("## Me and them"));
        assert!(text.ends_with("\n</soul>"));
        assert_eq!(render(&config, &Soul::default()), "");
    }

    #[test]
    fn short_date_keeps_invalid_input() {
        assert_eq!(short_date("2026-01-05"), "1/5");
        assert_eq!(short_date("yesterday"), "yesterday");
    }

    #[test]
    fn apply_edits_runs_non_adds_first_and_matches_text() {
        let base = Soul {
            sections: IndexMap::from([(
                "now".to_string(),
                vec![
                    Item {
                        text: "old".into(),
                        date: "2026-01-01".into(),
                    },
                    Item {
                        text: "keep".into(),
                        date: "".into(),
                    },
                ],
            )]),
            ..Soul::default()
        };
        let edits = vec![
            Edit {
                op: EditOp::Add,
                section: "now".into(),
                text: "  added  ".into(),
                date: "2026-02-02".into(),
                ..Edit::default()
            },
            Edit {
                op: EditOp::Update,
                section: "now".into(),
                text: "new".into(),
                old: "old".into(),
                ..Edit::default()
            },
            Edit {
                op: EditOp::Remove,
                section: "now".into(),
                old: "keep".into(),
                ..Edit::default()
            },
        ];
        let result = apply_edits(&base, &edits).unwrap();
        let items = &result["now"];
        // Update kept the old date (edit date empty); remove ran; add landed last.
        assert_eq!(items[0].text, "new");
        assert_eq!(items[0].date, "2026-01-01");
        assert_eq!(items[1].text, "added");
        assert_eq!(items[1].date, "2026-02-02");

        let missing = vec![Edit {
            op: EditOp::Remove,
            section: "now".into(),
            old: "gone".into(),
            ..Edit::default()
        }];
        let error = apply_edits(&base, &missing).unwrap_err();
        assert!(error.to_string().contains("change 1 no longer applies"));
    }

    #[test]
    fn decide_accepts_subset_and_dismisses_empty() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let config = cfg();
        let proposal = Proposal {
            id: "p1".into(),
            edits: vec![
                Edit {
                    op: EditOp::Add,
                    section: "now".into(),
                    text: "a".into(),
                    ..Edit::default()
                },
                Edit {
                    op: EditOp::Add,
                    section: "now".into(),
                    text: "b".into(),
                    ..Edit::default()
                },
            ],
            ..Proposal::default()
        };
        let soul = decide(&home, &config, proposal.clone(), Some(&[1, 1, 9]), "owner")
            .unwrap()
            .unwrap();
        assert_eq!(soul.items("now").len(), 1);
        assert_eq!(soul.items("now")[0].text, "b");
        let stored = load_proposal(&home, "queen_growth", "p1").unwrap().unwrap();
        assert_eq!(stored.status, "applied");
        assert_eq!(stored.applied, vec![1]);

        let dismissed = decide(&home, &config, proposal, Some(&[]), "owner").unwrap();
        assert!(dismissed.is_none());
        let stored = load_proposal(&home, "queen_growth", "p1").unwrap().unwrap();
        assert_eq!(stored.status, "dismissed");
        assert!(stored.applied.is_empty());
    }

    #[test]
    fn proposals_reject_traversal_and_find_pending() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        assert!(
            save_proposal(
                &home,
                "queen_growth",
                &Proposal {
                    id: "../evil".into(),
                    ..Proposal::default()
                }
            )
            .is_err()
        );
        assert!(
            load_proposal(&home, "queen_growth", "../evil")
                .unwrap()
                .is_none()
        );

        for (id, status) in [("a", "applied"), ("b", "pending")] {
            let proposal = Proposal {
                id: id.into(),
                status: status.into(),
                ..Proposal::default()
            };
            save_proposal(&home, "queen_growth", &proposal).unwrap();
        }
        let pending = pending_proposal(&home, "queen_growth").unwrap().unwrap();
        assert_eq!(pending.id, "b");
    }

    #[test]
    fn rollback_rejects_missing_version() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        let error = rollback(&home, &cfg(), 9, "owner").unwrap_err();
        assert!(error.to_string().contains("there is no version 9"));
    }

    #[test]
    fn prompt_for_needs_config_and_reads_soul() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        assert_eq!(prompt_for(&home, None), "");
        assert_eq!(prompt_for(&home, Some("queen_growth")), "");
        write_config(&home, json!({"soul": {"queens": {"queen_growth": {}}}}));
        save(
            &home,
            &cfg(),
            sections(&[("now", "hello")]),
            "owner",
            "n",
            None,
        )
        .unwrap();
        let text = prompt_for(&home, Some("queen_growth"));
        assert!(text.contains("- hello"));
    }

    #[test]
    fn soul_dir_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let home = home(&dir);
        assert!(soul_dir(&home, "../x").is_err());
    }
}
