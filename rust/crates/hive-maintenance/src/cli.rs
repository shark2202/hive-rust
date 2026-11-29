//! Testable pure logic behind `hive janitor run/status`.
//!
//! Trace: RT-15 (CLI-06 owns the actual clap wiring). Parity:
//! `framework/maintenance/cli.py`.
//!
//! Only argument parsing and human-readable byte formatting live here; the
//! pass itself is [`crate::janitor::run_once`].

use std::collections::BTreeSet;

/// Parse `--tiers 1,2,3` the way `cmd_janitor_run` does.
///
/// Returns the exact upstream error text on failure: an invalid integer or a
/// value outside `{1,2,3}`. An empty string yields an empty set (upstream
/// accepts it and then runs no tiers).
pub fn parse_tiers(raw: &str) -> Result<BTreeSet<i32>, String> {
    let mut tiers = BTreeSet::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let value = python_int(part).ok_or_else(|| format!("invalid --tiers value: {raw:?}"))?;
        tiers.insert(value);
    }
    if !tiers.iter().all(|tier| (1..=3).contains(tier)) {
        return Err(format!("invalid --tiers value: {raw:?} (allowed: 1,2,3)"));
    }
    Ok(tiers)
}

/// Python `int()` for the CLI's tier spellings: surrounding whitespace,
/// optional sign, and single underscores between digits.
fn python_int(text: &str) -> Option<i32> {
    let text = text.trim();
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'+') => (false, &text[1..]),
        Some(b'-') => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let bytes = digits.as_bytes();
    if bytes.first() == Some(&b'_') || bytes.last() == Some(&b'_') || digits.contains("__") {
        return None;
    }
    let mut cleaned = String::with_capacity(digits.len());
    for byte in bytes {
        if *byte == b'_' {
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        cleaned.push(*byte as char);
    }
    let value: i64 = cleaned.parse().ok()?;
    let value = if negative { -value } else { value };
    i32::try_from(value).ok()
}

/// Python `_human` (B/KB/MB/GB/TB, one decimal beyond bytes).
///
/// Parity: `cli.py::_human`.
pub fn human_bytes(n: i64) -> String {
    let mut value = n as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value.abs() < 1024.0 {
            return if unit == "B" {
                format!("{value:.0}{unit}")
            } else {
                format!("{value:.1}{unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1}TB")
}
