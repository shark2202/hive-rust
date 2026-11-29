//! The streamToken refresh policy and JWT `exp` decoding.
//!
//! Trace: RT-22. Parity: `framework/server/streamtoken_refresh.py`
//! (`decode_jwt_exp`, `compute_sleep_seconds`, the three module constants);
//! reference `go_hive/go-hive/internal/streamtoken/token.go`.
//!
//! The signature is never checked here: the value only decides *when* to
//! refresh. The backend validates the signature at refresh time and the Hive
//! proxy validates it on every LLM call.

use serde_json::Value;

/// Refresh once this many seconds (2h) remain on the token.
///
/// Parity: `streamtoken_refresh.py::REFRESH_BEFORE_SECONDS` (mirrors the
/// desktop's `STREAM_REFRESH_THRESHOLD_MS`).
pub const REFRESH_BEFORE_SECONDS: i64 = 7200;

/// Shortest gap between ticks; keeps a past-due token from spinning.
///
/// Parity: `streamtoken_refresh.py::MIN_SLEEP_SECONDS`.
pub const MIN_SLEEP_SECONDS: i64 = 60;

/// Longest gap between ticks; a freshly minted 24h token is still re-checked
/// hourly.
///
/// Parity: `streamtoken_refresh.py::MAX_SLEEP_SECONDS`.
pub const MAX_SLEEP_SECONDS: i64 = 3600;

/// Bounds for when the loop refreshes and how long it may sleep.
///
/// Parity: `streamtoken_refresh.py` module constants; reference
/// `streamtoken/token.go::Policy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub refresh_before_seconds: i64,
    pub min_sleep_seconds: i64,
    pub max_sleep_seconds: i64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            refresh_before_seconds: REFRESH_BEFORE_SECONDS,
            min_sleep_seconds: MIN_SLEEP_SECONDS,
            max_sleep_seconds: MAX_SLEEP_SECONDS,
        }
    }
}

impl Policy {
    /// How long to sleep before the next refresh check.
    ///
    /// Parity: `streamtoken_refresh.py::compute_sleep_seconds`.
    pub fn sleep_seconds(&self, exp_unix: Option<i64>, now_unix: f64) -> i64 {
        compute_sleep_seconds(
            exp_unix,
            now_unix,
            self.refresh_before_seconds,
            self.min_sleep_seconds,
            self.max_sleep_seconds,
        )
    }

    /// Whether the token is close enough to expiry (or unreadable) that a
    /// refresh attempt is due.
    ///
    /// Parity: `streamtoken_refresh.py::_refresh_loop` freshness guard
    /// (`current_exp - now > REFRESH_BEFORE_SECONDS` skips the refresh).
    pub fn needs_refresh(&self, exp_unix: Option<i64>, now_unix: f64) -> bool {
        match exp_unix {
            None => true,
            Some(exp) => exp as f64 - now_unix <= self.refresh_before_seconds as f64,
        }
    }
}

/// Free-function form of [`Policy::sleep_seconds`] with explicit bounds.
///
/// * `None` → the token is unparseable/missing; sleep the minimum so a
///   corrupted credential is re-read quickly.
/// * At or inside the refresh window → sleep the minimum.
/// * Otherwise sleep until `exp - refresh_before - now`, clamped to
///   `[min, max]`.
///
/// Parity: `streamtoken_refresh.py::compute_sleep_seconds`.
pub fn compute_sleep_seconds(
    exp_unix: Option<i64>,
    now_unix: f64,
    refresh_before_seconds: i64,
    min_sleep: i64,
    max_sleep: i64,
) -> i64 {
    let Some(exp) = exp_unix else {
        return min_sleep;
    };
    let seconds_until_refresh = exp as f64 - refresh_before_seconds as f64 - now_unix;
    if seconds_until_refresh <= min_sleep as f64 {
        return min_sleep;
    }
    if seconds_until_refresh > max_sleep as f64 {
        return max_sleep;
    }
    seconds_until_refresh as i64
}

/// Read the `exp` claim from a JWT without verifying the signature.
///
/// Returns the unix-timestamp `exp`, or `None` when the token is malformed or
/// carries no numeric exp. Fractional seconds are truncated toward zero, like
/// Python's `int(exp)`.
///
/// Parity: `streamtoken_refresh.py::decode_jwt_exp`; reference
/// `streamtoken/token.go::DecodeJWTExp` (Python is the semantic source, so a
/// boolean exp counts as 0/1 exactly as `isinstance(True, int)` does).
pub fn decode_jwt_exp(token: &str) -> Option<i64> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let payload = parts[1];
    // Upstream encodes the payload ASCII before decoding; non-ASCII input is
    // a malformed token, not a UTF-8 payload.
    if !payload.is_ascii() {
        return None;
    }
    let decoded = base64url_decode(payload)?;
    let value: Value = serde_json::from_slice(&decoded).ok()?;
    let Value::Object(claims) = value else {
        return None;
    };
    let exp = claims.get("exp")?;
    match exp {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Some(int);
            }
            if let Some(uint) = number.as_u64() {
                return i64::try_from(uint).ok();
            }
            let float = number.as_f64()?;
            if !float.is_finite() || float < i64::MIN as f64 || float > i64::MAX as f64 {
                return None;
            }
            Some(float as i64)
        }
        _ => None,
    }
}

/// Decode unpadded base64url, accepting the standard `+`/`/` alphabet too
/// (Python's `urlsafe_b64decode` does).
fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    let symbols = trimmed.chars().count();
    if symbols % 4 == 1 {
        return None;
    }
    let mut output = Vec::with_capacity(symbols * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for character in trimmed.chars() {
        let value = match character {
            'A'..='Z' => character as u32 - 'A' as u32,
            'a'..='z' => character as u32 - 'a' as u32 + 26,
            '0'..='9' => character as u32 - '0' as u32 + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            _ => return None,
        };
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((accumulator >> bits) as u8);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_jwt(payload: &Value) -> String {
        let header = base64url_encode(
            serde_json::to_vec(&serde_json::json!({"alg": "HS256", "typ": "JWT"})).expect("header"),
        );
        let body = base64url_encode(serde_json::to_vec(payload).expect("payload"));
        format!("{header}.{body}.fake-signature")
    }

    fn base64url_encode(bytes: Vec<u8>) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let a = chunk[0] as u32;
            let b = chunk.get(1).copied().unwrap_or(0) as u32;
            let c = chunk.get(2).copied().unwrap_or(0) as u32;
            let triple = (a << 16) | (b << 8) | c;
            out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
            out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[(triple & 0x3F) as usize] as char);
            }
        }
        out
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestDecodeJwtExp::test_returns_exp_from_valid_token
    #[test]
    fn decodes_a_numeric_exp() {
        let token = make_jwt(&serde_json::json!({"sub": "u@e.com", "exp": 1_900_000_000}));
        assert_eq!(decode_jwt_exp(&token), Some(1_900_000_000));

        let fractional = make_jwt(&serde_json::json!({"exp": 1_900_000_000.9}));
        assert_eq!(decode_jwt_exp(&fractional), Some(1_900_000_000));

        // Python's `isinstance(exp, (int, float))` includes bool; Go rejects
        // it. Python is the semantic source (ADR-008), so `true` decodes as 1.
        let boolean = make_jwt(&serde_json::json!({"exp": true}));
        assert_eq!(decode_jwt_exp(&boolean), Some(1));
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestDecodeJwtExp::test_returns_none_on_malformed_token
    #[test]
    fn rejects_malformed_tokens() {
        for token in ["not.a.jwt", "totally bogus", "", "a.b.c", "a..c"] {
            assert_eq!(decode_jwt_exp(token), None, "{token:?}");
        }
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestDecodeJwtExp::test_returns_none_when_exp_missing
    #[test]
    fn requires_a_numeric_exp() {
        assert_eq!(
            decode_jwt_exp(&make_jwt(&serde_json::json!({"sub": "u@e.com"}))),
            None
        );
        assert_eq!(
            decode_jwt_exp(&make_jwt(&serde_json::json!({"exp": "tomorrow"}))),
            None
        );
        assert_eq!(
            decode_jwt_exp(&make_jwt(&serde_json::json!({"exp": null}))),
            None
        );
    }

    // Parity: framework/server/streamtoken_refresh.py::decode_jwt_exp
    // (payload_b = parts[1].encode("ascii") raises on non-ASCII → None).
    #[test]
    fn rejects_non_ascii_payloads() {
        assert_eq!(decode_jwt_exp("a.中文.c"), None);
        assert_eq!(decode_jwt_exp("a.截图=.c"), None);
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestComputeSleepSeconds::test_exp_none_sleeps_min
    #[test]
    fn unreadable_token_sleeps_min() {
        assert_eq!(
            Policy::default().sleep_seconds(None, 1000.0),
            MIN_SLEEP_SECONDS
        );
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestComputeSleepSeconds::test_within_threshold_fires_immediately
    #[test]
    fn inside_the_window_sleeps_min() {
        let policy = Policy::default();
        let now = 1000.0;
        assert_eq!(
            policy.sleep_seconds(Some(now as i64 + 3600), now),
            MIN_SLEEP_SECONDS
        );
        let expired = now as i64 - 7200;
        assert_eq!(policy.sleep_seconds(Some(expired), now), MIN_SLEEP_SECONDS);
        assert!(policy.needs_refresh(Some(expired), now));
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestComputeSleepSeconds::test_far_from_expiry_clamps_to_max
    #[test]
    fn far_from_expiry_clamps_to_max() {
        let policy = Policy::default();
        let now = 1000.0;
        let exp = now as i64 + 10 * 3600;
        assert_eq!(policy.sleep_seconds(Some(exp), now), MAX_SLEEP_SECONDS);
        assert!(!policy.needs_refresh(Some(exp), now));
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestComputeSleepSeconds::test_mid_range_returns_exact_gap
    #[test]
    fn mid_range_returns_the_exact_gap() {
        let policy = Policy {
            refresh_before_seconds: 500,
            min_sleep_seconds: 60,
            max_sleep_seconds: 3600,
        };
        let now = 1000.0;
        let exp = now as i64 + 3000;
        assert_eq!(policy.sleep_seconds(Some(exp), now), 2500);
    }

    #[test]
    fn base64_decoder_accepts_padding_and_standard_alphabet() {
        assert_eq!(base64url_decode("aGk="), Some(b"hi".to_vec()));
        assert_eq!(base64url_decode("aGk"), Some(b"hi".to_vec()));
        assert_eq!(base64url_decode("a+b/"), base64url_decode("a-b_"));
        assert_eq!(base64url_decode("a"), None);
        assert_eq!(base64url_decode("a=b"), None);
        assert_eq!(base64url_decode("!!!!"), None);
    }
}
