//! Attachment helpers: MIME map, upload naming, previews, safe resolution.
//!
//! Trace: SRV-10. Parity: `routes_sessions.py::handle_session_attachment`
//! (`mime_map`), `handle_upload_attachment` (`ext_map`,
//! `_TEXT_PREVIEW_CAP_CHARS`, `_LARGE_PDF_THRESHOLD_BYTES`, CSV preview);
//! reference `go_hive/go-hive/internal/server/routes_session_attachment.go`.

use std::fs;
use std::path::{Path, PathBuf};

/// Preview cap for text-shaped uploads (characters).
pub const TEXT_PREVIEW_CAP_CHARS: usize = 64 * 1024;
/// PDFs at or below this size are text-extracted upstream.
pub const LARGE_PDF_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024;

/// `mime_map` from the attachment download handler, keyed by lower-case
/// extension. Anything not listed is `application/octet-stream`.
pub fn mime_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    match extension.as_str() {
        ".jpg" | ".jpeg" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        ".gif" => "image/gif",
        ".svg" => "image/svg+xml",
        ".pdf" => "application/pdf",
        ".csv" => "text/csv",
        ".tsv" => "text/tab-separated-values",
        ".txt" => "text/plain",
        ".md" => "text/markdown",
        ".json" => "application/json",
        ".jsonl" => "application/x-ndjson",
        ".yaml" | ".yml" => "application/yaml",
        ".toml" => "application/toml",
        ".xml" => "application/xml",
        ".html" | ".htm" => "text/html",
        ".css" => "text/css",
        ".js" | ".mjs" => "text/javascript",
        ".ts" | ".tsx" | ".jsx" => "text/plain",
        ".py" | ".rb" | ".go" | ".rs" | ".java" | ".c" | ".cpp" | ".h" | ".sh" | ".sql"
        | ".ini" | ".cfg" | ".conf" | ".log" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// `ext_map` from the upload handler, with the filename-extension fallback
/// and the `.bin` default.
pub fn upload_extension(content_type: &str, original_name: &str) -> String {
    // Upstream's `ext_map.get(content_type)` uses the raw header value; a
    // parameterised type therefore falls through to the filename extension.
    let content_type = content_type.trim().to_ascii_lowercase();
    match content_type.as_str() {
        "application/pdf" => ".pdf".to_string(),
        "text/csv" => ".csv".to_string(),
        "image/jpeg" => ".jpg".to_string(),
        "image/png" => ".png".to_string(),
        "image/webp" => ".webp".to_string(),
        "image/gif" => ".gif".to_string(),
        _ => {
            let extension = python_splitext(original_name).1.to_lowercase();
            if extension.is_empty() {
                ".bin".to_string()
            } else {
                extension
            }
        }
    }
}

/// Python `os.path.splitext` for a basename.
fn python_splitext(name: &str) -> (String, String) {
    let Some(dot) = name.rfind('.') else {
        return (name.to_string(), String::new());
    };
    if name[..dot].bytes().all(|byte| byte == b'.') {
        return (name.to_string(), String::new());
    }
    (name[..dot].to_string(), name[dot..].to_string())
}

/// Bounded UTF-8 preview with the upstream truncation marker.
///
/// Parity: `handle_upload_attachment` text branch (`errors="replace"`,
/// `_TEXT_PREVIEW_CAP_CHARS`).
pub fn text_preview(bytes: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(bytes);
    let mut chars: Vec<char> = lossy.chars().collect();
    if chars.len() > TEXT_PREVIEW_CAP_CHARS {
        chars.truncate(TEXT_PREVIEW_CAP_CHARS);
        let mut preview: String = chars.into_iter().collect();
        preview.push_str("\n... (preview truncated)");
        preview
    } else {
        lossy.into_owned()
    }
}

/// Bounded CSV preview (header + first 200 rows + total row count).
///
/// Parity: `handle_upload_attachment` CSV branch.
pub fn csv_preview(bytes: &[u8], original_name: &str) -> String {
    let lossy = String::from_utf8_lossy(bytes);
    let records = parse_csv(&lossy);
    let Some((header, rest)) = records.split_first() else {
        return String::new();
    };
    let data_rows: Vec<&Vec<String>> = rest.iter().take(200).collect();
    let row_count = rest.len();
    let mut lines = vec![format!(
        "[CSV file: {original_name}, {row_count} rows, {} columns]",
        header.len()
    )];
    lines.push(header.join(" | "));
    lines.push(vec!["---"; header.len()].join(" | "));
    for row in data_rows {
        lines.push(row.join(" | "));
    }
    if row_count > 200 {
        lines.push(format!("... ({} more rows truncated)", row_count - 200));
    }
    lines.join("\n")
}

/// Lenient RFC-4180 records, close to Python's default `csv.reader`.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let chars: Vec<char> = text.chars().collect();
    let mut records = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if in_quotes {
            if ch == '"' {
                if chars.get(index + 1) == Some(&'"') {
                    field.push('"');
                    index += 2;
                    continue;
                }
                in_quotes = false;
                index += 1;
                continue;
            }
            field.push(ch);
            index += 1;
            continue;
        }
        match ch {
            '"' if field.is_empty() => {
                in_quotes = true;
                index += 1;
            }
            ',' => {
                record.push(std::mem::take(&mut field));
                index += 1;
            }
            '\r' => {
                index += 1;
            }
            '\n' => {
                if record.is_empty() && field.is_empty() {
                    records.push(Vec::new());
                } else {
                    record.push(std::mem::take(&mut field));
                    records.push(std::mem::take(&mut record));
                }
                index += 1;
            }
            _ => {
                field.push(ch);
                index += 1;
            }
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

/// Per-session search order for an attachment basename.
///
/// Parity: `routes_sessions.py::_candidate_dirs`.
pub fn candidate_dirs(session_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![
        session_dir.join("data").join("attachments"),
        session_dir.join("attachments"),
        session_dir.to_path_buf(),
    ];
    if let Some(root) = colony_root_for_session_dir(session_dir) {
        dirs.push(root);
    }
    dirs
}

/// The owning colony root for a colony session dir.
///
/// Parity: `routes_sessions.py::_colony_root_for_session_dir`.
pub fn colony_root_for_session_dir(session_dir: &Path) -> Option<PathBuf> {
    for parent in crate::util::ancestors(session_dir) {
        if parent
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "colonies")
        {
            return Some(parent.to_path_buf());
        }
    }
    None
}

/// Whether `path` stays inside `home_root` after resolving symlinks.
fn within_home_root(home_root: &Path, path: &Path) -> bool {
    let base = fs::canonicalize(home_root).unwrap_or_else(|_| home_root.to_path_buf());
    path.starts_with(&base)
}

/// Resolve a readable attachment, refusing symlinks that leave `HIVE_HOME`.
///
/// The directory (not only the final component) is canonicalized so a
/// symlinked `data/attachments/` cannot redirect the read outside the tree.
/// The final component must be a regular file and must not itself be a
/// symlink.
///
/// Parity-exempt: symlink hardening; the Python reference serves the joined
/// path directly.
pub fn resolve_attachment(home_root: &Path, dir: &Path, filename: &str) -> Option<PathBuf> {
    let resolved_dir = fs::canonicalize(dir).ok()?;
    if !within_home_root(home_root, &resolved_dir) {
        return None;
    }
    let candidate = resolved_dir.join(filename);
    let info = fs::symlink_metadata(&candidate).ok()?;
    if !info.file_type().is_file() {
        return None;
    }
    Some(candidate)
}

/// Resolve a writable attachment root, refusing symlinks outside `HIVE_HOME`.
pub fn resolve_storage_root(home_root: &Path, dir: &Path) -> Option<PathBuf> {
    let resolved = fs::canonicalize(dir).ok()?;
    within_home_root(home_root, &resolved).then_some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mime_map_matches_upstream() {
        assert_eq!(mime_for(Path::new("a.PNG")), "image/png");
        assert_eq!(mime_for(Path::new("a.csv")), "text/csv");
        assert_eq!(mime_for(Path::new("a.ts")), "text/plain");
        assert_eq!(mime_for(Path::new("a.bin")), "application/octet-stream");
        assert_eq!(mime_for(Path::new("noext")), "application/octet-stream");
    }

    #[test]
    fn upload_extension_prefers_content_type_then_name() {
        assert_eq!(upload_extension("application/pdf", "x.txt"), ".pdf");
        // A parameterised content type is not in `ext_map`; the filename
        // extension wins, matching Python.
        assert_eq!(upload_extension("text/csv; charset=utf-8", "x.txt"), ".txt");
        assert_eq!(upload_extension("image/png", "x.txt"), ".png");
        assert_eq!(upload_extension("text/plain", "x.TXT"), ".txt");
        assert_eq!(upload_extension("text/plain", "x"), ".bin");
        assert_eq!(upload_extension("text/plain", ".hidden"), ".bin");
    }

    #[test]
    fn text_preview_truncates_at_cap() {
        assert_eq!(text_preview(b"hello"), "hello");
        let long = "a".repeat(TEXT_PREVIEW_CAP_CHARS + 10);
        let preview = text_preview(long.as_bytes());
        assert!(preview.ends_with("\n... (preview truncated)"));
        assert_eq!(
            preview
                .trim_end_matches("\n... (preview truncated)")
                .chars()
                .count(),
            TEXT_PREVIEW_CAP_CHARS
        );
        // Invalid UTF-8 is replaced, not dropped.
        assert!(text_preview(&[b'a', 0xff, b'b']).contains('a'));
    }

    #[test]
    fn non_ascii_text_preview_survives() {
        assert_eq!(text_preview("你好 😀".as_bytes()), "你好 😀");
    }

    #[test]
    fn csv_preview_counts_rows_and_truncates() {
        let mut text = String::from("name,value\n");
        for row in 0..205 {
            text.push_str(&format!("r{row},{row}\n"));
        }
        let preview = csv_preview(text.as_bytes(), "data.csv");
        assert!(preview.starts_with("[CSV file: data.csv, 205 rows, 2 columns]"));
        assert!(preview.contains("name | value"));
        assert!(preview.contains("r0 | 0"));
        assert!(preview.contains("... (5 more rows truncated)"));
        assert!(!preview.contains("r204 | 204"));
    }

    #[test]
    fn csv_preview_handles_quoted_fields() {
        let preview = csv_preview(b"a,b\n\"x,y\",\"he said \"\"hi\"\"\"\n", "q.csv");
        assert!(preview.contains("x,y | he said \"hi\""));
    }

    #[test]
    fn candidate_dirs_order_and_colony_root() {
        let dm = Path::new("/h/queens/q/sessions/sid");
        assert_eq!(
            candidate_dirs(dm),
            vec![
                dm.join("data/attachments"),
                dm.join("attachments"),
                dm.to_path_buf()
            ]
        );
        let colony = Path::new("/h/colonies/c/queens/q/sessions/sid");
        let dirs = candidate_dirs(colony);
        assert_eq!(dirs.last().unwrap(), Path::new("/h/colonies/c"));
    }

    #[test]
    fn resolve_attachment_rejects_missing_and_symlink() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let dir = home.join("queens/q/sessions/sid/data/attachments");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ok.txt"), b"ok").unwrap();
        assert!(resolve_attachment(&home, &dir, "ok.txt").is_some());
        assert!(resolve_attachment(&home, &dir, "missing.txt").is_none());

        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), dir.join("link.txt")).unwrap();
            assert!(resolve_attachment(&home, &dir, "link.txt").is_none());
        }

        assert_eq!(
            resolve_storage_root(&home, &dir).unwrap(),
            fs::canonicalize(&dir).unwrap()
        );
        assert!(resolve_storage_root(&home, &outside).is_none());
    }

    #[test]
    fn parse_csv_tolerates_blank_lines() {
        let records = parse_csv("\n\na,b\n");
        assert_eq!(records[0], Vec::<String>::new());
        assert_eq!(records[1], Vec::<String>::new());
        assert_eq!(records[2], vec!["a", "b"]);
        // A trailing newline does not invent a record.
        assert_eq!(records.len(), 3);
        let _ = json!({});
    }
}
