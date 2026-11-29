//! Python-compatible environment parsing.
//!
//! Trace: FND-11, R-014. Reference: `go_hive/go-hive/internal/pyenv`; upstream
//! `framework/utils/python_env.py` and the `int(os.environ[...])` helpers.
//!
//! Accept rule mirrors Python: surrounding whitespace, an optional sign and
//! single underscores *between* digits. An unset/empty/unparsable value falls
//! back to the caller's default (the upstream `except ValueError` branch).

use std::process::Command;

/// uv's Windows launcher marker beside PYTHONHOME.
pub const UV_PYTHONHOME_MARKER: &str = "UV_INTERNAL__PYTHONHOME";

/// `os.environ.get(name)` truthiness gate: set and not empty.
pub fn non_empty(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// `int(os.environ.get(name, str(default)))` with the ValueError fallback.
pub fn int(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|raw| parse_int(&raw))
        .unwrap_or(default)
}

/// The accepted subset of Python `int()`.
pub fn parse_int(raw: &str) -> Option<i64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, digits) = match text.as_bytes()[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    let mut prev_underscore = false;
    for (idx, byte) in digits.bytes().enumerate() {
        if byte == b'_' {
            // Python only allows underscores between digits.
            if prev_underscore || idx == 0 || idx == digits.len() - 1 {
                return None;
            }
            prev_underscore = true;
            continue;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        prev_underscore = false;
        let digit = i64::from(byte - b'0');
        value = value.checked_mul(10)?.checked_add(digit)?;
    }
    Some(if negative { -value } else { value })
}

/// `float(os.environ.get(name, str(default)))` with the ValueError fallback.
pub fn float(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|raw| parse_float(&raw))
        .unwrap_or(default)
}

/// The accepted subset of Python `float()`.
pub fn parse_float(raw: &str) -> Option<f64> {
    let mut text = raw.trim().to_string();
    if text.is_empty() {
        return None;
    }
    if text.contains('_') {
        if !underscores_between_digits(&text) {
            return None;
        }
        text = text.replace('_', "");
    }
    text.parse::<f64>().ok()
}

fn underscores_between_digits(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(idx, byte)| {
        *byte != b'_'
            || (idx > 0
                && idx + 1 < bytes.len()
                && bytes[idx - 1].is_ascii_digit()
                && bytes[idx + 1].is_ascii_digit())
    })
}

/// `.strip().lower() in ("1", "true")` opt-in gate.
pub fn is_1_or_true(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "true"
    )
}

/// Falsey deny-list: unset/blank -> `default`; `0/false/no/off` -> false;
/// everything else -> true.
pub fn deny_list_bool(name: &str, default: bool) -> bool {
    let Ok(raw) = std::env::var(name) else {
        return default;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return default;
    }
    !matches!(
        trimmed.to_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Whether a PYTHONHOME/PYTHONHOME-marker pair was written by uv's launcher.
pub fn launcher_wrote(home: Option<&str>, marker: Option<&str>) -> bool {
    matches!((home, marker), (Some(h), Some(m)) if !h.is_empty() && h == m)
}

/// Remove PYTHONHOME set by uv's launcher from a child process.
///
/// A user-set PYTHONHOME is kept. Rust never mutates its own environment
/// (edition 2024 marks that `unsafe`); every spawned child is configured.
///
/// Parity: `framework/utils/python_env.py::drop_launcher_pythonhome`.
pub fn configure_child(command: &mut Command) {
    let home = std::env::var("PYTHONHOME").ok();
    let marker = std::env::var(UV_PYTHONHOME_MARKER).ok();
    if launcher_wrote(home.as_deref(), marker.as_deref()) {
        command.env_remove("PYTHONHOME");
        command.env_remove(UV_PYTHONHOME_MARKER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_accepts_python_spellings() {
        assert_eq!(parse_int("42"), Some(42));
        assert_eq!(parse_int("  +42 \n"), Some(42));
        assert_eq!(parse_int("-0"), Some(0));
        assert_eq!(parse_int("1_000"), Some(1000));
        assert_eq!(parse_int("-1_2_3"), Some(-123));
    }

    #[test]
    fn int_rejects_python_invalid_spellings() {
        assert_eq!(parse_int(""), None);
        assert_eq!(parse_int("   "), None);
        assert_eq!(parse_int("1__0"), None);
        assert_eq!(parse_int("_1"), None);
        assert_eq!(parse_int("1_"), None);
        assert_eq!(parse_int("0x10"), None);
        assert_eq!(parse_int("1.5"), None);
        assert_eq!(parse_int("9223372036854775808"), None);
    }

    #[test]
    fn float_accepts_exponents_and_inf() {
        assert_eq!(parse_float("1.5"), Some(1.5));
        assert_eq!(parse_float("1e3"), Some(1000.0));
        assert!(parse_float("inf").unwrap().is_infinite());
        assert!(parse_float("-inf").unwrap().is_infinite());
        assert!(parse_float("nan").unwrap().is_nan());
        assert_eq!(parse_float("1_0.5"), Some(10.5));
    }

    #[test]
    fn float_rejects_bad_underscores() {
        assert_eq!(parse_float("1__0.5"), None);
        assert_eq!(parse_float("_1.0"), None);
        assert_eq!(parse_float(""), None);
    }

    #[test]
    fn launcher_detection() {
        assert!(launcher_wrote(Some("/uv/py"), Some("/uv/py")));
        assert!(!launcher_wrote(Some("/user/py"), Some("/uv/py")));
        assert!(!launcher_wrote(None, None));
        assert!(!launcher_wrote(Some(""), Some("")));
    }
}
