//! `write_file`: sandboxed, parent-creating, atomic writes.
//!
//! Trace: RT-07. Parity: `tools/src/aden_tools/file_ops.py::write_file`, via
//! `go_hive/internal/tools/builtin/write.go`.
//!
//! Existing files must have been read first and must still match that read
//! (the stale-edit guard); brand-new paths skip the guard. The write goes
//! through a temporary file and rename, so a failure never leaves a
//! half-written target.

use serde_json::{Map, Value, json};

use super::args::string_arg;
use super::file_state::Freshness;
use super::paths;
use super::{BuiltinResult, BuiltinToolbox};
use crate::tool::Tool;

/// `write_file` definition.
pub fn write_file_definition() -> Tool {
    Tool::new(
        "write_file",
        "Create or overwrite a file with the given content. Parent directories are created automatically. Use this instead of \
`cat > file` or shell redirects. For targeted edits in an existing file, prefer edit_file (this tool overwrites the whole file). \
Existing files require a recent read_file call first; brand-new files don't.",
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File path to write. Relative paths anchor to the agent's home; absolute paths used verbatim. System and credential paths are denied.",
                },
                "content": {
                    "type": "string",
                    "description": "Complete file content to write.",
                },
            },
            "required": ["path", "content"],
        }),
    )
}

/// Run `write_file`.
pub fn write_file(toolbox: &BuiltinToolbox, input: &Map<String, Value>) -> BuiltinResult {
    let Some(raw) = string_arg(input, "path").filter(|path| !path.trim().is_empty()) else {
        return BuiltinResult::error("write_file: path is required");
    };
    let Some(content) = input.get("content") else {
        return BuiltinResult::error("write_file: content is required");
    };
    let Some(content) = content.as_str() else {
        return BuiltinResult::error("write_file: content must be a string");
    };

    let root = match toolbox.root_path() {
        Ok(root) => root,
        Err(error) => return BuiltinResult::error(error.to_string()),
    };
    let safe_roots = toolbox.safe_write_roots();
    let path = match paths::resolve_write_path(&root, raw, safe_roots) {
        Ok(path) => path,
        // Parity: file_ops.py returns its policy message as plain text.
        Err(error) => return BuiltinResult::text(format!("Error: {error}")),
    };

    let existed = match std::fs::metadata(&path) {
        Ok(metadata) => {
            if metadata.is_dir() {
                return BuiltinResult::text(format!("Error writing file: {raw} is a directory"));
            }
            if metadata.is_file() {
                // Parity: file_ops.py::write_file refuses to clobber an existing
                // file that was never read, or that changed since the recorded
                // read. Both refusals are plain text (no error marker).
                match toolbox.read_state().check_fresh(&path) {
                    Freshness::Unread => {
                        return BuiltinResult::text(format!(
                            "Refusing to overwrite '{raw}': call read_file('{raw}') first so the harness can track its state before you replace it. If you intend to discard the current contents, read it first to acknowledge what you are overwriting."
                        ));
                    }
                    Freshness::Stale(detail) => {
                        return BuiltinResult::text(format!(
                            "Refusing to overwrite '{raw}': {detail}. Re-read the file with read_file before writing."
                        ));
                    }
                    Freshness::Fresh => true,
                }
            } else {
                false
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return BuiltinResult::error(format!("write_file: cannot stat {raw}: {error}"));
        }
    };

    if let Err(error) =
        hive_foundation::atomicfs::write_file(&path, content.as_bytes(), Some(0o644))
    {
        return BuiltinResult::error(format!("write_file: {error}"));
    }
    // Record the post-write state so a later write/edit in the same turn does
    // not trip the guard against the file this call just created or replaced.
    toolbox.read_state().record_read(&path, content.as_bytes());

    let line_count = content.matches('\n').count()
        + usize::from(!content.is_empty() && !content.ends_with('\n'));
    let action = if existed { "Updated" } else { "Created" };
    BuiltinResult::text(format!(
        "{action} {raw} ({} bytes, {line_count} lines)",
        format_thousands(content.len())
    ))
}

/// Render an integer with Python's `{:,}` thousands separators.
pub fn format_thousands(value: usize) -> String {
    let digits = value.to_string();
    if digits.len() <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let lead = digits.len() % 3;
    if lead > 0 {
        out.push_str(&digits[..lead]);
    }
    for index in (lead..digits.len()).step_by(3) {
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&digits[index..index + 3]);
    }
    out
}

#[cfg(test)]
mod tests {
    // Parity: file_ops.py::write_file and builtin/write.go.
    use super::*;
    use crate::builtin::read::read_file;
    use std::path::Path;

    fn toolbox(dir: &Path) -> BuiltinToolbox {
        BuiltinToolbox::new(dir.display().to_string())
    }

    #[test]
    fn creates_parents_and_replaces_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let toolbox = toolbox(dir.path());
        let result = write_file(
            &toolbox,
            json!({"path": "nested/deep/file.txt", "content": "hello world\n"})
                .as_object()
                .expect("object"),
        );
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("nested/deep/file.txt")).expect("read"),
            "hello world\n"
        );
        // The write recorded its own state, so a second write is allowed.
        let result = write_file(
            &toolbox,
            json!({"path": "nested/deep/file.txt", "content": "replaced"})
                .as_object()
                .expect("object"),
        );
        assert!(!result.is_error);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("nested/deep/file.txt")).expect("read"),
            "replaced"
        );
    }

    #[test]
    fn success_text_matches_upstream_shape() {
        let dir = tempfile::tempdir().expect("tempdir");
        let toolbox = toolbox(dir.path());
        let result = write_file(
            &toolbox,
            json!({"path": "small.txt", "content": "one\ntwo\n"})
                .as_object()
                .expect("object"),
        );
        assert_eq!(result.content, "Created small.txt (8 bytes, 2 lines)");
        let result = write_file(
            &toolbox,
            json!({"path": "small.txt", "content": "one\ntwo\n"})
                .as_object()
                .expect("object"),
        );
        assert_eq!(result.content, "Updated small.txt (8 bytes, 2 lines)");
    }

    #[test]
    fn empty_content_creates_an_empty_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let toolbox = toolbox(dir.path());
        let result = write_file(
            &toolbox,
            json!({"path": "empty.txt", "content": ""})
                .as_object()
                .expect("object"),
        );
        assert_eq!(result.content, "Created empty.txt (0 bytes, 0 lines)");
        assert_eq!(
            std::fs::read(dir.path().join("empty.txt")).expect("read"),
            b""
        );
    }

    #[test]
    fn unread_existing_file_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("existing.txt"), "old").expect("write");
        let toolbox = toolbox(dir.path());
        let result = write_file(
            &toolbox,
            json!({"path": "existing.txt", "content": "new"})
                .as_object()
                .expect("object"),
        );
        assert!(!result.is_error);
        assert!(
            result
                .content
                .starts_with("Refusing to overwrite 'existing.txt': call read_file(")
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("existing.txt")).expect("read"),
            "old"
        );
    }

    #[test]
    fn read_then_external_change_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("guarded.txt"), "old").expect("write");
        let toolbox = toolbox(dir.path());
        let read = read_file(
            &toolbox,
            json!({"path": "guarded.txt"}).as_object().expect("object"),
        );
        assert!(!read.is_error);
        std::fs::write(dir.path().join("guarded.txt"), "changed externally").expect("external");
        let result = write_file(
            &toolbox,
            json!({"path": "guarded.txt", "content": "mine"})
                .as_object()
                .expect("object"),
        );
        assert!(!result.is_error);
        assert!(
            result
                .content
                .starts_with("Refusing to overwrite 'guarded.txt':")
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("guarded.txt")).expect("read"),
            "changed externally"
        );
    }

    #[test]
    fn non_ascii_paths_and_content_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let toolbox = toolbox(dir.path());
        let result = write_file(
            &toolbox,
            json!({"path": "目录/文件.txt", "content": "值\n"})
                .as_object()
                .expect("object"),
        );
        assert_eq!(result.content, "Created 目录/文件.txt (4 bytes, 1 lines)");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("目录/文件.txt")).expect("read"),
            "值\n"
        );
    }

    #[test]
    fn directory_target_is_refused_with_plain_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("folder")).expect("mkdir");
        let toolbox = toolbox(dir.path());
        let result = write_file(
            &toolbox,
            json!({"path": "folder", "content": "x"})
                .as_object()
                .expect("object"),
        );
        assert_eq!(result.content, "Error writing file: folder is a directory");
    }

    #[test]
    fn required_arguments_are_checked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let toolbox = toolbox(dir.path());
        assert_eq!(
            write_file(&toolbox, &Map::new()).content,
            "write_file: path is required"
        );
        let mut input = Map::new();
        input.insert("path".into(), json!("x.txt"));
        assert_eq!(
            write_file(&toolbox, &input).content,
            "write_file: content is required"
        );
        input.insert("content".into(), json!(1));
        assert_eq!(
            write_file(&toolbox, &input).content,
            "write_file: content must be a string"
        );
    }

    #[test]
    fn thousands_separator_matches_python() {
        assert_eq!(format_thousands(0), "0");
        assert_eq!(format_thousands(999), "999");
        assert_eq!(format_thousands(1000), "1,000");
        assert_eq!(format_thousands(1234567), "1,234,567");
    }
}
