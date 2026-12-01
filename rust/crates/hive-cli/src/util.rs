//! Shared helpers for the `hive` CLI handlers.
//!
//! Trace: CLI-01..CLI-07. These mirror the small Python/Go helpers the
//! upstream handlers rely on (`py_truthy`, `py_str`, `py_repr`, indented JSON
//! output, `str.rjust`-style padding). Keeping them here lets every command
//! produce byte-identical text without pulling a formatting dependency.

use std::path::Path;

use serde_json::Value;

use crate::CliError;

/// The result of running one command: what to write where, and the exit code.
///
/// Upstream handlers print to stdout/stderr and `sys.exit()` a code; the
/// dispatch layer reproduces that split so tests can assert on the text
/// without capturing the process streams.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl Output {
    /// A successful run with `text` on stdout.
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            stdout: text.into(),
            stderr: String::new(),
            code: 0,
        }
    }

    /// A successful run with nothing to print.
    pub fn silent() -> Self {
        Self::default()
    }

    /// A failure whose message goes to stderr (Python `file=sys.stderr`).
    pub fn error(text: impl Into<String>, code: i32) -> Self {
        Self {
            stdout: String::new(),
            stderr: text.into(),
            code,
        }
    }

    /// A failure whose message goes to stdout (Python's bare `print`).
    pub fn error_stdout(text: impl Into<String>, code: i32) -> Self {
        Self {
            stdout: text.into(),
            stderr: String::new(),
            code,
        }
    }
}

/// Print text followed by a newline if it is not already empty.
pub fn line(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{text}\n")
    }
}

/// Python truthiness for a JSON value.
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)` for JSON scalars (dict/list render as JSON here).
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Python `repr(value)` for the JSON subset the CLI prints.
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("'{}': {}", key, py_repr(value)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python `", ".join(str(v) for v in values)`.
pub fn join_values(values: &[Value], separator: &str) -> String {
    values
        .iter()
        .map(py_str)
        .collect::<Vec<_>>()
        .join(separator)
}

/// Python f-string `{value:<width}` padding (character-counted).
pub fn pad_right(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - count))
    }
}

/// Python `text[:limit]` (character-counted).
pub fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// `json.dumps(value, default=str)` with Python's default separators
/// (`, ` / `: `) and `ensure_ascii=True` — byte-for-byte CLI parity.
pub fn json_compact(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    ensure_ascii(&space_separators(&text))
}

/// Insert Python's default spaces after `,` and `:` outside string literals.
fn space_separators(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            continue;
        }
        out.push(ch);
        if ch == ',' || ch == ':' {
            out.push(' ');
        }
    }
    out
}

/// `json.dumps(value, indent=2, default=str)` with Python's default
/// `ensure_ascii=True`: non-ASCII characters inside strings are escaped as
/// lowercase `\uXXXX` (surrogate pairs for astral code points), so CLI output
/// matches the upstream byte for byte (REG-122 / MIG-06).
pub fn json_pretty(value: &Value) -> String {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string());
    ensure_ascii(&text)
}

/// Escape non-ASCII characters inside JSON string literals
/// (`json.dumps(..., ensure_ascii=True)`).
fn ensure_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                out.push(ch);
                escaped = true;
            }
            '"' => {
                out.push(ch);
                in_string = false;
            }
            ch if (ch as u32) > 0x7F => {
                let mut buffer = [0_u16; 2];
                for unit in ch.encode_utf16(&mut buffer) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Read a JSON object from disk; `None` on any error (Python's try/except).
pub fn read_json_object(path: &Path) -> Option<serde_json::Map<String, Value>> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Resolve `HIVE_HOME` for dispatch (tests pass an explicit [`hive_home::Home`]).
pub fn resolve_home() -> Result<hive_home::Home, CliError> {
    hive_home::resolve().map_err(|error| CliError::Message(error.to_string()))
}

/// Run an async future on a fresh current-thread runtime.
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime for CLI HTTP calls");
    runtime.block_on(future)
}

/// Minimal HTTP status/body result for the session commands.
pub struct HttpResult {
    pub body: String,
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("build reqwest client")
}

/// GET `url`, returning the response body on any successful HTTP exchange.
pub fn http_get(url: &str) -> Result<HttpResult, String> {
    block_on(async {
        let response = http_client()
            .get(url)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let body = response.text().await.map_err(|error| error.to_string())?;
        Ok(HttpResult { body })
    })
}

/// DELETE `url`, returning the response body.
pub fn http_delete(url: &str) -> Result<HttpResult, String> {
    block_on(async {
        let response = http_client()
            .delete(url)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let body = response.text().await.map_err(|error| error.to_string())?;
        Ok(HttpResult { body })
    })
}

/// Parse a JSON object body, or a readable error.
pub fn parse_json_object(body: &str) -> Result<serde_json::Map<String, Value>, String> {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("response was not a JSON object".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod ensure_ascii_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn escapes_non_ascii_like_python() {
        let value = json!({"queen_name": "小周", "emoji": "😀"});
        let text = json_pretty(&value);
        assert!(text.contains(r#"\u5c0f\u5468"#), "{text}");
        assert!(text.contains(r#"\ud83d\ude00"#), "{text}");
        assert!(!text.contains('小'), "{text}");
    }

    #[test]
    fn leaves_ascii_and_escapes_intact() {
        let value = json!({"a": "plain \"quote\" \\ slash"});
        assert!(json_pretty(&value).contains(r#"plain \"quote\" \\ slash"#));
    }
}

#[cfg(test)]
mod json_compact_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_python_default_separators_and_ascii() {
        let value = json!({"skills": [{"name": "小周", "n": 1}, {"name": "b"}]});
        assert_eq!(
            json_compact(&value),
            r#"{"skills": [{"name": "\u5c0f\u5468", "n": 1}, {"name": "b"}]}"#
        );
    }

    #[test]
    fn does_not_space_inside_strings() {
        assert_eq!(json_compact(&json!({"a": "x,y:z"})), r#"{"a": "x,y:z"}"#);
    }
}
