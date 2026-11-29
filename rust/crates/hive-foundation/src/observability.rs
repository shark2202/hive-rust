//! Log formatting helpers and the recent-logs ring.
//!
//! Trace: FND-09. Parity: `framework/observability/logging.py`.
//!
//! The full tracing subscriber wiring lands with the server (SRV-07); this
//! module owns the observable shapes: ANSI stripping, the human/JSON line
//! formats, and the bounded ring the Runtime logs drawer reads by sequence
//! number.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::LazyLock;

static ANSI_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").expect("valid pattern"));

/// Remove ANSI escapes (for clean JSON logs and the recent-logs drawer).
pub fn strip_ansi_codes(text: &str) -> String {
    ANSI_ESCAPE.replace_all(text, "").into_owned()
}

/// One line in the recent-logs ring.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub stream: String,
    pub text: String,
}

/// The last `capacity` log lines, each with a monotonic sequence number.
///
/// `boot` changes every process so a reader that saw an earlier server knows
/// its sequence numbers no longer apply.
#[derive(Debug)]
pub struct RecentLogs {
    boot: String,
    capacity: usize,
    seq: AtomicU64,
    entries: Mutex<VecDeque<LogEntry>>,
}

impl RecentLogs {
    /// New ring with the given capacity (Python default 500).
    pub fn new(capacity: usize) -> Self {
        Self {
            boot: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            capacity,
            seq: AtomicU64::new(0),
            entries: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    pub fn boot(&self) -> &str {
        &self.boot
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<LogEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Append one line; warnings and above go to stderr, the rest to stdout.
    pub fn emit(&self, level: &str, text: &str) {
        let mut entries = self.lock();
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        if entries.len() == self.capacity {
            entries.pop_front();
        }
        entries.push_back(LogEntry {
            seq,
            stream: if level_is_warning_or_higher(level) {
                "stderr".to_string()
            } else {
                "stdout".to_string()
            },
            text: strip_ansi_codes(text),
        });
    }

    /// Entries with `seq > after`, oldest first.
    pub fn since(&self, after: u64) -> Vec<LogEntry> {
        self.lock()
            .iter()
            .filter(|entry| entry.seq > after)
            .cloned()
            .collect()
    }

    /// Number of retained entries.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for RecentLogs {
    fn default() -> Self {
        Self::new(500)
    }
}

fn level_is_warning_or_higher(level: &str) -> bool {
    matches!(
        level.to_ascii_uppercase().as_str(),
        "WARNING" | "WARN" | "ERROR" | "CRITICAL" | "FATAL"
    )
}

/// Human line: `TIMESTAMP [LEVEL   ] [agent:id] message [event]`.
///
/// The caller supplies the already-formatted timestamp (`%Y-%m-%d %H:%M:%S`)
/// and level; colors are omitted in logs and re-added by the terminal sink.
pub fn format_human(
    timestamp: &str,
    level: &str,
    agent_id: Option<&str>,
    message: &str,
    event: Option<&str>,
) -> String {
    let prefix = match agent_id.filter(|id| !id.is_empty()) {
        Some(id) => format!("[agent:{id}] "),
        None => String::new(),
    };
    let event = event.map(|value| format!(" [{value}]")).unwrap_or_default();
    format!(
        "{timestamp} [{level:<8}] {prefix}{message}{event}",
        level = level
    )
}

/// JSON line with standard fields, trace context and optional extras.
///
/// `extra` keys win over trace context; `message`/`level`/`logger`/
/// `timestamp` are always the record's own fields.
pub fn format_json(
    timestamp: &str,
    level: &str,
    logger: &str,
    message: &str,
    context: &Map<String, Value>,
    extra: Option<&Map<String, Value>>,
    exception: Option<&str>,
) -> Value {
    let mut entry = Map::new();
    entry.insert("timestamp".into(), Value::String(timestamp.to_string()));
    entry.insert("level".into(), Value::String(level.to_ascii_lowercase()));
    entry.insert("logger".into(), Value::String(logger.to_string()));
    entry.insert("message".into(), Value::String(strip_ansi_codes(message)));
    for (key, value) in context {
        entry.insert(key.clone(), value.clone());
    }
    if let Some(extra) = extra {
        for (key, value) in extra {
            if !entry.contains_key(key) {
                entry.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(exception) = exception {
        entry.insert(
            "exception".into(),
            Value::String(strip_ansi_codes(exception)),
        );
    }
    Value::Object(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_ansi_escapes() {
        assert_eq!(strip_ansi_codes("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi_codes("plain"), "plain");
    }

    #[test]
    fn human_line_shape() {
        assert_eq!(
            format_human("2026-01-02 03:04:05", "INFO", None, "hello", None),
            "2026-01-02 03:04:05 [INFO    ] hello"
        );
        assert_eq!(
            format_human("t", "WARNING", Some("a1"), "msg", Some("ev")),
            "t [WARNING ] [agent:a1] msg [ev]"
        );
    }

    #[test]
    fn json_line_keeps_context_and_extras() {
        let mut context = Map::new();
        context.insert("trace_id".into(), json!("t1"));
        let mut extra = Map::new();
        extra.insert("latency_ms".into(), json!(12));
        extra.insert("level".into(), json!("override-ignored"));
        let value = format_json(
            "2026-01-02T03:04:05+00:00",
            "ERROR",
            "framework.test",
            "\x1b[31mboom\x1b[0m",
            &context,
            Some(&extra),
            Some("trace"),
        );
        assert_eq!(value["level"], "error");
        assert_eq!(value["message"], "boom");
        assert_eq!(value["trace_id"], "t1");
        assert_eq!(value["latency_ms"], 12);
        assert_eq!(value["exception"], "trace");
    }

    #[test]
    fn ring_keeps_capacity_and_sequence() {
        let ring = RecentLogs::new(2);
        ring.emit("INFO", "a");
        ring.emit("WARNING", "b");
        ring.emit("ERROR", "c");
        assert_eq!(ring.len(), 2);
        let entries = ring.since(0);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].seq, 2);
        assert_eq!(entries[0].stream, "stderr");
        assert_eq!(entries[1].text, "c");
        assert_eq!(ring.since(2).len(), 1);
        assert_eq!(ring.since(3).len(), 0);
        assert_eq!(ring.boot().len(), 12);
    }
}
