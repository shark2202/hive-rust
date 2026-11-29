//! Session titles (`meta.json` `title` / `title_source`).
//!
//! Trace: SRV-03. Parity: `framework/server/session_titles.py` —
//! `clean_title`, `read_title`, `write_title`; reference
//! `go_hive/go-hive/internal/server/session_titles.go`.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

use crate::util::truthy;

/// Maximum title length in characters.
pub const TITLE_MAX_CHARS: usize = 60;

const WRAPPERS: &str = "\"'`*#“”‘’「」『』《》";
const TRAILING: &str = ".。!！?？:：,，;；";

/// Remove `<think>…</think>` and `<system-reminder>…</system-reminder>`.
///
/// Parity: `_HIDDEN_BLOCKS` (DOTALL, non-greedy, backreference).
fn strip_hidden_blocks(raw: &str) -> String {
    const TAGS: [&str; 2] = ["think", "system-reminder"];
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    loop {
        let mut earliest: Option<(usize, &str)> = None;
        for tag in TAGS {
            let opening = format!("<{tag}>");
            if let Some(index) = rest.find(&opening)
                && earliest.is_none_or(|(current, _)| index < current)
            {
                earliest = Some((index, tag));
            }
        }
        let Some((index, tag)) = earliest else {
            out.push_str(rest);
            break;
        };
        let opening_len = tag.len() + 2;
        out.push_str(&rest[..index]);
        let after_open = &rest[index + opening_len..];
        let closing = format!("</{tag}>");
        match after_open.find(&closing) {
            Some(end) => {
                rest = &after_open[end + closing.len()..];
            }
            None => {
                // Python's regex needs a closing tag; keep the opening and
                // keep scanning for a later complete block.
                out.push_str(&rest[index..index + opening_len]);
                rest = after_open;
            }
        }
    }
    out
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !in_space {
                out.push(' ');
                in_space = true;
            }
        } else {
            out.push(ch);
            in_space = false;
        }
    }
    out
}

fn trim_set<'a>(text: &'a str, chars: &str) -> &'a str {
    text.trim_matches(|ch| chars.contains(ch) || ch == ' ')
}

fn trim_trailing<'a>(text: &'a str, chars: &str) -> &'a str {
    text.trim_end_matches(|ch| chars.contains(ch))
}

/// `^title\s*[:：]\s*` (case-insensitive).
fn strip_title_label(text: &str) -> String {
    let lower = text.to_lowercase();
    if !lower.starts_with("title") {
        return text.to_string();
    }
    let mut rest = &text["title".len()..];
    let trimmed = rest.trim_start();
    rest = trimmed;
    if let Some(after) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) {
        return after.trim_start().to_string();
    }
    text.to_string()
}

/// The first meaningful line of `raw` with markup, quotes and end
/// punctuation stripped, cut to [`TITLE_MAX_CHARS`].
///
/// Parity: `session_titles.py::clean_title`.
pub fn clean_title(raw: &str) -> String {
    let without_hidden = strip_hidden_blocks(raw);
    let line = without_hidden
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let mut title = collapse_whitespace(line);
    title = trim_set(&title, WRAPPERS).to_string();
    title = trim_trailing(&title, TRAILING).to_string();
    title = title.trim().to_string();
    title = strip_title_label(&title);
    let chars: Vec<char> = title.chars().collect();
    if chars.len() > TITLE_MAX_CHARS {
        let head: String = chars[..TITLE_MAX_CHARS - 1].iter().collect();
        title = format!("{}…", head.trim_end());
    }
    title
}

fn read_meta(session_dir: &Path) -> Map<String, Value> {
    let Ok(bytes) = fs::read(session_dir.join("meta.json")) else {
        return Map::new();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// The title stored in `meta.json`, or `None`.
///
/// Parity: `session_titles.py::read_title`.
pub fn read_title(session_dir: &Path) -> Option<String> {
    match read_meta(session_dir).get("title") {
        Some(Value::String(title)) if !title.is_empty() => Some(title.clone()),
        _ => None,
    }
}

/// Merge `title` into `meta.json`; an empty title clears it.
///
/// Returns the stored (cleaned) title, or `None` when cleared. The write is
/// atomic and keeps the mode the file had (0644 for new files, like upstream).
///
/// Parity: `session_titles.py::write_title`.
pub fn write_title(
    session_dir: &Path,
    title: &str,
    source: &str,
) -> std::io::Result<Option<String>> {
    let mut meta = read_meta(session_dir);
    let cleaned = clean_title(title);
    if !cleaned.is_empty() {
        meta.insert("title".to_string(), Value::String(cleaned.clone()));
        meta.insert(
            "title_source".to_string(),
            Value::String(source.to_string()),
        );
    } else {
        meta.remove("title");
        meta.remove("title_source");
    }
    let bytes = serde_json::to_vec(&Value::Object(meta)).map_err(std::io::Error::other)?;
    hive_foundation::atomicfs::write_file(&session_dir.join("meta.json"), &bytes, Some(0o644))?;
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

/// Whether `meta.json` already carries a user-visible title.
pub fn has_title(session_dir: &Path) -> bool {
    read_meta(session_dir).get("title").is_some_and(truthy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_quotes_markup_and_end_punctuation() {
        assert_eq!(clean_title("\"Hello world.\""), "Hello world");
        assert_eq!(clean_title("**Plan: launch**"), "Plan: launch");
        assert_eq!(clean_title("「你好世界。」"), "你好世界");
        assert_eq!(clean_title("  spaced   out  \nsecond line"), "spaced out");
        assert_eq!(clean_title("Title: My chat"), "My chat");
        assert_eq!(clean_title("TITLE： My chat"), "My chat");
    }

    #[test]
    fn hidden_blocks_and_title_label_are_removed() {
        assert_eq!(
            clean_title("<think>secret reasoning</think>Real title"),
            "Real title"
        );
        assert_eq!(
            clean_title("<system-reminder>x</system-reminder>\nLaunch plan"),
            "Launch plan"
        );
        // An unmatched opening tag survives, as the Python regex requires a
        // closing tag.
        assert_eq!(clean_title("<think>oops"), "<think>oops");
    }

    #[test]
    fn caps_at_sixty_characters_with_ellipsis() {
        let long = "a".repeat(80);
        let cleaned = clean_title(&long);
        assert_eq!(cleaned.chars().count(), TITLE_MAX_CHARS);
        assert!(cleaned.ends_with('…'));
    }

    #[test]
    fn non_ascii_titles_count_characters() {
        let long = "会话".repeat(40);
        let cleaned = clean_title(&long);
        assert_eq!(cleaned.chars().count(), TITLE_MAX_CHARS);
    }

    #[test]
    fn write_read_and_clear_title() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("meta.json"), json!({"a": 1}).to_string()).unwrap();
        let stored = write_title(dir.path(), "  My chat. ", "user").unwrap();
        assert_eq!(stored.as_deref(), Some("My chat"));
        let meta: Value =
            serde_json::from_slice(&fs::read(dir.path().join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["title"], "My chat");
        assert_eq!(meta["title_source"], "user");
        assert_eq!(meta["a"], 1);
        assert_eq!(read_title(dir.path()).as_deref(), Some("My chat"));
        assert!(has_title(dir.path()));

        let cleared = write_title(dir.path(), "   ", "user").unwrap();
        assert_eq!(cleared, None);
        let meta: Value =
            serde_json::from_slice(&fs::read(dir.path().join("meta.json")).unwrap()).unwrap();
        assert!(meta.get("title").is_none());
        assert!(meta.get("title_source").is_none());
        assert_eq!(read_title(dir.path()), None);
    }

    #[test]
    fn corrupt_meta_is_replaced_with_an_object() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("meta.json"), b"{truncated").unwrap();
        let stored = write_title(dir.path(), "Fresh", "user").unwrap();
        assert_eq!(stored.as_deref(), Some("Fresh"));
        let meta: Value =
            serde_json::from_slice(&fs::read(dir.path().join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["title"], "Fresh");
    }
}
