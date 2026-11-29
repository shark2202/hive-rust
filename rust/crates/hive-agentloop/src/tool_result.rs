//! Tool-result spillover and context-budget truncation.
//!
//! Parity: `framework/agent_loop/internals/tool_result_handler.py`
//! (`truncate_tool_result`, `extract_json_metadata`, `build_json_preview`,
//! `restore_spill_counter`) and `agent_loop.py::_next_spill_filename`.
//!
//! Small results pass through unchanged (no trailer — the poison pattern);
//! large results get a prose header plus a sample preview and, when a
//! spillover directory is configured, a full on-disk copy.

use std::path::Path;

use hive_llm::ToolResult;
use serde_json::Value;

/// Default preview ceiling for spilled results.
const SPILL_PREVIEW_CAP: usize = 5_000;
/// Arrays longer than this are truncated in previews.
const LARGE_ARRAY_THRESHOLD: usize = 10;

/// Monotonic spill filename (`{short}_{counter}.txt`).
///
/// Parity: `AgentLoop._next_spill_filename`.
pub fn next_spill_filename(tool_name: &str, counter: u64) -> String {
    let short = tool_name
        .strip_prefix("tool_")
        .or_else(|| tool_name.strip_prefix("mcp_"))
        .unwrap_or(tool_name);
    format!("{short}_{counter}.txt")
}

/// Highest spill counter already on disk (0 when none).
///
/// Parity: `tool_result_handler.py::restore_spill_counter`.
pub fn restore_spill_counter(spillover_dir: Option<&str>) -> u64 {
    let Some(dir) = spillover_dir else {
        return 0;
    };
    let path = Path::new(dir);
    if !path.is_dir() {
        return 0;
    }
    let pattern = regex::Regex::new(r"_(\d+)\.txt$").expect("static regex");
    let mut max = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            if !entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
            {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(captures) = pattern.captures(&name)
                && let Some(found) = captures.get(1)
                && let Ok(number) = found.as_str().parse::<u64>()
            {
                max = max.max(number);
            }
        }
    }
    max
}

/// Persist a tool result and shape the LLM-visible content.
///
/// `spill_filename` is only used when `spillover_dir` is set (the caller
/// computes it with [`next_spill_filename`]).
///
/// Parity: `tool_result_handler.py::truncate_tool_result`.
pub fn truncate_tool_result(
    result: ToolResult,
    tool_name: &str,
    max_tool_result_chars: i64,
    spillover_dir: Option<&str>,
    spill_filename: Option<&str>,
) -> ToolResult {
    let limit = max_tool_result_chars;
    if result.is_error {
        return result;
    }
    let content_len = result.content.chars().count() as i64;

    if let Some(dir) = spillover_dir {
        let path = Path::new(dir);
        if std::fs::create_dir_all(path).is_err() {
            return result;
        }
        let filename = spill_filename
            .map(str::to_string)
            .unwrap_or_else(|| next_spill_filename(tool_name, 1));
        let parsed: Option<Value> = serde_json::from_str(&result.content).ok();
        let write_content = match &parsed {
            Some(value) => {
                serde_json::to_string_pretty(value).unwrap_or_else(|_| result.content.clone())
            }
            None => result.content.clone(),
        };
        let file_path = path.join(&filename);
        if std::fs::write(&file_path, write_content.as_bytes()).is_err() {
            return result;
        }
        let abs_path = std::fs::canonicalize(&file_path)
            .unwrap_or(file_path)
            .to_string_lossy()
            .into_owned();

        let mut output = ToolResult {
            spillover_path: Some(abs_path.clone()),
            ..result.clone()
        };

        if limit > 0 && content_len > limit {
            let mut metadata = String::new();
            let mut smart_preview: Option<String> = None;
            if let Some(value) = &parsed {
                metadata = extract_json_metadata(value);
                smart_preview = build_json_preview(value, SPILL_PREVIEW_CAP);
            }
            let preview = smart_preview.unwrap_or_else(|| {
                format!(
                    "{}…",
                    result
                        .content
                        .chars()
                        .take(SPILL_PREVIEW_CAP)
                        .collect::<String>()
                )
            });
            let mut header = format!(
                "Tool `{tool_name}` returned {} characters (too large for context). Full result at: {abs_path}\nFor targeted lookup, run `grep -nE \"<pattern>\" \"{abs_path}\"` via terminal_exec.\n",
                comma_group(content_len)
            );
            if !metadata.is_empty() {
                header.push_str(&format!("\nData structure:\n{metadata}\n"));
            }
            header.push_str("\nWARNING: the preview below is a SAMPLE only — do NOT draw counts, totals, or conclusions from it.");
            output.content = format!("{header}\n\nPreview (truncated):\n{preview}");
        }
        return output;
    }

    // No spillover dir — truncate in place if needed.
    if limit > 0 && content_len > limit {
        let preview_cap = (limit - 500).max(limit / 2).min(5_000) as usize;
        let parsed: Option<Value> = serde_json::from_str(&result.content).ok();
        let mut metadata = String::new();
        let mut smart_preview: Option<String> = None;
        if let Some(value) = &parsed {
            metadata = extract_json_metadata(value);
            smart_preview = build_json_preview(value, preview_cap);
        }
        let preview = smart_preview.unwrap_or_else(|| {
            format!(
                "{}…",
                result.content.chars().take(preview_cap).collect::<String>()
            )
        });
        let mut header = format!(
            "Tool `{tool_name}` returned {} characters (truncated to fit context budget — no spillover dir configured).",
            comma_group(content_len)
        );
        if !metadata.is_empty() {
            header.push_str(&format!("\n\nData structure:\n{metadata}"));
        }
        header.push_str("\n\nWARNING: the preview below is a SAMPLE only — do NOT draw counts, totals, or conclusions from it.");
        let mut output = result;
        output.content = format!("{header}\n\n{preview}");
        return output;
    }

    result
}

/// Concise structural summary of parsed JSON.
///
/// Parity: `tool_result_handler.py::extract_json_metadata`.
pub fn extract_json_metadata(parsed: &Value) -> String {
    extract_json_metadata_at(parsed, 0, 3)
}

fn extract_json_metadata_at(parsed: &Value, depth: usize, max_depth: usize) -> String {
    if depth >= max_depth {
        return match parsed {
            Value::Object(map) => format!("dict with {} keys", map.len()),
            Value::Array(items) => format!("list of {} items", items.len()),
            other => py_type_name(other).to_string(),
        };
    }
    match parsed {
        Value::Object(map) => {
            if map.is_empty() {
                return "empty dict".to_string();
            }
            let indent = "  ".repeat(depth + 1);
            let mut lines = Vec::new();
            for (key, value) in map.iter().take(20) {
                match value {
                    Value::Array(items) => {
                        let mut line = format!("{indent}\"{key}\": list of {} items", items.len());
                        if let Some(first) = items.first() {
                            match first {
                                Value::Object(sample) => {
                                    let keys: Vec<&String> = sample.keys().take(10).collect();
                                    line.push_str(&format!(
                                        " (each item: dict with keys {})",
                                        py_list_repr(&keys)
                                    ));
                                }
                                Value::Array(sample) => {
                                    line.push_str(&format!(
                                        " (each item: list of {} elements)",
                                        sample.len()
                                    ));
                                }
                                _ => {}
                            }
                        }
                        lines.push(line);
                    }
                    Value::Object(_) => {
                        let child = extract_json_metadata_at(value, depth + 1, max_depth);
                        lines.push(format!("{indent}\"{key}\": {child}"));
                    }
                    other => lines.push(format!("{indent}\"{key}\": {}", py_type_name(other))),
                }
            }
            if map.len() > 20 {
                lines.push(format!("{indent}... and {} more keys", map.len() - 20));
            }
            lines.join("\n")
        }
        Value::Array(items) => {
            if items.is_empty() {
                return "empty list".to_string();
            }
            let mut description = format!("list of {} items", items.len());
            if let Some(first) = items.first() {
                match first {
                    Value::Object(sample) => {
                        let keys: Vec<&String> = sample.keys().take(10).collect();
                        description.push_str(&format!(
                            " (each item: dict with keys {})",
                            py_list_repr(&keys)
                        ));
                    }
                    Value::Array(sample) => {
                        description
                            .push_str(&format!(" (each item: list of {} elements)", sample.len()));
                    }
                    _ => {}
                }
            }
            description
        }
        _ => String::new(),
    }
}

/// Smart preview of parsed JSON, truncating large arrays.
///
/// Returns `None` when no large arrays exist (caller slices raw text).
///
/// Parity: `tool_result_handler.py::build_json_preview`.
pub fn build_json_preview(parsed: &Value, max_chars: usize) -> Option<String> {
    let (preview, truncated) = truncate_arrays(parsed);
    if !truncated {
        return None;
    }
    let mut result = serde_json::to_string_pretty(&preview).ok()?;
    if result.chars().count() > max_chars {
        let minimal = minimal_arrays(parsed);
        result = serde_json::to_string_pretty(&minimal).ok()?;
        if result.chars().count() > max_chars {
            result = format!("{}…", result.chars().take(max_chars).collect::<String>());
        }
    }
    Some(result)
}

fn truncate_arrays(value: &Value) -> (Value, bool) {
    match value {
        Value::Array(items) if items.len() > LARGE_ARRAY_THRESHOLD => {
            let total = items.len();
            let mut out: Vec<Value> = items.iter().take(3).cloned().collect();
            out.push(Value::String(format!(
                "... ({} more items omitted, {total} total) ...",
                total - 4
            )));
            out.push(items.last().cloned().unwrap_or(Value::Null));
            (Value::Array(out), true)
        }
        Value::Object(map) => {
            let mut changed = false;
            let mut out = serde_json::Map::new();
            for (key, value) in map {
                let (child, did) = truncate_arrays(value);
                if did {
                    changed = true;
                }
                out.insert(key.clone(), child);
            }
            if changed {
                (Value::Object(out), true)
            } else {
                (value.clone(), false)
            }
        }
        other => (other.clone(), false),
    }
}

fn minimal_arrays(value: &Value) -> Value {
    match value {
        Value::Array(items) if items.len() > LARGE_ARRAY_THRESHOLD => {
            let total = items.len();
            let mut out: Vec<Value> = items.iter().take(1).cloned().collect();
            out.push(Value::String(format!(
                "... ({} more items omitted, {total} total) ...",
                total - 1
            )));
            Value::Array(out)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), minimal_arrays(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_f64() {
                "float"
            } else {
                "int"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn py_list_repr(items: &[&String]) -> String {
    let rendered: Vec<String> = items.iter().map(|item| format!("'{item}'")).collect();
    format!("[{}]", rendered.join(", "))
}

fn comma_group(value: i64) -> String {
    crate::compaction::comma_group(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn result(content: &str) -> ToolResult {
        ToolResult {
            tool_use_id: "t1".into(),
            content: content.into(),
            ..ToolResult::default()
        }
    }

    // Parity: tool_result_handler.py::truncate_tool_result small results
    #[test]
    fn small_results_pass_through_unchanged() {
        let output = truncate_tool_result(result("short"), "search", 30_000, None, None);
        assert_eq!(output.content, "short");
        assert!(output.spillover_path.is_none());
    }

    #[test]
    fn errors_pass_through() {
        let mut input = result(&"x".repeat(100));
        input.is_error = true;
        let output = truncate_tool_result(input, "search", 10, None, None);
        assert_eq!(output.content, "x".repeat(100));
    }

    #[test]
    fn spill_dir_writes_full_content_and_sets_path() {
        let dir = tempfile::tempdir().unwrap();
        let output = truncate_tool_result(
            result("small"),
            "terminal_exec",
            30_000,
            Some(dir.path().to_str().unwrap()),
            Some("terminal_exec_1.txt"),
        );
        assert_eq!(output.content, "small");
        assert!(output.spillover_path.is_some());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("terminal_exec_1.txt")).unwrap(),
            "small"
        );
    }

    #[test]
    fn large_spilled_result_gets_preview_and_recovery_hint() {
        let dir = tempfile::tempdir().unwrap();
        let content = json!({"items": (0..50).collect::<Vec<i32>>()}).to_string();
        let output = truncate_tool_result(
            result(&content),
            "terminal_exec",
            100,
            Some(dir.path().to_str().unwrap()),
            Some("terminal_exec_2.txt"),
        );
        assert!(output.content.contains("too large for context"));
        assert!(output.content.contains("Full result at:"));
        assert!(output.content.contains("grep -nE"));
        assert!(
            output
                .content
                .contains("WARNING: the preview below is a SAMPLE only")
        );
        assert!(output.content.contains("more items omitted"));
        assert!(output.spillover_path.is_some());
    }

    #[test]
    fn in_place_truncation_without_spill_dir() {
        let output = truncate_tool_result(result(&"a".repeat(1_000)), "search", 100, None, None);
        assert!(output.content.contains("no spillover dir configured"));
        assert!(output.content.contains("SAMPLE only"));
        assert!(output.spillover_path.is_none());
    }

    // Parity: tool_result_handler.py::extract_json_metadata
    #[test]
    fn metadata_reports_keys_types_and_lengths() {
        let value = json!({
            "query": "rust",
            "results": [{"title": "a"}, {"title": "b"}],
            "count": 3,
            "nested": {"ok": true},
            "missing": null
        });
        let metadata = extract_json_metadata(&value);
        assert!(metadata.contains("\"query\": str"));
        assert!(metadata.contains("\"results\": list of 2 items"));
        assert!(metadata.contains("each item: dict with keys ['title']"));
        assert!(metadata.contains("\"count\": int"));
        assert!(metadata.contains("\"ok\": bool"));
        assert!(metadata.contains("\"missing\": NoneType"));
    }

    #[test]
    fn metadata_scalars_are_empty() {
        assert_eq!(extract_json_metadata(&json!(5)), "");
        assert_eq!(extract_json_metadata(&json!("text")), "");
        assert_eq!(extract_json_metadata(&json!({})), "empty dict");
        assert_eq!(extract_json_metadata(&json!([])), "empty list");
    }

    // Parity: tool_result_handler.py::build_json_preview
    #[test]
    fn preview_truncates_large_arrays() {
        let value = json!({"items": (0..50).collect::<Vec<i32>>()});
        let preview = build_json_preview(&value, 5_000).unwrap();
        assert!(preview.contains("... (46 more items omitted, 50 total) ..."));
        assert!(preview.contains("0"));
        assert!(preview.contains("49"));
    }

    #[test]
    fn preview_returns_none_without_large_arrays() {
        assert!(build_json_preview(&json!({"a": [1, 2, 3]}), 5_000).is_none());
        assert!(build_json_preview(&json!({"a": 1}), 5_000).is_none());
    }

    #[test]
    fn preview_falls_back_to_one_item_then_clips() {
        let big: Vec<String> = (0..20)
            .map(|index| "x".repeat(100) + &index.to_string())
            .collect();
        let preview = build_json_preview(&json!({"items": big}), 20).unwrap();
        assert!(preview.chars().count() <= 21);
        assert!(preview.ends_with('…'));
    }

    // Parity: tool_result_handler.py::restore_spill_counter
    #[test]
    fn spill_counter_scans_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("terminal_exec_3.txt"), "x").unwrap();
        std::fs::write(dir.path().join("web_scrape_7.txt"), "x").unwrap();
        std::fs::write(dir.path().join("not-a-spill.txt"), "x").unwrap();
        assert_eq!(restore_spill_counter(Some(dir.path().to_str().unwrap())), 7);
        assert_eq!(restore_spill_counter(None), 0);
        assert_eq!(restore_spill_counter(Some("/nonexistent/path")), 0);
    }

    #[test]
    fn spill_filenames_strip_known_prefixes() {
        assert_eq!(
            next_spill_filename("terminal_exec", 1),
            "terminal_exec_1.txt"
        );
        assert_eq!(next_spill_filename("tool_search", 2), "search_2.txt");
        assert_eq!(next_spill_filename("mcp_github", 3), "github_3.txt");
    }
}
