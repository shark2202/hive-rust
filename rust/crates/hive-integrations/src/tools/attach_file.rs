//! Attach-file tool: surface local files as content blocks and chips.
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/attach_file_tool/attach_file_tool.py`
//! (`attach_file`). Contract: `contracts/integration-tools.json` module
//! `attach_file_tool`. Shared helpers: `aden_tools/utils/attachments.py`
//! (`TEXT_EXT_TO_MIME`, `looks_like_text`).
//!
//! Parity: the candidate order (absolute → `session_cwd` →
//! `$HIVE_STORAGE_PATH` → process CWD), the 10-path cap, the per-file byte cap
//! (`max_bytes_mb`, `int()`-truncated and floored at 1), the binary-preview
//! map, the text-format allowlist + UTF-8 sniff fallback, the 8 KiB inline
//! preview cap, the latin-1 fallback, and the upstream result shape: a JSON
//! summary `TextContent` followed by one `ImageContent`/`TextContent` per
//! previewable file (`blob` files only appear in the summary).
//!
//! R-016 hardening: the upstream tool accepts any absolute path. This port
//! keeps that behaviour, but a *relative* candidate must canonicalise inside
//! its base directory (`session_cwd`, `$HIVE_STORAGE_PATH`, or the CWD), so a
//! `..`/symlink escape cannot borrow the caller's base to read outside it.
//! Every resolved path is canonicalised before being reported.
//!
//! Known differences: Rust `io::Error` text differs from Python `OSError` text
//! in the `stat failed:` / `read failed:` branches (ADR-003 does not treat
//! library messages as a byte contract).

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef};
use crate::tools::ToolFuture;
use crate::tools::pyjson;

/// Upstream module name.
pub const MODULE: &str = "attach_file_tool";
/// Upstream per-call path cap.
pub const MAX_PATHS: usize = 10;
/// Upstream default per-file cap (MiB).
pub const DEFAULT_MAX_BYTES_MB: f64 = 25.0;
/// Inline-text cap; the full file is always on disk.
pub const TEXT_INLINE_CAP_BYTES: usize = 8 * 1024;

const TRUNCATION_NOTICE: &str = "\n\n…[preview truncated at 8192 bytes — download the full file via the chip, or read it with a terminal tool]";

/// Binary formats the LLM consumes directly (`(kind, mime)`).
fn binary_preview(ext: &str) -> Option<(&'static str, &'static str)> {
    Some(match ext {
        ".pdf" => ("pdf", "application/pdf"),
        ".png" => ("image", "image/png"),
        ".jpg" | ".jpeg" => ("image", "image/jpeg"),
        ".webp" => ("image", "image/webp"),
        ".gif" => ("image", "image/gif"),
        _ => return None,
    })
}

/// Shared `TEXT_EXT_TO_MIME` allowlist.
fn text_mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".md" => "text/markdown",
        ".txt" => "text/plain",
        ".csv" => "text/csv",
        ".tsv" => "text/tab-separated-values",
        ".json" => "application/json",
        ".jsonl" => "application/x-ndjson",
        ".yaml" | ".yml" => "application/yaml",
        ".toml" => "application/toml",
        ".xml" => "application/xml",
        ".html" | ".htm" => "text/html",
        ".svg" => "image/svg+xml",
        ".css" => "text/css",
        ".scss" => "text/x-scss",
        ".js" | ".jsx" | ".mjs" => "text/javascript",
        ".ts" | ".tsx" => "text/x-typescript",
        ".py" => "text/x-python",
        ".rb" => "text/x-ruby",
        ".go" => "text/x-go",
        ".rs" => "text/x-rust",
        ".java" => "text/x-java",
        ".kt" => "text/x-kotlin",
        ".swift" => "text/x-swift",
        ".c" | ".h" => "text/x-c",
        ".cpp" | ".cc" | ".hpp" => "text/x-c++",
        ".cs" => "text/x-csharp",
        ".sh" | ".bash" | ".zsh" | ".fish" => "text/x-shellscript",
        ".sql" => "application/sql",
        ".ini" | ".cfg" => "text/x-ini",
        ".conf" => "text/x-conf",
        ".log" => "text/plain",
        ".rst" => "text/x-rst",
        ".tex" => "text/x-tex",
        _ => return None,
    })
}

/// `looks_like_text`: no NUL byte and valid UTF-8 over the first 4 KiB.
fn looks_like_text(sample: &[u8]) -> bool {
    !sample.contains(&0) && std::str::from_utf8(sample).is_ok()
}

/// `_classify_file`: returns `(kind, mime)`.
fn classify_file(ext: &str, raw: &[u8]) -> (&'static str, &'static str) {
    if let Some((kind, mime)) = binary_preview(ext) {
        return (kind, mime);
    }
    if let Some(mime) = text_mime(ext) {
        return ("text", mime);
    }
    let sample = &raw[..raw.len().min(4096)];
    if looks_like_text(sample) {
        ("text", "text/plain")
    } else {
        ("blob", "application/octet-stream")
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// True when `candidate` canonicalises inside `base` (R-016 traversal check).
fn within_base(candidate: &Path, base: &Path) -> bool {
    match (candidate.canonicalize(), base.canonicalize()) {
        (Ok(candidate), Ok(base)) => candidate.starts_with(&base),
        _ => false,
    }
}

/// `_resolve_path`: first existing regular file in upstream candidate order.
fn resolve_path(raw: &str, session_cwd: Option<&str>) -> Option<PathBuf> {
    let direct = Path::new(raw);
    let mut candidates: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    if direct.is_absolute() {
        candidates.push((direct.to_path_buf(), None));
    } else {
        if let Some(cwd) = session_cwd.filter(|value| !value.is_empty()) {
            let base = PathBuf::from(cwd);
            candidates.push((base.join(raw), Some(base)));
        }
        if let Some(storage) = env_nonempty("HIVE_STORAGE_PATH") {
            let base = PathBuf::from(storage);
            candidates.push((base.join(raw), Some(base)));
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push((cwd.join(raw), Some(cwd)));
        }
    }
    for (candidate, base) in candidates {
        if !candidate.is_file() {
            continue;
        }
        if let Some(base) = base
            && !within_base(&candidate, &base)
        {
            continue;
        }
        return candidate.canonicalize().ok();
    }
    None
}

fn max_bytes_mb(args: &Map<String, Value>) -> f64 {
    match args.get("max_bytes_mb") {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(DEFAULT_MAX_BYTES_MB),
        Some(Value::String(text)) => text.parse().unwrap_or(DEFAULT_MAX_BYTES_MB),
        _ => DEFAULT_MAX_BYTES_MB,
    }
}

/// Python `str(value)` for the `paths` list projection.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

/// Python `type(value).__name__` for the invalid-`paths` message.
fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_i64() || number.is_u64() => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn text_block(text: impl Into<String>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn image_block(data: String, mime: &str) -> Value {
    json!({"type": "image", "data": data, "mimeType": mime})
}

fn summary(payload: &Value) -> Value {
    text_block(pyjson::dumps(payload))
}

fn error_result(message: impl Into<String>) -> Value {
    Value::Array(vec![summary(
        &json!({"attached": [], "errors": [{"error": message.into()}]}),
    )])
}

/// `attach_file` implementation (public for the behaviour tests).
pub fn attach(args: &Map<String, Value>) -> Value {
    let paths_list: Vec<String> = match args.get("paths") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items.iter().map(py_str).collect(),
        Some(other) => {
            return error_result(format!(
                "paths must be a string or list, got {}",
                py_type_name(other)
            ));
        }
        None => return error_result("paths must be a string or list, got NoneType"),
    };

    if paths_list.len() > MAX_PATHS {
        return error_result(format!(
            "Too many paths: {} provided, max {MAX_PATHS} per call.",
            paths_list.len()
        ));
    }

    let max_bytes = ((max_bytes_mb(args) * 1024.0 * 1024.0) as i64).max(1);
    let session_cwd = args.get("session_cwd").and_then(Value::as_str);

    let mut attached: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut blocks: Vec<Value> = Vec::new();

    for raw_path in &paths_list {
        let Some(resolved) = resolve_path(raw_path, session_cwd) else {
            errors.push(json!({"path": raw_path, "error": "file not found"}));
            continue;
        };
        let metadata = match std::fs::metadata(&resolved) {
            Ok(metadata) => metadata,
            Err(error) => {
                errors.push(json!({
                    "path": raw_path,
                    "error": format!("stat failed: {error}"),
                }));
                continue;
            }
        };
        let size = metadata.len();
        if size > max_bytes as u64 {
            errors.push(json!({
                "path": raw_path,
                "error": format!(
                    "file exceeds max_bytes ({size} > {max_bytes}); raise max_bytes_mb or shrink the file."
                ),
            }));
            continue;
        }
        let raw_bytes = match std::fs::read(&resolved) {
            Ok(bytes) => bytes,
            Err(error) => {
                errors.push(json!({
                    "path": raw_path,
                    "error": format!("read failed: {error}"),
                }));
                continue;
            }
        };

        let ext = resolved
            .extension()
            .map_or_else(String::new, |value| format!(".{}", value.to_string_lossy()))
            .to_lowercase();
        let (kind, mime) = classify_file(&ext, &raw_bytes);
        let filename = resolved
            .file_name()
            .map_or_else(String::new, |value| value.to_string_lossy().into_owned());

        let inline_block = match kind {
            "text" => {
                let mut text_body = match std::str::from_utf8(&raw_bytes) {
                    Ok(text) => text.to_string(),
                    // Python decodes latin-1 with errors="replace"; every byte
                    // maps to the same code point, so no replacement occurs.
                    Err(_) => raw_bytes.iter().map(|byte| char::from(*byte)).collect(),
                };
                if raw_bytes.len() > TEXT_INLINE_CAP_BYTES {
                    let preview: String = text_body.chars().take(TEXT_INLINE_CAP_BYTES).collect();
                    text_body = format!("{preview}{TRUNCATION_NOTICE}");
                }
                Some(text_block(format!(
                    "[attached {filename} ({mime})]\n\n{text_body}"
                )))
            }
            "pdf" | "image" => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);
                Some(image_block(encoded, mime))
            }
            _ => None,
        };

        attached.push(json!({
            "path": raw_path,
            "resolved": resolved.to_string_lossy(),
            "kind": kind,
            "mime": mime,
            "bytes": size,
            "filename": filename,
        }));
        if let Some(block) = inline_block {
            blocks.push(block);
        }
    }

    let payload = json!({"attached": attached, "errors": errors});
    let mut output = vec![summary(&payload)];
    output.extend(blocks);
    Value::Array(output)
}

fn handler(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move { attach(&args) })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(
        ToolDef::new(
            MODULE,
            "attach_file",
            "Surface one or more local files to the user as clickable chips in chat. **Any file type is accepted.**",
            vec![
                ParamDef::required("paths", "string"),
                ParamDef::optional("max_bytes_mb", "number", json!(DEFAULT_MAX_BYTES_MB)),
                ParamDef::optional("session_cwd", "string", Value::Null),
            ],
        ),
        handler,
    )]
}
