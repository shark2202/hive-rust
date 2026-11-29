//! Memory scope directories, frontmatter and note scanning.
//!
//! Trace: DATA-08. Parity: `framework/agents/queen/queen_memory_v2.py`;
//! reference `go_hive/go-hive/internal/memory/memory.go`.
//!
//! The memories tree lives under `<HIVE_HOME>/memories`:
//! `global/`, `colonies/<name>/`, `agents/queens/<name>/`,
//! `agents/<worker>/`. Each note is an individual `.md` file with lenient
//! YAML-ish frontmatter (`name`, `type`, `description`, provenance fields).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use regex::Regex;

/// Scope directories rooted at the `memories/` directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryPaths {
    pub root: PathBuf,
}

/// Memory categories allowed in a note's `type` frontmatter.
pub const GLOBAL_MEMORY_CATEGORIES: [&str; 4] =
    ["profile", "preference", "environment", "feedback"];
/// Hard cap on notes scanned from one scope.
pub const MAX_FILES: usize = 200;
/// Hard cap on one note file's bytes (after provenance stamping).
pub const MAX_FILE_SIZE_BYTES: usize = 4096;
/// How many leading lines a scan keeps for header inspection.
pub const HEADER_LINE_LIMIT: usize = 30;

fn frontmatter_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)^---\s*\n(.*?)\n---\s*\n?").expect("valid frontmatter regex")
    })
}

fn slug_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").expect("valid slug regex"))
}

impl MemoryPaths {
    /// Scope directories rooted at an explicit `memories/` directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Scope directories under a resolved `HIVE_HOME`.
    ///
    /// Parity: `queen_memory_v2.py::global_memory_dir` and friends.
    pub fn from_home(home: &hive_home::Home) -> Self {
        Self::new(home.memories_dir())
    }

    /// `memories/global`.
    pub fn global(&self) -> PathBuf {
        self.root.join("global")
    }

    /// `memories/colonies/<id>`.
    pub fn colony(&self, colony_id: &str) -> PathBuf {
        self.root.join("colonies").join(colony_id)
    }

    /// `memories/agents/queens/<name>`; an empty name means `default`.
    pub fn queen(&self, queen_name: &str) -> PathBuf {
        let name = if queen_name.is_empty() {
            "default"
        } else {
            queen_name
        };
        self.root.join("agents").join("queens").join(name)
    }

    /// `memories/agents/<name>`.
    pub fn agent(&self, agent_name: &str) -> PathBuf {
        self.root.join("agents").join(agent_name)
    }
}

/// Extract YAML-ish frontmatter from `text`.
///
/// Returns key/value pairs, lower-cased keys and stripped values. Never
/// raises: a text without frontmatter, or with an unparseable line, yields an
/// empty (or partial) map. Nested structures are not supported.
///
/// Parity: `queen_memory_v2.py::parse_frontmatter`.
pub fn parse_frontmatter(text: &str) -> IndexMap<String, String> {
    let mut result = IndexMap::new();
    let Some(caps) = frontmatter_re().captures(text) else {
        return result;
    };
    let Some(body) = caps.get(1) else {
        return result;
    };
    for raw in body.as_str().lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        if colon < 1 {
            continue;
        }
        let key = line[..colon].trim().to_lowercase();
        let value = line[colon + 1..].trim();
        if !value.is_empty() {
            result.insert(key, value.to_string());
        }
    }
    result
}

/// Validate `raw` against the allowed memory categories.
///
/// Parity: `queen_memory_v2.py::parse_global_memory_category`.
pub fn parse_global_memory_category(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let normalized = raw.trim().to_lowercase();
    GLOBAL_MEMORY_CATEGORIES
        .contains(&normalized.as_str())
        .then_some(normalized)
}

/// Parsed representation of one memory file on disk.
#[derive(Clone, Debug)]
pub struct MemoryFile {
    pub filename: String,
    pub path: PathBuf,
    pub name: Option<String>,
    pub mem_type: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub learned: Option<String>,
    pub confirmed: Option<String>,
    pub header_lines: Vec<String>,
    pub mtime: f64,
}

impl MemoryFile {
    fn empty(path: &Path) -> Self {
        Self {
            filename: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: path.to_path_buf(),
            name: None,
            mem_type: None,
            description: None,
            author: None,
            learned: None,
            confirmed: None,
            header_lines: Vec::new(),
            mtime: 0.0,
        }
    }

    /// Read a memory file and leniently parse its frontmatter. A read failure
    /// yields the filename/path only, as upstream's `from_path`.
    ///
    /// Parity: `queen_memory_v2.py::MemoryFile.from_path`.
    pub fn from_path(path: &Path) -> Self {
        let mut file = Self::empty(path);
        let Ok(text) = fs::read_to_string(path) else {
            return file;
        };
        let fm = parse_frontmatter(&text);
        file.header_lines = text
            .lines()
            .take(HEADER_LINE_LIMIT)
            .map(str::to_string)
            .collect();
        file.mtime = mtime_seconds(path);
        file.name = fm.get("name").cloned();
        file.mem_type = parse_global_memory_category(fm.get("type").map(String::as_str));
        file.description = fm.get("description").cloned();
        file.author = fm.get("author").cloned();
        file.learned = fm.get("learned").cloned();
        file.confirmed = fm.get("confirmed").cloned();
        file
    }
}

fn mtime_seconds(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as f64 / 1_000_000_000.0)
        .unwrap_or(0.0)
}

/// Scan `memory_dir` for `.md` files, newest first, up to [`MAX_FILES`].
/// Dotfiles and subdirectories are ignored.
///
/// Parity: `queen_memory_v2.py::scan_memory_files` (the name tie-break keeps
/// equal mtimes deterministic; upstream preserves filesystem order).
pub fn scan_memory_files(memory_dir: &Path) -> Vec<MemoryFile> {
    let Ok(entries) = fs::read_dir(memory_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, f64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.ends_with(".md") {
            continue;
        }
        let path = memory_dir.join(&name);
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        candidates.push((name, mtime_seconds(&path), path));
    }
    candidates.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    candidates.truncate(MAX_FILES);
    candidates
        .into_iter()
        .map(|(_, _, path)| MemoryFile::from_path(&path))
        .collect()
}

/// Filesystem-safe slug for a memory filename.
///
/// Parity: `queen_memory_v2.py::slugify_memory_name`. Non-ASCII input has no
/// `[a-z0-9]` runs and falls back to `memory`.
pub fn slugify_memory_name(raw: &str) -> String {
    let slug = slug_re()
        .replace_all(&raw.trim().to_lowercase(), "-")
        .trim_matches('-')
        .to_string();
    if slug.is_empty() {
        "memory".to_string()
    } else {
        slug
    }
}

/// Allocate a unique filename in `memory_dir` based on `name`.
///
/// Parity: `queen_memory_v2.py::allocate_memory_filename`.
pub fn allocate_memory_filename(memory_dir: &Path, name: &str, suffix: &str) -> String {
    let suffix = if suffix.is_empty() { ".md" } else { suffix };
    let base = slugify_memory_name(name);
    let mut candidate = format!("{base}{suffix}");
    let mut counter = 2;
    while memory_dir.join(&candidate).exists() {
        candidate = format!("{base}-{counter}{suffix}");
        counter += 1;
    }
    candidate
}

/// Build one memory file with frontmatter and body.
///
/// Parity: `queen_memory_v2.py::build_memory_document`.
pub fn build_memory_document(name: &str, description: &str, mem_type: &str, body: &str) -> String {
    format!(
        "---\nname: {}\ndescription: {}\ntype: {}\n---\n\n{}\n",
        name.trim(),
        description.trim(),
        mem_type.trim(),
        body.trim()
    )
}

/// One-line-per-file text manifest: `[type] filename: description`.
///
/// Parity: `queen_memory_v2.py::format_memory_manifest`.
pub fn format_memory_manifest(files: &[MemoryFile]) -> String {
    files
        .iter()
        .map(|file| {
            let mem_type = file.mem_type.as_deref().unwrap_or("unknown");
            let description = file.description.as_deref().unwrap_or("(no description)");
            format!("[{mem_type}] {}: {description}", file.filename)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Create the memory directory if missing.
pub fn init_memory_dir(memory_dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(memory_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    fn write_note(dir: &Path, name: &str, text: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn scope_paths_match_the_documented_tree() {
        let paths = MemoryPaths::new("/home/.hive/memories");
        assert_eq!(paths.global(), PathBuf::from("/home/.hive/memories/global"));
        assert_eq!(
            paths.colony("alpha"),
            PathBuf::from("/home/.hive/memories/colonies/alpha")
        );
        assert_eq!(
            paths.queen("ada"),
            PathBuf::from("/home/.hive/memories/agents/queens/ada")
        );
        assert_eq!(
            paths.queen(""),
            PathBuf::from("/home/.hive/memories/agents/queens/default")
        );
        assert_eq!(
            paths.agent("worker-1"),
            PathBuf::from("/home/.hive/memories/agents/worker-1")
        );
    }

    #[test]
    fn frontmatter_is_lenient_and_lowercases_keys() {
        let text = "---\nName: Tea\ndescription: What Ava drinks\ntype: PREFERENCE\n# comment\nbad line\nempty:\n---\n\nBody\n";
        let fm = parse_frontmatter(text);
        assert_eq!(fm.get("name").map(String::as_str), Some("Tea"));
        assert_eq!(
            fm.get("description").map(String::as_str),
            Some("What Ava drinks")
        );
        assert_eq!(fm.get("type").map(String::as_str), Some("PREFERENCE"));
        assert!(!fm.contains_key("empty"));
        assert!(!fm.contains_key("bad line"));
    }

    #[test]
    fn frontmatter_absent_or_corrupt_reads_as_empty() {
        assert!(parse_frontmatter("No frontmatter here.\n").is_empty());
        assert!(parse_frontmatter("---\nunterminated: yes\n").is_empty());
        assert!(parse_frontmatter("").is_empty());
    }

    #[test]
    fn memory_file_parses_fields_and_keeps_types_validated() {
        let dir = tempfile::tempdir().unwrap();
        let text = "---\nname: Tea\ntype: preference\ndescription: What Ava drinks\nauthor: queen\nlearned: 2026-03-02\nconfirmed: 2026-03-05\n---\n\nAva drinks oolong.\n";
        let path = write_note(dir.path(), "tea.md", text);
        let file = MemoryFile::from_path(&path);
        assert_eq!(file.filename, "tea.md");
        assert_eq!(file.name.as_deref(), Some("Tea"));
        assert_eq!(file.mem_type.as_deref(), Some("preference"));
        assert_eq!(file.description.as_deref(), Some("What Ava drinks"));
        assert_eq!(file.author.as_deref(), Some("queen"));
        assert_eq!(file.learned.as_deref(), Some("2026-03-02"));
        assert_eq!(file.confirmed.as_deref(), Some("2026-03-05"));
        assert_eq!(file.header_lines.len(), 10);

        let path = write_note(dir.path(), "odd.md", "---\ntype: someday\n---\nbody\n");
        assert_eq!(MemoryFile::from_path(&path).mem_type, None);
    }

    #[test]
    fn missing_file_reads_as_filename_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = MemoryFile::from_path(&dir.path().join("ghost.md"));
        assert_eq!(file.filename, "ghost.md");
        assert!(file.name.is_none());
        assert!(file.header_lines.is_empty());
        assert_eq!(file.mtime, 0.0);
    }

    #[test]
    fn scan_sorts_newest_first_skips_dotfiles_and_subdirs() {
        let dir = tempfile::tempdir().unwrap();
        let older = write_note(
            dir.path(),
            "older.md",
            "---\ndescription: older\n---\nbody\n",
        );
        sleep(Duration::from_millis(20));
        let newer = write_note(
            dir.path(),
            "newer.md",
            "---\ndescription: newer\n---\nbody\n",
        );
        write_note(dir.path(), ".hidden.md", "body");
        fs::create_dir_all(dir.path().join("nested.md")).unwrap();

        let names: Vec<String> = scan_memory_files(dir.path())
            .into_iter()
            .map(|file| file.filename)
            .collect();
        assert_eq!(names, vec!["newer.md", "older.md"]);

        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(old)
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&newer)
            .unwrap()
            .set_modified(old - Duration::from_secs(60))
            .unwrap();
        let names: Vec<String> = scan_memory_files(dir.path())
            .into_iter()
            .map(|file| file.filename)
            .collect();
        assert_eq!(names, vec!["older.md", "newer.md"]);
    }

    #[test]
    fn slugify_and_allocate_handle_non_ascii_and_collisions() {
        assert_eq!(slugify_memory_name("  Ava's Tea!  "), "ava-s-tea");
        assert_eq!(slugify_memory_name("数据库迁移"), "memory");
        assert_eq!(slugify_memory_name("---"), "memory");

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            allocate_memory_filename(dir.path(), "Tea Time", ".md"),
            "tea-time.md"
        );
        write_note(dir.path(), "tea-time.md", "body");
        assert_eq!(
            allocate_memory_filename(dir.path(), "Tea Time", ".md"),
            "tea-time-2.md"
        );
        write_note(dir.path(), "tea-time-2.md", "body");
        assert_eq!(
            allocate_memory_filename(dir.path(), "Tea Time", ""),
            "tea-time-3.md"
        );
    }

    #[test]
    fn document_and_manifest_match_the_frontend_shape() {
        let doc = build_memory_document(" Tea ", " What Ava drinks ", " preference ", " oolong ");
        assert_eq!(
            doc,
            "---\nname: Tea\ndescription: What Ava drinks\ntype: preference\n---\n\noolong\n"
        );

        let dir = tempfile::tempdir().unwrap();
        let path = write_note(
            dir.path(),
            "tea.md",
            "---\nname: Tea\ndescription: What Ava drinks\ntype: preference\n---\nbody\n",
        );
        let file = MemoryFile::from_path(&path);
        assert_eq!(
            format_memory_manifest(&[file]),
            "[preference] tea.md: What Ava drinks"
        );

        let path = write_note(dir.path(), "bare.md", "just a body\n");
        let file = MemoryFile::from_path(&path);
        assert_eq!(
            format_memory_manifest(&[file]),
            "[unknown] bare.md: (no description)"
        );
    }

    #[test]
    fn init_memory_dir_creates_nested_paths() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("agents").join("queens").join("ada");
        init_memory_dir(&target).unwrap();
        assert!(target.is_dir());
    }

    #[test]
    fn non_ascii_header_lines_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_note(
            dir.path(),
            "cjk.md",
            "---\ndescription: 数据库迁移\n---\n\n第一步是数据校验。\n",
        );
        let file = MemoryFile::from_path(&path);
        assert_eq!(file.description.as_deref(), Some("数据库迁移"));
        assert_eq!(file.header_lines[4], "第一步是数据校验。");
    }
}
