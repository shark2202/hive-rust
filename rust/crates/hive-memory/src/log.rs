//! Append-only memory change log and provenance frontmatter.
//!
//! Trace: DATA-08. Parity: `framework/agents/queen/memory_log.py`;
//! reference `go_hive/go-hive/internal/memory/memory_log.go`.
//!
//! Every change to a memory file is written through [`write`], [`retire`] or
//! [`restore`]: the file carries `author`/`learned`/`confirmed` frontmatter and
//! the scope folder's `log.jsonl` keeps the before/after text, who made the
//! change, why, and on what evidence. A file the owner wrote cannot be
//! overwritten or retired by a queen or a reflection.

use std::fs;
use std::io::{self, Write as _};
use std::sync::Mutex;

use chrono::{DateTime, Local, NaiveDate};
use indexmap::IndexMap;
use serde_json::Value;

use crate::MemoryError;
use crate::memory::{MAX_FILE_SIZE_BYTES, MemoryPaths, parse_frontmatter};

/// The per-scope change log beside the memory files.
pub const LOG_FILE: &str = "log.jsonl";
/// The user; only they may change or retire their own file.
pub const AUTHOR_OWNER: &str = "owner";
/// Writers a memory file's frontmatter may name.
pub const AUTHORS: [&str; 3] = [AUTHOR_OWNER, "queen", "reflection"];

/// Serialises read-modify-write sequences against process memory folders, so
/// an API edit and a reflection write never interleave into a half-applied
/// log entry.
static MEMORY_LOG_LOCK: Mutex<()> = Mutex::new(());

/// Options for one memory write. The defaults match upstream: the change
/// claims the file and confirms it as of now.
#[derive(Clone, Debug)]
pub struct WriteOptions {
    /// `owner`, `queen` or `reflection`.
    pub author: String,
    pub reason: String,
    pub sources: Vec<IndexMap<String, String>>,
    /// Tidying only: keeps the day the file was last confirmed.
    pub reorganised: bool,
    /// Leaves the file whoever's it was (upstream `claim=False`).
    pub keep_author: bool,
    /// Clock for tests; `None` means `Local::now()`.
    pub now: Option<DateTime<Local>>,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            author: AUTHOR_OWNER.to_string(),
            reason: String::new(),
            sources: Vec::new(),
            reorganised: false,
            keep_author: false,
            now: None,
        }
    }
}

impl WriteOptions {
    pub fn new(author: &str) -> Self {
        Self {
            author: author.to_string(),
            ..Self::default()
        }
    }

    pub fn with_reason(mut self, reason: &str) -> Self {
        self.reason = reason.to_string();
        self
    }

    pub fn with_now(mut self, now: DateTime<Local>) -> Self {
        self.now = Some(now);
        self
    }
}

/// One line of `log.jsonl` plus its 0-based line number.
#[derive(Clone, Debug, Default)]
pub struct HistoryEntry {
    pub n: usize,
    pub at: String,
    pub op: String,
    pub file: String,
    pub author: String,
    pub reason: String,
    pub sources: Value,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Who last wrote a memory file, or `None` for one written before authors were
/// recorded.
///
/// Parity: `memory_log.py::author_of`.
pub fn author_of(text: &str) -> Option<String> {
    let fm = parse_frontmatter(text);
    let author = fm.get("author")?.to_lowercase();
    AUTHORS.contains(&author.as_str()).then_some(author)
}

/// Normalise `value` to `YYYY-MM-DD`, or `None` when it isn't a date. The
/// first ten characters are read, so an ISO timestamp counts as its day.
///
/// Parity: `memory_log.py::_day` (`date.fromisoformat` also accepts the basic
/// `YYYYMMDD` form).
pub fn day(value: &str) -> Option<NaiveDate> {
    let clipped: String = value.trim().chars().take(10).collect();
    NaiveDate::parse_from_str(&clipped, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(&clipped, "%Y%m%d"))
        .ok()
}

/// The last day a conversation supported the file, when it says.
///
/// Parity: `memory_log.py::confirmed_on`.
pub fn confirmed_on(text: &str) -> Option<NaiveDate> {
    let fm = parse_frontmatter(text);
    day(fm.get("confirmed").map(String::as_str).unwrap_or(""))
}

/// `text` with `fields` set in its frontmatter, which is added when it has
/// none.
///
/// Parity: `memory_log.py::_with_frontmatter`.
fn with_frontmatter(text: &str, fields: &[(String, String)]) -> String {
    // The frontmatter body is captured by group 1; the replacement keeps the
    // closing delimiter and everything after the body verbatim.
    let re = regex::Regex::new(r"(?s)^---\s*\n(.*?)\n---\s*\n?").expect("valid frontmatter regex");
    let Some(caps) = re.captures(text) else {
        let head = fields
            .iter()
            .map(|(key, value)| format!("{key}: {value}"))
            .collect::<Vec<_>>()
            .join("\n");
        return format!("---\n{head}\n---\n\n{}", text.trim_start());
    };
    let body = caps.get(1).expect("group 1").range();
    let mut lines: Vec<String> = text[body.clone()].lines().map(str::to_string).collect();
    for (key, value) in fields {
        let at = lines.iter().position(|line| {
            let existing = match line.split_once(':') {
                Some((before, _)) => before,
                None => line.as_str(),
            };
            existing.trim().to_lowercase() == *key
        });
        match at {
            Some(index) => lines[index] = format!("{key}: {value}"),
            None => lines.push(format!("{key}: {value}")),
        }
    }
    format!("---\n{}{}", lines.join("\n"), &text[body.end..])
}

fn read_maybe(path: &std::path::Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn guard(before: Option<&str>, filename: &str, author: &str) -> Result<(), MemoryError> {
    if author != AUTHOR_OWNER
        && let Some(text) = before
        && author_of(text).as_deref() == Some(AUTHOR_OWNER)
    {
        return Err(MemoryError::owner_written(format!(
            "{filename} was written by the owner; write what you learned to another file and tell them where the two differ"
        )));
    }
    Ok(())
}

fn py_json_string(value: &str) -> String {
    // INFALLIBLE: serialising a string into JSON cannot fail.
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn py_json_sources(sources: &[IndexMap<String, String>]) -> String {
    let items = sources
        .iter()
        .map(|source| {
            let pairs = source
                .iter()
                .map(|(key, value)| format!("{}: {}", py_json_string(key), py_json_string(value)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{pairs}}}")
        })
        .collect::<Vec<_>>();
    format!("[{}]", items.join(", "))
}

/// Render one log entry the way Python's `json.dumps` does: stable key order,
/// `", "` between members and `": "` after each key, non-ASCII left raw.
#[allow(clippy::too_many_arguments)]
fn render_entry(
    at: &str,
    op: &str,
    file: &str,
    author: &str,
    reason: &str,
    sources: &[IndexMap<String, String>],
    before: Option<&str>,
    after: Option<&str>,
) -> String {
    let before = before.map(py_json_string).unwrap_or_else(|| "null".into());
    let after = after.map(py_json_string).unwrap_or_else(|| "null".into());
    format!(
        "{{\"at\": {}, \"op\": {}, \"file\": {}, \"author\": {}, \"reason\": {}, \"sources\": {}, \"before\": {before}, \"after\": {after}}}",
        py_json_string(at),
        py_json_string(op),
        py_json_string(file),
        py_json_string(author),
        py_json_string(reason),
        py_json_sources(sources),
    )
}

fn append_log(memory_dir: &std::path::Path, line: &str) -> io::Result<()> {
    fs::create_dir_all(memory_dir)?;
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(memory_dir.join(LOG_FILE))?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")
}

fn log_timestamp(now: DateTime<Local>) -> String {
    now.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Make `content` the memory file `filename`, and log the change. Returns the
/// text written.
///
/// Parity: `memory_log.py::write`.
pub fn write(
    memory_dir: &std::path::Path,
    filename: &str,
    content: &str,
    options: &WriteOptions,
) -> Result<String, MemoryError> {
    let _guard = MEMORY_LOG_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let path = memory_dir.join(filename);
    let before = read_maybe(&path);
    guard(before.as_deref(), filename, &options.author)?;

    let now = options.now.unwrap_or_else(Local::now);
    let today = now.date_naive();
    let old = parse_frontmatter(before.as_deref().unwrap_or(""));
    let upcoming = parse_frontmatter(content);

    let author = if options.keep_author {
        // A change that doesn't claim the file leaves it whoever's it was.
        author_of(before.as_deref().unwrap_or("")).unwrap_or_default()
    } else {
        options.author.clone()
    };

    let mut fields: Vec<(String, String)> = Vec::new();
    if !author.is_empty() {
        fields.push(("author".into(), author));
    }
    let learned = match day(old.get("learned").map(String::as_str).unwrap_or("")) {
        Some(day) => day,
        None => {
            let candidate =
                day(upcoming.get("learned").map(String::as_str).unwrap_or("")).unwrap_or(today);
            candidate.min(today)
        }
    };
    fields.push(("learned".into(), learned.format("%Y-%m-%d").to_string()));

    let confirmed = if options.reorganised {
        match day(old.get("confirmed").map(String::as_str).unwrap_or("")) {
            Some(day) => day,
            None => {
                let candidate = day(upcoming.get("confirmed").map(String::as_str).unwrap_or(""))
                    .unwrap_or(today);
                candidate.min(today)
            }
        }
    } else {
        today
    };
    fields.push(("confirmed".into(), confirmed.format("%Y-%m-%d").to_string()));

    let mut content = content.to_string();
    if !content.ends_with('\n') {
        content.push('\n');
    }
    let text = with_frontmatter(&content, &fields);
    if text.len() > MAX_FILE_SIZE_BYTES {
        return Err(MemoryError::too_large(format!(
            "Content exceeds {MAX_FILE_SIZE_BYTES} byte limit."
        )));
    }
    fs::create_dir_all(memory_dir)?;
    hive_foundation::atomicfs::write_file(&path, text.as_bytes(), Some(0o644))?;

    let line = render_entry(
        &log_timestamp(now),
        "write",
        filename,
        &options.author,
        &options.reason,
        &options.sources,
        before.as_deref(),
        Some(&text),
    );
    append_log(memory_dir, &line)?;
    Ok(text)
}

/// Take a memory file out of use. Its text stays in the log.
///
/// Parity: `memory_log.py::retire`.
pub fn retire(
    memory_dir: &std::path::Path,
    filename: &str,
    author: &str,
    reason: &str,
    now: Option<DateTime<Local>>,
) -> Result<(), MemoryError> {
    let _guard = MEMORY_LOG_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let path = memory_dir.join(filename);
    let Some(before) = read_maybe(&path) else {
        return Err(MemoryError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            filename.to_string(),
        )));
    };
    guard(Some(&before), filename, author)?;
    fs::remove_file(&path)?;
    let now = now.unwrap_or_else(Local::now);
    let line = render_entry(
        &log_timestamp(now),
        "retire",
        filename,
        author,
        reason,
        &[],
        Some(&before),
        None,
    );
    append_log(memory_dir, &line)?;
    Ok(())
}

fn history_locked(memory_dir: &std::path::Path, filename: Option<&str>) -> Vec<HistoryEntry> {
    let Ok(text) = fs::read_to_string(memory_dir.join(LOG_FILE)) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        let file = object
            .get("file")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(wanted) = filename
            && file != wanted
        {
            continue;
        }
        entries.push(HistoryEntry {
            n,
            at: object
                .get("at")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            op: object
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            file: file.to_string(),
            author: object
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            reason: object
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            sources: object
                .get("sources")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
            before: object
                .get("before")
                .and_then(Value::as_str)
                .map(str::to_string),
            after: object
                .get("after")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    entries
}

/// The changes made in `memory_dir` (to `filename` when given), oldest first,
/// each with its `n` (0-based line number) in the log.
///
/// Parity: `memory_log.py::history`.
pub fn history(memory_dir: &std::path::Path, filename: Option<&str>) -> Vec<HistoryEntry> {
    let _guard = MEMORY_LOG_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    history_locked(memory_dir, filename)
}

/// The files whose last change retired them, newest first: their retirement's
/// log entry.
///
/// Parity: `memory_log.py::retired`.
pub fn retired(memory_dir: &std::path::Path) -> Vec<HistoryEntry> {
    let _guard = MEMORY_LOG_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut last: IndexMap<String, HistoryEntry> = IndexMap::new();
    for entry in history_locked(memory_dir, None) {
        last.insert(entry.file.clone(), entry);
    }
    let mut gone: Vec<HistoryEntry> = last
        .into_values()
        .filter(|entry| entry.op == "retire" && !memory_dir.join(&entry.file).exists())
        .collect();
    gone.sort_by_key(|entry| std::cmp::Reverse(entry.n));
    gone
}

/// Bring `filename` back to what it said after change `n` (before it, for a
/// retirement). The owner's doing.
///
/// Parity: `memory_log.py::restore`.
pub fn restore(
    memory_dir: &std::path::Path,
    filename: &str,
    n: usize,
    now: Option<DateTime<Local>>,
) -> Result<String, MemoryError> {
    let _guard = MEMORY_LOG_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let found = history_locked(memory_dir, Some(filename))
        .into_iter()
        .find(|entry| entry.n == n);
    let text = found.as_ref().and_then(|entry| {
        // Python's `entry.get("after") or entry.get("before")`: an empty
        // string falls through to the other side.
        match (&entry.after, &entry.before) {
            (Some(after), _) if !after.is_empty() => Some(after.clone()),
            (_, Some(before)) if !before.is_empty() => Some(before.clone()),
            _ => None,
        }
    });
    let Some(text) = text else {
        return Err(MemoryError::no_change(format!(
            "{filename} has no change {n} to go back to"
        )));
    };
    let path = memory_dir.join(filename);
    let before = read_maybe(&path);
    fs::create_dir_all(memory_dir)?;
    // As it was, author and dates included: going back doesn't make it the
    // owner's or today's.
    hive_foundation::atomicfs::write_file(&path, text.as_bytes(), Some(0o644))?;
    let now = now.unwrap_or_else(Local::now);
    let line = render_entry(
        &log_timestamp(now),
        "restore",
        filename,
        AUTHOR_OWNER,
        &format!("back to change {n}"),
        &[],
        before.as_deref(),
        Some(&text),
    );
    append_log(memory_dir, &line)?;
    Ok(text)
}

/// Scope helper kept for parity with `queen_memory_v2.py`: the memories root.
pub fn memories_root(paths: &MemoryPaths) -> std::path::PathBuf {
    paths.root.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const NOTE: &str = "---\nname: Tea\ndescription: What Ava drinks\ntype: preference\n---\n\nAva drinks oolong.\n";

    fn fixed_day(year: i32, month: u32, day: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(year, month, day, 0, 0, 0)
            .single()
            .unwrap()
    }

    use chrono::TimeZone;

    fn fields(text: &str) -> IndexMap<String, String> {
        parse_frontmatter(text)
    }

    #[test]
    fn a_written_file_says_who_wrote_it_and_when() {
        let dir = tempfile::tempdir().unwrap();
        let text = write(
            dir.path(),
            "tea.md",
            NOTE,
            &WriteOptions::new("reflection").with_now(fixed_day(2026, 3, 2)),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("tea.md")).unwrap(), text);
        let fm = fields(&text);
        assert_eq!(fm.get("author").map(String::as_str), Some("reflection"));
        assert_eq!(fm.get("learned").map(String::as_str), Some("2026-03-02"));
        assert_eq!(fm.get("confirmed").map(String::as_str), Some("2026-03-02"));
        assert_eq!(fm.get("name").map(String::as_str), Some("Tea"));
        assert!(text.ends_with("\n\nAva drinks oolong.\n"));
    }

    #[test]
    fn a_rewrite_keeps_learned_and_moves_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "tea.md",
            NOTE,
            &WriteOptions::new("reflection").with_now(fixed_day(2026, 3, 2)),
        )
        .unwrap();
        let text = write(
            dir.path(),
            "tea.md",
            &NOTE.replace("oolong", "pu-erh"),
            &WriteOptions::new("queen").with_now(fixed_day(2026, 4, 5)),
        )
        .unwrap();
        let fm = fields(&text);
        assert_eq!(fm.get("author").map(String::as_str), Some("queen"));
        assert_eq!(fm.get("learned").map(String::as_str), Some("2026-03-02"));
        assert_eq!(fm.get("confirmed").map(String::as_str), Some("2026-04-05"));
    }

    #[test]
    fn tidying_a_file_does_not_confirm_it_again() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "tea.md",
            NOTE,
            &WriteOptions::new("reflection").with_now(fixed_day(2026, 3, 2)),
        )
        .unwrap();
        let mut options = WriteOptions::new("reflection").with_now(fixed_day(2026, 6, 1));
        options.reorganised = true;
        let text = write(
            dir.path(),
            "tea.md",
            &NOTE.replace("drinks", "likes"),
            &options,
        )
        .unwrap();
        assert_eq!(
            confirmed_on(&text),
            Some(fixed_day(2026, 3, 2).date_naive())
        );
    }

    #[test]
    fn she_cannot_overwrite_or_retire_what_the_owner_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let mine = write(
            dir.path(),
            "tea.md",
            NOTE,
            &WriteOptions::new("owner").with_now(fixed_day(2026, 3, 2)),
        )
        .unwrap();
        for author in ["queen", "reflection"] {
            let error = write(
                dir.path(),
                "tea.md",
                &NOTE.replace("oolong", "coffee"),
                &WriteOptions::new(author),
            )
            .unwrap_err();
            assert!(error.is_owner_written(), "{author}: {error}");
            assert!(
                error
                    .to_string()
                    .contains("tea.md was written by the owner")
            );
            let error = retire(dir.path(), "tea.md", author, "", None).unwrap_err();
            assert!(error.is_owner_written());
        }
        assert_eq!(fs::read_to_string(dir.path().join("tea.md")).unwrap(), mine);
        assert_eq!(history(dir.path(), Some("tea.md")).len(), 1);
    }

    #[test]
    fn a_file_from_before_authors_is_hers_until_the_owner_edits_it() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("tea.md"), NOTE).unwrap();
        assert_eq!(author_of(NOTE), None);
        write(
            dir.path(),
            "tea.md",
            &NOTE.replace("oolong", "pu-erh"),
            &WriteOptions::new("reflection"),
        )
        .unwrap();
        write(
            dir.path(),
            "tea.md",
            &NOTE.replace("oolong", "sencha"),
            &WriteOptions::new("owner"),
        )
        .unwrap();
        assert!(
            write(dir.path(), "tea.md", NOTE, &WriteOptions::new("reflection"))
                .unwrap_err()
                .is_owner_written()
        );
        let entries = history(dir.path(), Some("tea.md"));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].before.as_deref(), Some(NOTE));
    }

    #[test]
    fn the_owner_can_change_what_she_wrote() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "tea.md", NOTE, &WriteOptions::new("queen")).unwrap();
        let text = write(
            dir.path(),
            "tea.md",
            &NOTE.replace("oolong", "sencha"),
            &WriteOptions::new("owner"),
        )
        .unwrap();
        assert_eq!(author_of(&text).as_deref(), Some("owner"));
    }

    #[test]
    fn keep_author_leaves_an_unclaimed_seed_nobodys() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = WriteOptions::new("owner");
        options.keep_author = true;
        let text = write(dir.path(), "seed.md", NOTE, &options).unwrap();
        assert_eq!(author_of(&text), None);
        assert_eq!(fields(&text).get("author"), None);
    }

    #[test]
    fn content_over_the_byte_limit_is_refused_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let body = "x".repeat(MAX_FILE_SIZE_BYTES);
        let error = write(
            dir.path(),
            "big.md",
            &format!("---\nname: big\n---\n{body}"),
            &WriteOptions::new("owner"),
        )
        .unwrap_err();
        assert!(error.is_too_large());
        assert!(!dir.path().join("big.md").exists());
    }

    #[test]
    fn retire_and_restore_round_trip_through_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let written = write(
            dir.path(),
            "tea.md",
            NOTE,
            &WriteOptions::new("queen").with_now(fixed_day(2026, 3, 2)),
        )
        .unwrap();
        retire(
            dir.path(),
            "tea.md",
            "queen",
            "stale",
            Some(fixed_day(2026, 3, 3)),
        )
        .unwrap();
        assert!(!dir.path().join("tea.md").exists());
        let gone = retired(dir.path());
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].op, "retire");
        assert_eq!(gone[0].reason, "stale");

        let restored = restore(dir.path(), "tea.md", 0, Some(fixed_day(2026, 3, 4))).unwrap();
        assert_eq!(restored, written);
        assert_eq!(
            fs::read_to_string(dir.path().join("tea.md")).unwrap(),
            written
        );
        assert!(retired(dir.path()).is_empty());
        let entries = history(dir.path(), Some("tea.md"));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2].op, "restore");
        assert_eq!(entries[2].reason, "back to change 0");
    }

    #[test]
    fn a_restore_to_a_retirement_uses_the_before_text() {
        let dir = tempfile::tempdir().unwrap();
        let written = write(dir.path(), "tea.md", NOTE, &WriteOptions::new("queen")).unwrap();
        retire(dir.path(), "tea.md", "queen", "", None).unwrap();
        let restored = restore(dir.path(), "tea.md", 1, None).unwrap();
        assert_eq!(restored, written);
    }

    #[test]
    fn restore_reports_a_change_that_does_not_exist() {
        let dir = tempfile::tempdir().unwrap();
        let error = restore(dir.path(), "ghost.md", 9, None).unwrap_err();
        assert!(matches!(error, MemoryError::NoChange(_)));
    }

    #[test]
    fn damaged_log_lines_are_skipped_but_still_count_toward_n() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.md", NOTE, &WriteOptions::new("queen")).unwrap();
        let log = dir.path().join(LOG_FILE);
        let existing = fs::read_to_string(&log).unwrap();
        fs::write(&log, format!("{existing}{{not json\n")).unwrap();
        write(dir.path(), "b.md", NOTE, &WriteOptions::new("queen")).unwrap();
        let entries = history(dir.path(), None);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].n, 0);
        assert_eq!(entries[1].n, 2);
    }

    #[test]
    fn log_line_uses_python_spacing_and_raw_non_ascii() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "cjk.md",
            "---\nname: 迁移\ndescription: 数据库迁移\n---\nbody\n",
            &WriteOptions::new("reflection").with_reason("学习"),
        )
        .unwrap();
        let line = fs::read_to_string(dir.path().join(LOG_FILE)).unwrap();
        assert!(line.contains("\"op\": \"write\""));
        assert!(line.contains("\"reason\": \"学习\""));
        assert!(line.contains("\"sources\": []"));
        assert!(line.contains("\"before\": null"));
        assert!(line.contains("\"after\": \"---\\nname: 迁移"));
    }

    #[test]
    fn day_accepts_timestamps_basic_dates_and_rejects_garbage() {
        assert_eq!(
            day("2026-03-02T10:11:12"),
            Some(NaiveDate::from_ymd_opt(2026, 3, 2).unwrap())
        );
        assert_eq!(
            day("20260302"),
            Some(NaiveDate::from_ymd_opt(2026, 3, 2).unwrap())
        );
        assert_eq!(
            day(" 2026-03-02 "),
            Some(NaiveDate::from_ymd_opt(2026, 3, 2).unwrap())
        );
        assert_eq!(day("not-a-day"), None);
        assert_eq!(day(""), None);
    }

    #[test]
    fn frontmatter_is_added_when_a_note_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let text = write(
            dir.path(),
            "bare.md",
            "  just a body\n",
            &WriteOptions::new("queen").with_now(fixed_day(2026, 3, 2)),
        )
        .unwrap();
        assert!(text.starts_with(
            "---\nauthor: queen\nlearned: 2026-03-02\nconfirmed: 2026-03-02\n---\n\njust a body\n"
        ));
    }
}
