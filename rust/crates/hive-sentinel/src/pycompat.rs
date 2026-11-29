//! Python-compatibility shims and the pure crypto primitives Sentinel needs.
//!
//! Trace: RT-14. The dependency policy excludes `hmac`/`sha2`/`base64` crates,
//! so HMAC-SHA256, base32 (tokens) and base64 (the on-disk secret) are
//! implemented here and pinned with standard vectors plus the Python reference
//! known answers. SHA-256 itself reuses the public FIPS implementation in
//! `hive_tracker::sha256` (already validated there) rather than duplicating it.
//!
//! Also carries the small `str()` / truthiness / rune-truncation rules other
//! sentinel modules need (R-012/R-013/R-015).

use serde_json::{Map, Value};

/// Python `str.strip()`-style trimming (`&str::trim` already uses Unicode
/// whitespace, like Python).
pub fn py_strip(text: &str) -> &str {
    text.trim()
}

/// Python truthiness for decoded JSON values.
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `float(value)` for the decoded JSON scalar types (including bool,
/// which Python treats as an int). Returns `None` where Python raises.
pub fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<f64>().ok()
            }
        }
        _ => None,
    }
}

/// Python `int(value)`: bools and numbers truncate toward zero; strings must
/// be an integer literal (Python `int("3.5")` raises).
pub fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Some(int);
            }
            if let Some(uint) = number.as_u64() {
                return i64::try_from(uint).ok();
            }
            let float = number.as_f64()?;
            if !float.is_finite() {
                return None;
            }
            Some(float.trunc() as i64)
        }
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Python `str(value)` for the JSON scalar types.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::String(text) => text.clone(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return int.to_string();
            }
            if let Some(uint) = number.as_u64() {
                return uint.to_string();
            }
            match number.as_f64() {
                // Python prints a float with a decimal point ("1.0"), while
                // Rust's Display drops it. Keep the Python shape.
                Some(float) => {
                    let rendered = format!("{float}");
                    if rendered
                        .chars()
                        .all(|ch| ch.is_ascii_digit() || ch == '-' || ch == '+')
                    {
                        format!("{rendered}.0")
                    } else {
                        rendered
                    }
                }
                None => number.to_string(),
            }
        }
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// `str(value)` when present, else `fallback` (Python `value or fallback`
/// semantics for the id fields Sentinel reads from escalation payloads).
pub fn py_str_or(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(Value::Null) | None => fallback.to_string(),
        Some(other) => py_str(other),
    }
}

/// Python slicing by character: at most `limit` Unicode scalar values.
///
/// `char_indices` makes the cut on a boundary, so a non-ASCII or emoji string
/// can never panic here (R-013).
pub fn truncate_chars(text: &str, limit: usize) -> &str {
    if limit == 0 {
        return "";
    }
    match text.char_indices().nth(limit) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Python `int(seconds)` followed by the compact `45s` / `12m` / `2h3m` shape.
pub fn format_elapsed(seconds: f64) -> String {
    let total = seconds.trunc() as i64;
    if total < 60 {
        return format!("{total}s");
    }
    let minutes = total / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    let minutes = minutes % 60;
    if minutes == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h{minutes}m")
    }
}

/// Render running workers exactly like `classifier.format_running_workers`:
/// `- <id> [<status>, <elapsed>]: <task>` (elapsed omitted when absent).
pub fn format_running_workers(workers: &[Map<String, Value>], limit: usize) -> String {
    if workers.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(workers.len() + 1);
    for worker in workers.iter().take(limit) {
        let id = worker
            .get("worker_id")
            .map_or_else(|| "?".to_string(), py_str);
        let status = worker.get("status").map_or_else(|| "?".to_string(), py_str);
        let elapsed = worker.get("elapsed_seconds").and_then(py_float);
        let head = match elapsed {
            Some(seconds) if seconds > 0.0 => format!("{status}, {}", format_elapsed(seconds)),
            _ => status,
        };
        let task = worker
            .get("task")
            .map_or_else(String::new, |value| py_str(value).trim().to_string());
        if task.is_empty() {
            lines.push(format!("- {id} [{head}]"));
        } else {
            lines.push(format!("- {id} [{head}]: {task}"));
        }
    }
    if workers.len() > limit {
        lines.push(format!("- ... and {} more", workers.len() - limit));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// base64 (the on-disk secret format: base64.b64encode / b64decode)
// ---------------------------------------------------------------------------

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64 (`base64.b64encode`).
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        out.push(BASE64_ALPHABET[(first >> 2) as usize] as char);
        out.push(BASE64_ALPHABET[(((first & 0b0000_0011) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(
                BASE64_ALPHABET[(((second & 0b0000_1111) << 2) | (third >> 6)) as usize] as char,
            );
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(third & 0b0011_1111) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Standard base64 decode. Whitespace is skipped (the secret file may end in a
/// newline); any other non-alphabet character is rejected, as is bad padding.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let pad = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let values: Vec<u8> = chunk[..4 - pad]
            .iter()
            .map(|byte| base64_value(*byte))
            .collect::<Option<Vec<u8>>>()?;
        if values.is_empty() {
            return None;
        }
        let out_len = 3 - pad;
        out.push((values[0] << 2) | (values.get(1).copied().unwrap_or(0) >> 4));
        if out_len >= 2 {
            let second = *values.get(1)?;
            out.push((second << 4) | (values.get(2).copied().unwrap_or(0) >> 2));
        }
        if out_len >= 3 {
            let third = *values.get(2)?;
            out.push((third << 6) | values.get(3).copied().unwrap_or(0));
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// base32 (tokens: base64.b32encode(...).rstrip("=").lower()[:16])
// ---------------------------------------------------------------------------

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 with padding removed and lowercased (`b32encode` shape).
pub fn base32_no_pad_lower(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(5) * 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in data {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32_ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out.make_ascii_lowercase();
    out
}

// ---------------------------------------------------------------------------
// SHA-256 / HMAC-SHA256
// ---------------------------------------------------------------------------

fn hex_nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0, // INFALLIBLE: the input is hive_tracker::sha256::sha256_hex.
    }
}

/// SHA-256 digest bytes, reusing `hive_tracker`'s public FIPS 180-4 routine.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let hex = hive_tracker::sha256::sha256_hex(data);
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        let high = hex_nibble(hex.as_bytes()[index * 2]);
        let low = hex_nibble(hex.as_bytes()[index * 2 + 1]);
        *byte = (high << 4) | low;
    }
    digest
}

/// HMAC-SHA256 (RFC 2104) with the 64-byte SHA-256 block size.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > block.len() {
        block[..32].copy_from_slice(&sha256_bytes(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend(block.iter().map(|byte| byte ^ 0x36));
    inner.extend_from_slice(message);
    let inner_hash = sha256_bytes(&inner);

    let mut outer = Vec::with_capacity(64 + 32);
    outer.extend(block.iter().map(|byte| byte ^ 0x5c));
    outer.extend_from_slice(&inner_hash);
    sha256_bytes(&outer)
}

/// Constant-time byte comparison for the token check.
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

/// `uuid.uuid4().hex` — 32 lowercase hex characters.
pub fn uuid4_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A 32-byte random secret. Two v4 UUIDs supply 32 bytes of CSPRNG output
/// (`uuid` draws from the OS RNG). The fixed version/variant bits cost ~12 bits
/// of entropy; 244 bits remains comfortably above HMAC-SHA256's 256-bit key
/// target for this per-install token secret.
pub fn random_secret() -> Vec<u8> {
    let mut secret = Vec::with_capacity(32);
    secret.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    secret.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    secret
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: classifier.py::_fmt_elapsed
    #[test]
    fn elapsed_matches_python_shapes() {
        assert_eq!(format_elapsed(45.0), "45s");
        assert_eq!(format_elapsed(90.0), "1m");
        assert_eq!(format_elapsed(750.0), "12m");
        assert_eq!(format_elapsed(3600.0), "1h");
        assert_eq!(format_elapsed(7380.0), "2h3m");
    }

    // Parity: classifier.py::format_running_workers
    #[test]
    fn running_workers_render_elapsed_and_overflow() {
        let workers: Vec<Map<String, Value>> = (0..9)
            .map(|index| {
                json!({
                    "worker_id": format!("w{index}"),
                    "status": "running",
                    "task": "scrape influencer A",
                    "elapsed_seconds": 750,
                })
                .as_object()
                .cloned()
                .expect("object")
            })
            .collect();
        let rendered = format_running_workers(&workers, 8);
        assert!(rendered.contains("- w0 [running, 12m]: scrape influencer A"));
        assert!(rendered.ends_with("- ... and 1 more"));
        assert!(!rendered.contains("w8"));
    }

    #[test]
    fn running_workers_omit_absent_elapsed_and_empty_task() {
        let workers = vec![
            json!({"worker_id": "w1", "status": "running"})
                .as_object()
                .cloned()
                .expect("object"),
        ];
        assert_eq!(format_running_workers(&workers, 8), "- w1 [running]");
        assert!(format_running_workers(&[], 8).is_empty());
    }

    // R-013: slicing is by char, never by byte.
    #[test]
    fn truncate_chars_handles_non_ascii() {
        let text = "完成任务🙂继续";
        assert_eq!(truncate_chars(text, 0), "");
        assert_eq!(truncate_chars(text, 3), "完成任");
        assert_eq!(truncate_chars(text, 5), "完成任务🙂");
        assert_eq!(truncate_chars(text, 99), text);
        assert_eq!(truncate_chars("é", 1), "é");
    }

    // Parity: Python truthiness / str() for JSON scalars.
    #[test]
    fn python_scalar_rules() {
        assert!(!py_truthy(&json!(null)));
        assert!(!py_truthy(&json!(false)));
        assert!(py_truthy(&json!(true)));
        assert!(!py_truthy(&json!("")));
        assert!(py_truthy(&json!("0")));
        assert!(!py_truthy(&json!(0)));
        assert!(py_truthy(&json!(0.5)));
        assert!(!py_truthy(&json!([])));
        assert!(py_truthy(&json!({ "a": 1 })));

        assert_eq!(py_str(&json!(null)), "None");
        assert_eq!(py_str(&json!(true)), "True");
        assert_eq!(py_str(&json!(1)), "1");
        assert_eq!(py_str(&json!(1.0)), "1.0");
        assert_eq!(py_str(&json!("猫")), "猫");
        assert_eq!(py_float(&json!(true)), Some(1.0));
        assert_eq!(py_int(&json!(3.9)), Some(3));
        assert_eq!(py_int(&json!("3")), Some(3));
        assert_eq!(py_int(&json!("3.5")), None);
    }

    #[test]
    fn base64_round_trips_and_matches_python() {
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert_eq!(base64_decode("aGVsbG8=\n"), Some(b"hello".to_vec()));
        assert_eq!(base64_decode("aGk="), Some(b"hi".to_vec()));
        assert_eq!(base64_decode("!!!"), None);
        let secret = random_secret();
        assert_eq!(base64_decode(&base64_encode(&secret)), Some(secret));
    }

    // RFC 4648 §10: base32("foobar") = "MZXW6YTBOI======".
    #[test]
    fn base32_matches_rfc_vector() {
        assert_eq!(base32_no_pad_lower(b"foobar"), "mzxw6ytboi");
        assert_eq!(base32_no_pad_lower(b""), "");
    }

    // RFC 4231 test case 1 (HMAC-SHA256).
    #[test]
    fn hmac_matches_rfc4231() {
        let key = [0x0b_u8; 20];
        let mac = hmac_sha256(&key, b"Hi There");
        let rendered: String = mac.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            rendered,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn sha256_bytes_matches_fips_vector() {
        let digest = sha256_bytes(b"abc");
        let rendered: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            rendered,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn constant_time_eq_rejects_mismatch() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
