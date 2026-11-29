//! Persisted `events.jsonl` tail / paging readers and field truncation.
//!
//! Parity: `framework/server/routes_sessions.py` —
//! `_read_events_tail`, `_read_events_page`, `_count_events_total` and
//! `_truncate_large_event`, with the same byte-offset cursors and thresholds.
//! Tests: `tests/test_events_history_tail.py`,
//! `tests/test_events_history_page.py`.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::{Map, Value};

/// Default `/events/history` page size.
pub const EVENTS_HISTORY_DEFAULT_LIMIT: usize = 500;
/// Maximum `/events/history` page size.
pub const EVENTS_HISTORY_MAX_LIMIT: usize = 10_000;
/// Hard ceiling on the worker-thread read.
pub const EVENTS_HISTORY_READ_TIMEOUT_S: f64 = 20.0;
/// Files at or below this size use the forward scan.
pub const EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES: u64 = 1 << 20;
/// Backward read chunk size.
pub const EVENTS_HISTORY_REVERSE_TAIL_CHUNK_BYTES: u64 = 64 * 1024;
/// Any single nested `data` field above this size is replaced by a marker.
pub const EVENTS_HISTORY_MAX_FIELD_BYTES: usize = 64 * 1024;
/// Diagnostic-only fields always dropped from responses.
pub const EVENTS_HISTORY_STRIPPED_FIELDS: &[&str] = &["full_request"];

/// Result of [`read_events_tail`].
#[derive(Clone, Debug, PartialEq)]
pub struct EventsTail {
    /// At most `limit` parsed events, oldest first.
    pub events: Vec<Value>,
    /// Total non-blank event count in the file.
    pub total: u64,
    /// True when older events were dropped from the returned tail.
    pub truncated: bool,
}

/// Result of [`read_events_page`].
#[derive(Clone, Debug, PartialEq)]
pub struct EventsPage {
    /// At most `limit` parsed events, oldest first.
    pub events: Vec<Value>,
    /// Byte offset of the first returned event (next backward cursor).
    pub start_offset: u64,
    /// Total events on the tail page; `-1` on cursor pages.
    pub total: i64,
}

/// Read the last `limit` events of a JSONL log.
// Parity: routes_sessions.py::_read_events_tail
pub fn read_events_tail(path: &Path, limit: usize) -> io::Result<EventsTail> {
    let file_size = fs::metadata(path)?.len();
    if file_size <= EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES {
        read_small_tail(path, limit)
    } else {
        read_large_tail(path, limit, file_size)
    }
}

fn read_small_tail(path: &Path, limit: usize) -> io::Result<EventsTail> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut buffer = Vec::new();
    let mut tail: VecDeque<String> = VecDeque::new();
    let mut total: u64 = 0;

    loop {
        buffer.clear();
        let read = reader.read_until(b'\n', &mut buffer)?;
        if read == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buffer);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        total += 1;
        if limit == 0 {
            tail.clear();
        } else {
            while tail.len() >= limit {
                tail.pop_front();
            }
            tail.push_back(trimmed.to_string());
        }
    }

    let events: Vec<Value> = tail
        .iter()
        .filter_map(|raw| serde_json::from_str(raw).ok())
        .collect();
    let truncated = total > events.len() as u64;
    Ok(EventsTail {
        events,
        total,
        truncated,
    })
}

fn read_large_tail(path: &Path, limit: usize, file_size: u64) -> io::Result<EventsTail> {
    let mut file = File::open(path)?;
    let mut pieces: Vec<Vec<u8>> = Vec::new();
    let mut newline_count: u64 = 0;
    let mut pos = file_size;

    while pos > 0 && newline_count <= limit as u64 {
        let read_size = EVENTS_HISTORY_REVERSE_TAIL_CHUNK_BYTES.min(pos);
        pos -= read_size;
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk = vec![0_u8; read_size as usize];
        file.read_exact(&mut chunk)?;
        newline_count += chunk.iter().filter(|byte| **byte == b'\n').count() as u64;
        pieces.push(chunk);
    }
    pieces.reverse();

    let mut blob = Vec::new();
    for piece in pieces {
        blob.extend_from_slice(&piece);
    }

    let mut raw_lines: Vec<&[u8]> = blob.split(|byte| *byte == b'\n').collect();
    if pos > 0 && !raw_lines.is_empty() {
        raw_lines.remove(0);
    }
    let mut decoded: Vec<String> = raw_lines
        .iter()
        .map(|line| String::from_utf8_lossy(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if decoded.len() > limit {
        decoded = decoded.split_off(decoded.len() - limit);
    }

    let events: Vec<Value> = decoded
        .iter()
        .filter_map(|raw| serde_json::from_str(raw).ok())
        .collect();
    let total = count_events_total(path, file_size)?;
    let truncated = total > events.len() as u64;
    Ok(EventsTail {
        events,
        total,
        truncated,
    })
}

/// Total non-blank event count, counted by a newline-only byte scan.
// Parity: routes_sessions.py::_count_events_total
pub fn count_events_total(path: &Path, file_size: u64) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut total: u64 = 0;
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += buffer[..read].iter().filter(|byte| **byte == b'\n').count() as u64;
    }
    if file_size > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0_u8; 1];
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            total += 1;
        }
    }
    Ok(total)
}

/// Read one backward page of an append-only JSONL log.
///
/// `before_offset = None` reads the tail page and reports the whole-file
/// total; a cursor page reports `total = -1`.
// Parity: routes_sessions.py::_read_events_page
pub fn read_events_page(
    path: &Path,
    limit: usize,
    before_offset: Option<u64>,
) -> io::Result<EventsPage> {
    let file_size = fs::metadata(path)?.len();
    let upper = match before_offset {
        None => file_size,
        Some(offset) => offset.min(file_size),
    };
    if upper == 0 {
        let total = if before_offset.is_none() {
            i64::try_from(count_events_total(path, file_size)?).unwrap_or(i64::MAX)
        } else {
            -1
        };
        return Ok(EventsPage {
            events: Vec::new(),
            start_offset: 0,
            total,
        });
    }

    let mut file = File::open(path)?;
    let mut pieces: Vec<Vec<u8>> = Vec::new();
    let mut newline_count: u64 = 0;
    let mut pos = upper;
    while pos > 0 && newline_count <= limit as u64 {
        let read_size = EVENTS_HISTORY_REVERSE_TAIL_CHUNK_BYTES.min(pos);
        pos -= read_size;
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk = vec![0_u8; read_size as usize];
        file.read_exact(&mut chunk)?;
        newline_count += chunk.iter().filter(|byte| **byte == b'\n').count() as u64;
        pieces.push(chunk);
    }
    pieces.reverse();

    let mut blob = Vec::new();
    for piece in pieces {
        blob.extend_from_slice(&piece);
    }

    let mut line_starts: Vec<u64> = Vec::new();
    if pos == 0 {
        line_starts.push(0);
    }
    for (index, byte) in blob.iter().enumerate() {
        if *byte == b'\n' {
            let start = pos + index as u64 + 1;
            if start < upper {
                line_starts.push(start);
            }
        }
    }

    let mut rows: Vec<(u64, Vec<u8>)> = Vec::with_capacity(line_starts.len());
    for (index, start) in line_starts.iter().copied().enumerate() {
        let end = match line_starts.get(index + 1) {
            Some(next) => next.saturating_sub(1),
            None => upper,
        };
        let start_in_blob = (start - pos) as usize;
        let end_in_blob = (end - pos) as usize;
        if end_in_blob < start_in_blob || end_in_blob > blob.len() {
            continue;
        }
        rows.push((start, blob[start_in_blob..end_in_blob].to_vec()));
    }

    rows.retain(|(_, text)| !String::from_utf8_lossy(text).trim().is_empty());
    if rows.len() > limit {
        rows = rows.split_off(rows.len() - limit);
    }

    let events: Vec<Value> = rows
        .iter()
        .filter_map(|(_, raw)| serde_json::from_str(&String::from_utf8_lossy(raw)).ok())
        .collect();
    let start_offset = rows.first().map_or(0, |(start, _)| *start);
    let total = if before_offset.is_none() {
        i64::try_from(count_events_total(path, file_size)?).unwrap_or(i64::MAX)
    } else {
        -1
    };
    Ok(EventsPage {
        events,
        start_offset,
        total,
    })
}

/// Drop diagnostic-only fields and replace any oversized nested `data` field
/// with a `{"_truncated": true, ...}` marker.
// Parity: routes_sessions.py::_truncate_large_event
pub fn truncate_large_event(event: &Value) -> Value {
    let Value::Object(object) = event else {
        return event.clone();
    };
    let Some(Value::Object(data)) = object.get("data") else {
        return event.clone();
    };

    let mut trimmed: Option<Map<String, Value>> = None;
    for (key, value) in data {
        if EVENTS_HISTORY_STRIPPED_FIELDS.contains(&key.as_str()) {
            let copy = trimmed.get_or_insert_with(|| data.clone());
            copy.insert(
                key.clone(),
                serde_json::json!({"_truncated": true, "_reason": "diagnostic_field"}),
            );
            continue;
        }
        if !matches!(value, Value::Object(_) | Value::Array(_)) {
            continue;
        }
        let size = serde_json::to_string(value).map_or(0, |text| text.len());
        if size > EVENTS_HISTORY_MAX_FIELD_BYTES {
            let copy = trimmed.get_or_insert_with(|| data.clone());
            copy.insert(
                key.clone(),
                serde_json::json!({"_truncated": true, "_original_bytes": size}),
            );
        }
    }

    let Some(trimmed) = trimmed else {
        return event.clone();
    };
    let mut output = object.clone();
    output.insert("data".to_string(), Value::Object(trimmed));
    Value::Object(output)
}
