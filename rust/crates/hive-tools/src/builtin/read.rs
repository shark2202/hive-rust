//! `read_file`: numbered UTF-8 text, bounded output, directory listings.
//!
//! Trace: RT-07. Parity: `tools/src/aden_tools/file_ops.py::read_file`, via
//! `go_hive/internal/tools/builtin/read.go`.
//!
//! Limits: 10 MiB per file, 2000 lines by default, 2000 runes per line, 50 KiB
//! per result. Binary files are rejected; policy/not-found messages are plain
//! text (upstream returns them without an error marker).

use std::io::Read;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::args::{bool_arg_or, int_arg, string_arg};
use super::paths;
use super::{
    BuiltinResult, BuiltinToolbox, DEFAULT_READ_LIMIT, MAX_READ_LINE_LENGTH, MAX_READ_OUTPUT_BYTES,
};
use crate::tool::Tool;

/// `read_file` definition (raw: declares `session_cwd` for injection).
pub fn read_file_definition() -> Tool {
    Tool::new(
        "read_file",
        "Read file contents with line numbers. Use this instead of `cat`. Binary files are detected and rejected. \
Large files are auto-truncated at 2000 lines or 50KB — use offset/limit to paginate. Reading a directory returns its entries \
(use search_files for proper find/ls).",
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File path to read. Relative paths anchor to the agent's home; absolute paths used verbatim. Credential paths (~/.ssh, ~/.aws, etc.) are denied.",
                },
                "offset": {
                    "type": "integer",
                    "description": "Starting line number, 1-indexed. Default 1.",
                    "default": 1,
                },
                "limit": {
                    "type": "integer",
                    "description": "Max lines to return. 0 means up to 2000. Default 0.",
                    "default": 0,
                },
                "hashline": {
                    "type": "boolean",
                    "description": "If True, return lines in N:hhhh|content format with content-hash anchors. Line truncation is disabled in this mode to preserve hash integrity. Default False.",
                    "default": false,
                },
                "session_cwd": {
                    "anyOf": [{"type": "string"}, {"type": "null"}],
                    "default": null,
                },
            },
            "required": ["path"],
        }),
    )
}

/// Run `read_file`.
pub fn read_file(toolbox: &BuiltinToolbox, input: &Map<String, Value>) -> BuiltinResult {
    let Some(raw) = string_arg(input, "path").filter(|path| !path.trim().is_empty()) else {
        return BuiltinResult::error("read_file: path is required");
    };

    let mut offset = 1i64;
    if input.get("offset").is_some_and(|value| !value.is_null()) {
        match int_arg(input, "offset") {
            Some(parsed) => offset = parsed,
            None => return BuiltinResult::error("read_file: offset must be an integer"),
        }
    }
    if offset < 1 {
        offset = 1;
    }
    let mut limit = 0i64;
    if input.get("limit").is_some_and(|value| !value.is_null()) {
        match int_arg(input, "limit") {
            Some(parsed) => limit = parsed,
            None => return BuiltinResult::error("read_file: limit must be an integer"),
        }
    }
    if limit <= 0 {
        limit = DEFAULT_READ_LIMIT as i64;
    }
    let hashline = bool_arg_or(input, "hashline", false);

    let root = match toolbox.root_path() {
        Ok(root) => root,
        Err(error) => return BuiltinResult::error(error.to_string()),
    };
    let path = match paths::resolve_path(&root, raw) {
        Ok(path) => path,
        // Parity: file_ops.py returns the policy message as plain text
        // ("Error: …"), not as an error-marked result.
        Err(error) => return BuiltinResult::text(format!("Error: {error}")),
    };

    if let Ok(metadata) = std::fs::metadata(&path)
        && metadata.is_dir()
    {
        return BuiltinResult::text(format_directory_listing(raw, &path));
    }

    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return BuiltinResult::text(format!("Error: File not found: {raw}"));
        }
        Err(error) => {
            return BuiltinResult::error(format!("read_file: cannot open {raw}: {error}"));
        }
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return BuiltinResult::error(format!("read_file: cannot stat {raw}: {error}"));
        }
    };
    if !metadata.is_file() {
        return BuiltinResult::error(format!("read_file: {raw} is not a regular file"));
    }

    let limit_bytes = toolbox.max_read_size();
    let mut data = Vec::new();
    let mut limited = file.by_ref().take(limit_bytes + 1);
    if let Err(error) = limited.read_to_end(&mut data) {
        return BuiltinResult::error(format!("read_file: cannot read {raw}: {error}"));
    }
    if data.len() as u64 > limit_bytes {
        return BuiltinResult::error(format!(
            "read_file: file is too large ({raw} exceeds the {limit_bytes} byte read limit)"
        ));
    }
    if is_binary(&data) {
        return BuiltinResult::error(format!(
            "read_file: {raw} is a binary file ({} bytes); cannot display binary content",
            data.len()
        ));
    }

    let content = String::from_utf8_lossy(&data).into_owned();
    // Parity: file_ops.py::read_file records the raw bytes (partial reads
    // included) so a later edit can detect external writes.
    toolbox.read_state().record_read(&path, &data);
    BuiltinResult::text(format_read_output(&content, offset, limit, hashline))
}

/// A `read_file` directory answer: the raw path, the entry count before
/// truncation, and up to 200 entries with a trailing `/` on subdirectories.
pub fn format_directory_listing(raw: &str, resolved: &Path) -> String {
    let mut children: Vec<(String, bool)> = match std::fs::read_dir(resolved) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| {
                let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
                (entry.file_name().to_string_lossy().into_owned(), is_dir)
            })
            .collect(),
        Err(error) => return format!("Error: cannot list directory {raw}: {error}"),
    };
    children.sort_by(|left, right| left.0.cmp(&right.0));
    let total = children.len();
    let shown: Vec<String> = children
        .into_iter()
        .take(super::MAX_DIRECTORY_LISTING_ENTRIES)
        .map(|(name, is_dir)| format!("  {name}{}", if is_dir { "/" } else { "" }))
        .collect();
    format!("Directory: {raw} ({total} entries)\n{}", shown.join("\n"))
}

/// Whether `data` looks binary: a NUL byte in the leading window, or bytes
/// there that are not valid UTF-8 (a rune cut at the window edge does not
/// count).
pub fn is_binary(data: &[u8]) -> bool {
    let window = &data[..data.len().min(8192)];
    if window.contains(&0) {
        return true;
    }
    if std::str::from_utf8(window).is_ok() {
        return false;
    }
    for trim in 1..=3usize {
        if trim < window.len() && std::str::from_utf8(&window[..window.len() - trim]).is_ok() {
            return false;
        }
    }
    true
}

/// Split the way Python's `str.splitlines` does: on `\n`, `\r`, `\r\n`, `\v`,
/// `\f`, `\x1c`–`\x1e`, `\x85`, ` ` and ` `, dropping the empty
/// element a trailing boundary would otherwise produce.
pub fn split_lines(content: &str) -> Vec<String> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let chars: Vec<char> = content.chars().collect();
    let mut start = 0;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if is_python_line_boundary(ch) {
            lines.push(chars[start..index].iter().collect());
            index += 1;
            if ch == '\r' && index < chars.len() && chars[index] == '\n' {
                index += 1; // \r\n is one boundary
            }
            start = index;
            continue;
        }
        index += 1;
    }
    if start < chars.len() {
        lines.push(chars[start..].iter().collect());
    }
    lines
}

fn is_python_line_boundary(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{001c}'
            | '\u{001d}'
            | '\u{001e}'
            | '\u{0085}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Render lines `offset..offset+limit` with 1-based line numbers and a
/// continuation hint when the output was cut short.
///
/// Parity: `file_ops.py::read_file` formatting (six-wide right-aligned line
/// number, tab, then the line; `hashline` prefixes `N:hhhh|` and disables
/// truncation so the hash stays valid).
pub fn format_read_output(content: &str, offset: i64, limit: i64, hashline: bool) -> String {
    let lines = split_lines(content);
    let total = lines.len();
    if total == 0 {
        return String::new();
    }
    let start = (offset.max(1) - 1) as usize;
    if start >= total {
        return format!("(offset {offset} is past the end of the file: {total} lines total)");
    }
    let limit = limit.max(1) as usize;
    let end = total.min(start.saturating_add(limit));

    let mut output = String::new();
    let mut shown = 0usize;
    let mut byte_count = 0usize;
    let mut truncated_by_bytes = false;
    for (index, line) in lines.iter().enumerate().take(end).skip(start) {
        let formatted = if hashline {
            format!("{}:{}|{}", index + 1, line_hash(line), line)
        } else {
            let mut kept = line.clone();
            if kept.chars().count() > MAX_READ_LINE_LENGTH {
                kept = kept.chars().take(MAX_READ_LINE_LENGTH).collect::<String>() + "...";
            }
            format!("{:>6}\t{kept}", index + 1)
        };
        let line_bytes = formatted.len() + 1;
        if byte_count + line_bytes > MAX_READ_OUTPUT_BYTES {
            truncated_by_bytes = true;
            break;
        }
        if shown > 0 {
            output.push('\n');
        }
        output.push_str(&formatted);
        byte_count += line_bytes;
        shown += 1;
    }

    let actual_end = start + shown;
    if actual_end < total || truncated_by_bytes {
        output.push_str(&format!(
            "\n\n(Showing lines {}-{} of {total}.",
            start + 1,
            actual_end
        ));
        if truncated_by_bytes {
            output.push_str(" Truncated by byte budget.");
        }
        output.push_str(&format!(
            " Use offset={} to continue reading.)",
            actual_end + 1
        ));
    }
    output
}

/// Four-hex content anchor for `hashline` mode.
///
/// Parity-exempt: the upstream hash algorithm is not exposed; this is a
/// deterministic FNV-1a-derived 16-bit anchor that preserves the observable
/// shape (`N:hhhh|content`) and stability across reads.
pub fn line_hash(line: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in line.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:04x}", (hash ^ (hash >> 16)) & 0xffff)
}

#[cfg(test)]
mod tests {
    // Parity: file_ops.py::read_file and builtin/read.go.
    use super::*;
    use crate::builtin::BuiltinToolbox;

    fn run(dir: &Path, input: Value) -> BuiltinResult {
        let toolbox = BuiltinToolbox::new(dir.display().to_string());
        read_file(&toolbox, input.as_object().expect("object"))
    }

    #[test]
    fn happy_path_uses_six_wide_numbers() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("notes.txt"), "alpha\nbeta\ngamma\n").expect("write");
        let result = run(dir.path(), json!({"path": "notes.txt"}));
        assert!(!result.is_error);
        assert_eq!(result.content, "     1\talpha\n     2\tbeta\n     3\tgamma");
    }

    #[test]
    fn paging_reports_continuation() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("notes.txt"), "alpha\nbeta\ngamma\n").expect("write");
        let result = run(
            dir.path(),
            json!({"path": "notes.txt", "offset": 2, "limit": 1}),
        );
        assert!(result.content.starts_with("     2\tbeta"));
        assert!(result.content.contains("Showing lines 2-2 of 3"));
        assert!(result.content.contains("Use offset=3 to continue reading."));
    }

    #[test]
    fn offset_past_end_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("f.txt"), "one\ntwo").expect("write");
        let result = run(dir.path(), json!({"path": "f.txt", "offset": 9}));
        assert_eq!(
            result.content,
            "(offset 9 is past the end of the file: 2 lines total)"
        );
    }

    #[test]
    fn non_ascii_is_counted_by_char() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("u.txt"), "第一行\n第二行\n").expect("write");
        let result = run(dir.path(), json!({"path": "u.txt"}));
        assert_eq!(result.content, "     1\t第一行\n     2\t第二行");
    }

    #[test]
    fn default_limit_is_two_thousand_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let content = (0..2100)
            .map(|index| format!("x{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("long.txt"), content).expect("write");
        let result = run(dir.path(), json!({"path": "long.txt"}));
        assert!(!result.is_error);
        assert!(result.content.contains("Showing lines 1-2000 of 2100"));
        assert!(
            result
                .content
                .contains("Use offset=2001 to continue reading.")
        );
    }

    #[test]
    fn missing_file_is_plain_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = run(dir.path(), json!({"path": "absent.txt"}));
        assert!(!result.is_error);
        assert_eq!(result.content, "Error: File not found: absent.txt");
    }

    #[test]
    fn binary_files_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("blob.bin"), [b'a', 0, b'b']).expect("write");
        let result = run(dir.path(), json!({"path": "blob.bin"}));
        assert!(result.is_error);
        assert!(result.content.contains("binary"));

        std::fs::write(dir.path().join("utf16.txt"), [0xff, 0xfe, b'h', 0, b'i', 0])
            .expect("write");
        let result = run(dir.path(), json!({"path": "utf16.txt"}));
        assert!(result.is_error);
        assert!(result.content.contains("binary"));
    }

    #[test]
    fn oversized_file_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("big.txt"), "x".repeat(128)).expect("write");
        let mut toolbox = BuiltinToolbox::new(dir.path().display().to_string());
        toolbox.set_max_read_size(32);
        let result = read_file(
            &toolbox,
            json!({"path": "big.txt"}).as_object().expect("object"),
        );
        assert!(result.is_error);
        assert!(result.content.contains("too large"));
    }

    #[test]
    fn directory_returns_entries_with_slash_suffix() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.txt"), "a").expect("write");
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        let result = run(dir.path(), json!({"path": "."}));
        assert!(!result.is_error);
        assert_eq!(result.content, "Directory: . (2 entries)\n  a.txt\n  sub/");
    }

    #[test]
    fn byte_budget_truncates_with_hint() {
        let content = (0..3000)
            .map(|index| format!("line {index} {}", "x".repeat(30)))
            .collect::<Vec<_>>()
            .join("\n");
        let output = format_read_output(&content, 1, 2000, false);
        assert!(output.contains("Truncated by byte budget."));
        assert!(output.len() < MAX_READ_OUTPUT_BYTES + 200);
    }

    #[test]
    fn long_lines_are_truncated_to_two_thousand_runes() {
        let line = "界".repeat(2500);
        let output = format_read_output(&line, 1, 1, false);
        assert!(output.contains("..."));
        let kept: String = output.chars().skip(7).collect();
        assert_eq!(
            kept.chars().filter(|ch| *ch == '界').count(),
            MAX_READ_LINE_LENGTH
        );
    }

    #[test]
    fn hashline_prefixes_anchor_and_keeps_full_line() {
        let output = format_read_output("hello", 1, 1, true);
        assert!(output.starts_with("1:"));
        assert!(output.ends_with("|hello"));
    }

    #[test]
    fn split_lines_matches_python_boundaries() {
        assert_eq!(split_lines("a\r\nb\rc\nd"), vec!["a", "b", "c", "d"]);
        assert_eq!(split_lines("a\u{2028}b"), vec!["a", "b"]);
        assert!(split_lines("").is_empty());
        assert_eq!(split_lines("a\n"), vec!["a"]);
    }
}
