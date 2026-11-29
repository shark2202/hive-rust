//! Static social-limit table and effective-limit resolution.
//!
//! Parity: `framework/rate_limiter.py::_LIMITS`, `_clamp`, `_resolve_limit`,
//! `_min_delay`, `get_all_limits`. Reference: `go_hive/go-hive/internal/
//! ratelimit/rate_limiter.go` (`limits`, `resolveLimitFrom`, `getAllLimits`).

use std::collections::BTreeMap;
use std::sync::Arc;

use hive_home::Home;
use serde::Serialize;
use serde_json::{Map, Value};

/// One counting window, in upstream check order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    Hourly,
    Daily,
    Weekly,
}

impl Window {
    /// Upstream window name (`hourly`/`daily`/`weekly`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Hourly => "hourly",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
        }
    }

    /// Window length in seconds.
    pub fn seconds(self) -> f64 {
        match self {
            Self::Hourly => 3_600.0,
            Self::Daily => 86_400.0,
            Self::Weekly => 604_800.0,
        }
    }

    /// Upstream `halt_campaign` flag for a tripped window.
    pub fn halts_campaign(self) -> bool {
        !matches!(self, Self::Hourly)
    }

    /// The `count`/`limit` JSON field names for this window.
    pub fn fields(self) -> (&'static str, &'static str) {
        match self {
            Self::Hourly => ("hourly_count", "hourly_limit"),
            Self::Daily => ("daily_count", "daily_limit"),
            Self::Weekly => ("weekly_count", "weekly_limit"),
        }
    }
}

impl std::fmt::Display for Window {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name())
    }
}

/// The three upstream windows, in check order.
pub const WINDOWS: [Window; 3] = [Window::Hourly, Window::Daily, Window::Weekly];

/// One `(platform, action)` row of the upstream limit table.
#[derive(Clone, Copy, Debug)]
pub struct LimitEntry {
    pub platform: &'static str,
    pub action: &'static str,
    pub hourly_default: Option<i64>,
    pub hourly_max: Option<i64>,
    pub daily_default: Option<i64>,
    pub daily_max: Option<i64>,
    pub weekly_default: Option<i64>,
    pub weekly_max: Option<i64>,
    pub min_delay_s: i64,
}

impl LimitEntry {
    /// The default for `window` (upstream `{window}_default`).
    pub fn window_default(&self, window: Window) -> Option<i64> {
        match window {
            Window::Hourly => self.hourly_default,
            Window::Daily => self.daily_default,
            Window::Weekly => self.weekly_default,
        }
    }

    /// The hard ceiling for `window` (upstream `{window}_max`).
    pub fn window_max(&self, window: Window) -> Option<i64> {
        match window {
            Window::Hourly => self.hourly_max,
            Window::Daily => self.daily_max,
            Window::Weekly => self.weekly_max,
        }
    }
}

const fn entry(
    platform: &'static str,
    action: &'static str,
    hourly: (Option<i64>, Option<i64>),
    daily: (Option<i64>, Option<i64>),
    weekly: (Option<i64>, Option<i64>),
    min_delay_s: i64,
) -> LimitEntry {
    LimitEntry {
        platform,
        action,
        hourly_default: hourly.0,
        hourly_max: hourly.1,
        daily_default: daily.0,
        daily_max: daily.1,
        weekly_default: weekly.0,
        weekly_max: weekly.1,
        min_delay_s,
    }
}

/// Every defined limit, in upstream insertion order (also the `get_all_limits`
/// output order).
///
/// Parity: `framework/rate_limiter.py::_LIMITS`.
pub const LIMITS: [LimitEntry; 8] = [
    entry(
        "linkedin",
        "profile_view",
        (Some(25), Some(100)),
        (Some(150), Some(400)),
        (None, None),
        5,
    ),
    entry(
        "linkedin",
        "invite",
        (Some(10), Some(25)),
        (Some(50), Some(125)),
        (Some(200), Some(500)),
        30,
    ),
    entry(
        "linkedin",
        "message",
        (Some(20), Some(80)),
        (Some(60), Some(200)),
        (None, None),
        15,
    ),
    entry(
        "linkedin",
        "comment",
        (Some(8), Some(30)),
        (Some(50), Some(150)),
        (None, None),
        20,
    ),
    entry(
        "x",
        "reply",
        (Some(10), Some(30)),
        (Some(50), Some(150)),
        (None, None),
        30,
    ),
    entry(
        "x",
        "dm",
        (Some(20), Some(80)),
        (Some(60), Some(200)),
        (None, None),
        20,
    ),
    entry(
        "x",
        "post",
        (Some(5), Some(25)),
        (Some(30), Some(125)),
        (None, None),
        60,
    ),
    entry(
        "instagram",
        "dm",
        (Some(16), Some(40)),
        (Some(80), Some(150)),
        (Some(300), Some(500)),
        45,
    ),
];

/// Look up a table entry, lowercasing both names like upstream.
pub fn lookup(platform: &str, action: &str) -> Option<&'static LimitEntry> {
    let platform = platform.to_lowercase();
    let action = action.to_lowercase();
    LIMITS
        .iter()
        .find(|entry| entry.platform == platform && entry.action == action)
}

/// Upstream `_clamp`: cap at the ceiling when one exists.
pub fn clamp(value: i64, ceiling: Option<i64>) -> i64 {
    match ceiling {
        Some(ceiling) if value > ceiling => ceiling,
        _ => value,
    }
}

/// Python `int(text)` for a plain decimal string.
///
/// Accepts surrounding whitespace, an optional sign and single underscores
/// between digits (`"1_000"`); rejects anything else. Values beyond `i64`
/// saturate instead of failing a clamp (Python integers are unbounded).
pub fn py_int(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (negative, body) = match trimmed.as_bytes()[0] {
        b'+' => (false, &trimmed[1..]),
        b'-' => (true, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if body.is_empty() {
        return None;
    }
    let mut digits = String::with_capacity(body.len());
    let mut previous_was_digit = false;
    for (index, character) in body.char_indices() {
        if character.is_ascii_digit() {
            digits.push(character);
            previous_was_digit = true;
        } else if character == '_' && previous_was_digit {
            let next = body[index + 1..].chars().next();
            if next.is_some_and(|next| next.is_ascii_digit()) {
                previous_was_digit = false;
            } else {
                return None;
            }
        } else {
            return None;
        }
    }
    if !previous_was_digit {
        return None;
    }
    let magnitude: i128 = digits.parse().ok()?;
    let signed = if negative { -magnitude } else { magnitude };
    Some(signed.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

/// Python `int(value)` for JSON values: booleans, integral floats and numeric
/// strings convert; null, arrays, objects, NaN and infinities do not.
pub fn coerce_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Some(int);
            }
            if let Some(unsigned) = number.as_u64() {
                return Some(unsigned.min(i64::MAX as u64) as i64);
            }
            let float = number.as_f64()?;
            if !float.is_finite() {
                return None;
            }
            Some(float.trunc().clamp(i64::MIN as f64, i64::MAX as f64) as i64)
        }
        Value::String(text) => py_int(text),
        _ => None,
    }
}

/// Python `round(value, 1)`.
///
/// CPython renders the exact binary value to decimal and rounds half-to-even.
/// We do the same from a correctly-rounded 20-decimal rendering: an exact tie
/// is impossible for a non-integral binary float (0.05 is not representable),
/// so 20 places carry enough information to make the decision.
pub fn py_round1(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let rendered = format!("{value:.20}");
    round_decimal(&rendered, 1).parse::<f64>().unwrap_or(value)
}

fn round_decimal(text: &str, places: usize) -> String {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (integer, fraction) = match body.split_once('.') {
        Some((integer, fraction)) => (integer, fraction),
        None => (body, ""),
    };
    let fraction: Vec<u8> = fraction.bytes().filter(u8::is_ascii_digit).collect();
    let mut kept: Vec<u8> = integer.bytes().filter(u8::is_ascii_digit).collect();
    if kept.is_empty() {
        kept.push(b'0');
    }
    for index in 0..places {
        kept.push(fraction.get(index).copied().unwrap_or(b'0'));
    }
    let rest = if places < fraction.len() {
        &fraction[places..]
    } else {
        &[]
    };
    let round_up = match rest.first() {
        None => false,
        Some(b'5') if rest[1..].iter().all(|digit| *digit == b'0') => {
            // Half-to-even: bump only when the last kept digit is odd.
            kept.last().is_some_and(|digit| (digit - b'0') % 2 == 1)
        }
        Some(digit) if *digit >= b'5' => true,
        Some(_) => false,
    };
    if round_up {
        let mut index = kept.len();
        loop {
            if index == 0 {
                kept.insert(0, b'1');
                break;
            }
            index -= 1;
            if kept[index] == b'9' {
                kept[index] = b'0';
            } else {
                kept[index] += 1;
                break;
            }
        }
    }
    let split = kept.len() - places;
    let mut out = String::with_capacity(kept.len() + 2);
    if negative {
        out.push('-');
    }
    out.push_str(std::str::from_utf8(&kept[..split]).unwrap_or("0"));
    if places > 0 {
        out.push('.');
        out.push_str(std::str::from_utf8(&kept[split..]).unwrap_or("0"));
    }
    out
}

/// Environment variable source, injectable so tests never mutate the process
/// environment.
pub trait Env: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
}

/// The real process environment (`os.environ`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessEnv;

impl Env for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// A fixed environment map for tests and embedded callers.
#[derive(Clone, Debug, Default)]
pub struct MapEnv {
    values: BTreeMap<String, String>,
}

impl MapEnv {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.values.insert(name.into(), value.into());
        self
    }
}

impl Env for MapEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }
}

/// The flat `rate_limits` overrides (`{"linkedin.invite.daily": 20}`).
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    values: Map<String, Value>,
}

impl Overrides {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_map(values: Map<String, Value>) -> Self {
        Self { values }
    }

    /// Read the `rate_limits` section from `configuration.json`.
    ///
    /// Parity: `framework/rate_limiter.py::_get_config_overrides`; a missing
    /// file, bad JSON or non-object section reads as empty.
    pub fn from_home(home: &Home) -> Self {
        hive_conf::section(home, "rate_limits").map_or_else(Self::new, Self::from_map)
    }

    pub fn insert(&mut self, key: impl Into<String>, value: Value) {
        self.values.insert(key.into(), value);
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Deferred overrides reader; the process policy re-reads `configuration.json`
/// per resolution like Python's `get_hive_config()` call.
pub type OverridesFn = Arc<dyn Fn() -> Overrides + Send + Sync>;

/// Effective-limit resolver: env var > configuration > default, clamped to the
/// per-window ceiling.
#[derive(Clone)]
pub struct LimitPolicy {
    env: Arc<dyn Env>,
    overrides: OverridesFn,
}

impl LimitPolicy {
    /// Production policy: the process environment and `HIVE_HOME`.
    pub fn process() -> Self {
        Self {
            env: Arc::new(ProcessEnv),
            overrides: Arc::new(|| {
                hive_home::resolve()
                    .map(|home| Overrides::from_home(&home))
                    .unwrap_or_default()
            }),
        }
    }

    /// Explicit sources (tests, embedded callers).
    pub fn with_sources(env: Arc<dyn Env>, overrides: OverridesFn) -> Self {
        Self { env, overrides }
    }

    /// Fixed env and overrides.
    pub fn fixed(env: MapEnv, overrides: Overrides) -> Self {
        Self {
            env: Arc::new(env),
            overrides: Arc::new(move || overrides.clone()),
        }
    }

    /// Read the effective limit for `window`.
    ///
    /// Priority is env var > `configuration.json` > default; env values are
    /// clamped to the ceiling, config values are floored at 1 (and not
    /// clamped, matching upstream).
    ///
    /// Parity: `framework/rate_limiter.py::_resolve_limit`.
    pub fn resolve(&self, platform: &str, action: &str, window: Window) -> Option<i64> {
        let entry = lookup(platform, action)?;
        let default = entry.window_default(window)?;
        let ceiling = entry.window_max(window);

        let env_name = format!(
            "HIVE_RATE_{}_{}_{}",
            platform.to_uppercase(),
            action.to_uppercase(),
            window.name().to_uppercase()
        );
        if let Some(raw) = self.env.get(&env_name)
            && let Some(value) = py_int(&raw)
        {
            return Some(clamp(value, ceiling));
        }

        let config_key = format!(
            "{}.{}.{}",
            platform.to_lowercase(),
            action.to_lowercase(),
            window.name()
        );
        if let Some(value) = (self.overrides)().get(&config_key)
            && let Some(value) = coerce_int(value)
        {
            return Some(value.max(1));
        }

        Some(default)
    }

    /// Minimum delay between two actions of the same kind.
    ///
    /// Parity: `framework/rate_limiter.py::_min_delay`.
    pub fn min_delay(&self, platform: &str, action: &str) -> f64 {
        lookup(platform, action).map_or(0.0, |entry| entry.min_delay_s as f64)
    }

    /// Every defined limit with its effective and ceiling values.
    ///
    /// Parity: `framework/rate_limiter.py::get_all_limits`.
    pub fn all_limits(&self) -> Vec<LimitRow> {
        LIMITS
            .iter()
            .map(|entry| {
                let mut row = LimitRow {
                    platform: entry.platform,
                    action_type: entry.action,
                    min_delay_s: entry.min_delay_s,
                    hourly: None,
                    hourly_max: None,
                    hourly_default: None,
                    daily: None,
                    daily_max: None,
                    daily_default: None,
                    weekly: None,
                    weekly_max: None,
                    weekly_default: None,
                };
                for window in WINDOWS {
                    let Some(default) = entry.window_default(window) else {
                        continue;
                    };
                    let effective = self.resolve(entry.platform, entry.action, window);
                    apply_window(
                        &mut row,
                        window,
                        effective,
                        entry.window_max(window),
                        default,
                    );
                }
                row
            })
            .collect()
    }
}

fn apply_window(
    row: &mut LimitRow,
    window: Window,
    effective: Option<i64>,
    ceiling: Option<i64>,
    default: i64,
) {
    let effective = Some(effective.unwrap_or(default));
    match window {
        Window::Hourly => {
            row.hourly = effective;
            row.hourly_max = ceiling;
            row.hourly_default = Some(default);
        }
        Window::Daily => {
            row.daily = effective;
            row.daily_max = ceiling;
            row.daily_default = Some(default);
        }
        Window::Weekly => {
            row.weekly = effective;
            row.weekly_max = ceiling;
            row.weekly_default = Some(default);
        }
    }
}

/// One `get_all_limits` row.
///
/// Window fields are skipped when the action has no limit for that window, so
/// the JSON shape matches the upstream dict exactly (key order included).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LimitRow {
    pub platform: &'static str,
    pub action_type: &'static str,
    pub min_delay_s: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hourly: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hourly_max: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hourly_default: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_max: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_default: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly_max: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly_default: Option<i64>,
}

/// Effective limit with the process environment and `HIVE_HOME` config.
pub fn resolve_limit(platform: &str, action: &str, window: Window) -> Option<i64> {
    LimitPolicy::process().resolve(platform, action, window)
}

/// Minimum delay with no policy state.
pub fn min_delay(platform: &str, action: &str) -> f64 {
    LimitPolicy::fixed(MapEnv::new(), Overrides::new()).min_delay(platform, action)
}

/// Every defined limit with the effective process configuration.
pub fn all_limits() -> Vec<LimitRow> {
    LimitPolicy::process().all_limits()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(env: MapEnv, overrides: Overrides) -> LimitPolicy {
        LimitPolicy::fixed(env, overrides)
    }

    fn overrides_from(value: Value) -> Overrides {
        match value {
            Value::Object(map) => Overrides::from_map(map),
            _ => Overrides::new(),
        }
    }

    // ── py_int / coerce_int ──────────────────────────────────────────

    // Parity: Python `int()` string rules used by `_resolve_limit`.
    #[test]
    fn py_int_matches_python_string_rules() {
        assert_eq!(py_int("20"), Some(20));
        assert_eq!(py_int("  +20 "), Some(20));
        assert_eq!(py_int("-5"), Some(-5));
        assert_eq!(py_int("1_000"), Some(1000));
        assert_eq!(py_int("1__0"), None);
        assert_eq!(py_int("_10"), None);
        assert_eq!(py_int("10_"), None);
        assert_eq!(py_int("10.0"), None);
        assert_eq!(py_int("not_a_number"), None);
        assert_eq!(py_int(""), None);
        assert_eq!(py_int("   "), None);
        assert_eq!(py_int("0x10"), None);
    }

    // Parity: Python `int()` on JSON values (`True` is an int subclass).
    #[test]
    fn coerce_int_matches_python_json_values() {
        assert_eq!(coerce_int(&json!(20)), Some(20));
        assert_eq!(coerce_int(&json!(20.9)), Some(20));
        assert_eq!(coerce_int(&json!(-3.7)), Some(-3));
        assert_eq!(coerce_int(&json!(true)), Some(1));
        assert_eq!(coerce_int(&json!(false)), Some(0));
        assert_eq!(coerce_int(&json!("25")), Some(25));
        assert_eq!(coerce_int(&json!("2.7")), None);
        assert_eq!(coerce_int(&json!(null)), None);
        assert_eq!(coerce_int(&json!({"a": 1})), None);
    }

    // ── py_round1 ────────────────────────────────────────────────────

    // Parity: Python `round(value, 1)` is half-to-even on the binary value.
    #[test]
    fn round1_matches_python_half_even() {
        assert_eq!(py_round1(0.15), 0.1);
        assert_eq!(py_round1(0.25), 0.2);
        assert_eq!(py_round1(2.25), 2.2);
        assert_eq!(py_round1(2.35), 2.4);
        assert_eq!(py_round1(0.05), 0.1);
        assert_eq!(py_round1(25.04), 25.0);
        assert_eq!(py_round1(25.06), 25.1);
        assert_eq!(py_round1(60.0), 60.0);
        assert_eq!(py_round1(-0.04), -0.0);
        assert_eq!(py_round1(0.0), 0.0);
        // 9.95 is just below the tie in binary; Python gives 9.9.
        assert_eq!(py_round1(9.95), 9.9);
    }

    // ── clamp ────────────────────────────────────────────────────────

    #[test]
    fn clamp_respects_ceiling_only() {
        assert_eq!(clamp(999, Some(125)), 125);
        assert_eq!(clamp(20, Some(125)), 20);
        assert_eq!(clamp(-5, Some(125)), -5);
        assert_eq!(clamp(999, None), 999);
    }

    // ── resolution priority ──────────────────────────────────────────

    // Parity: core/tests/test_social_rate_limiter.py::test_env_var_raises_limit
    #[test]
    fn env_var_raises_limit() {
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "20"),
            Overrides::new(),
        );
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Daily),
            Some(20)
        );
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_env_var_clamped_to_ceiling
    #[test]
    fn env_var_clamped_to_ceiling() {
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "999"),
            Overrides::new(),
        );
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Daily),
            Some(125)
        );
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_env_var_invalid_falls_back_to_default
    #[test]
    fn env_var_invalid_falls_back_to_default() {
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "not_a_number"),
            Overrides::new(),
        );
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Daily),
            Some(50)
        );
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_env_var_weekly_clamped
    #[test]
    fn env_var_weekly_clamped() {
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_WEEKLY", "999"),
            Overrides::new(),
        );
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Weekly),
            Some(500)
        );
    }

    // Parity: upstream does not floor env values at 1 (`_clamp` caps only).
    #[test]
    fn env_var_is_not_floored_at_one() {
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_X_REPLY_HOURLY", "-5"),
            Overrides::new(),
        );
        assert_eq!(policy.resolve("x", "reply", Window::Hourly), Some(-5));
    }

    // Parity-exempt: upstream has no test for the configuration-file middle.
    #[test]
    fn configuration_sits_between_env_and_defaults() {
        let overrides = overrides_from(json!({
            "linkedin.invite.daily": 20.0,
            "linkedin.invite.weekly": 9999,
            "x.reply.hourly": 0,
        }));

        let configured = policy(MapEnv::new(), overrides);
        assert_eq!(
            configured.resolve("linkedin", "invite", Window::Daily),
            Some(20)
        );
        // Config values are not clamped to the ceiling upstream.
        assert_eq!(
            configured.resolve("linkedin", "invite", Window::Weekly),
            Some(9999)
        );
        // ... but they are floored at 1.
        assert_eq!(configured.resolve("x", "reply", Window::Hourly), Some(1));
        // Untouched entries keep their default.
        assert_eq!(
            configured.resolve("linkedin", "message", Window::Daily),
            Some(60)
        );

        let with_env = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "30"),
            Overrides::new(),
        );
        assert_eq!(
            with_env.resolve("linkedin", "invite", Window::Daily),
            Some(30)
        );
    }

    // Parity-exempt: upstream has no test for invalid configuration values.
    #[test]
    fn invalid_configuration_values_fall_back_to_default() {
        let overrides = overrides_from(json!({
            "linkedin.invite.daily": "abc",
            "linkedin.invite.weekly": null,
            "x.reply.hourly": {"nested": 1},
        }));
        let policy = policy(MapEnv::new(), overrides);
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Daily),
            Some(50)
        );
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Weekly),
            Some(200)
        );
        assert_eq!(policy.resolve("x", "reply", Window::Hourly), Some(10));
    }

    // Parity: `_resolve_limit` returns None before reading overrides when the
    // window has no default (so an env var cannot invent a weekly limit).
    #[test]
    fn window_without_default_stays_none() {
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_PROFILE_VIEW_WEEKLY", "10"),
            Overrides::new(),
        );
        assert_eq!(
            policy.resolve("linkedin", "profile_view", Window::Weekly),
            None
        );
    }

    #[test]
    fn unknown_platform_or_action_has_no_limits() {
        let policy = policy(MapEnv::new(), Overrides::new());
        assert_eq!(policy.resolve("tiktok", "dance", Window::Daily), None);
        assert_eq!(policy.min_delay("tiktok", "dance"), 0.0);
    }

    #[test]
    fn lookup_is_case_insensitive() {
        let policy = policy(MapEnv::new(), Overrides::new());
        assert_eq!(
            policy.resolve("LinkedIn", "Invite", Window::Daily),
            Some(50)
        );
        assert_eq!(policy.min_delay("X", "POST"), 60.0);
    }

    #[test]
    fn env_name_uses_the_requested_case() {
        // Upstream uppercases whatever the caller passed; `check` lowercases
        // first, so the canonical name wins.
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "20"),
            Overrides::new(),
        );
        assert_eq!(
            policy.resolve("LinkedIn", "Invite", Window::Daily),
            Some(20)
        );
    }

    // ── min_delay table ──────────────────────────────────────────────

    // Parity: core/tests/test_social_rate_limiter.py::test_min_delay_values
    #[test]
    fn min_delay_values_match_upstream() {
        let policy = policy(MapEnv::new(), Overrides::new());
        assert_eq!(policy.min_delay("linkedin", "invite"), 30.0);
        assert_eq!(policy.min_delay("linkedin", "message"), 15.0);
        assert_eq!(policy.min_delay("x", "reply"), 30.0);
        assert_eq!(policy.min_delay("x", "dm"), 20.0);
        assert_eq!(policy.min_delay("x", "post"), 60.0);
        assert_eq!(policy.min_delay("unknown", "action"), 0.0);
    }

    // ── all_limits ───────────────────────────────────────────────────

    // Parity: `get_all_limits` row shape (window fields only when defined).
    #[test]
    fn all_limits_rows_match_upstream_shape() {
        let policy = policy(MapEnv::new(), Overrides::new());
        let rows = policy.all_limits();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].platform, "linkedin");
        assert_eq!(rows[0].action_type, "profile_view");
        assert_eq!(rows[0].min_delay_s, 5);
        assert_eq!(rows[0].hourly, Some(25));
        assert_eq!(rows[0].hourly_max, Some(100));
        assert_eq!(rows[0].hourly_default, Some(25));
        assert_eq!(rows[0].daily, Some(150));
        assert_eq!(rows[0].daily_max, Some(400));
        assert_eq!(rows[0].daily_default, Some(150));
        assert_eq!(rows[0].weekly, None);
        assert_eq!(rows[0].weekly_max, None);
        assert_eq!(rows[0].weekly_default, None);

        let invite = &rows[1];
        assert_eq!(invite.weekly, Some(200));
        assert_eq!(invite.weekly_max, Some(500));
        assert_eq!(invite.weekly_default, Some(200));
        assert_eq!(invite.min_delay_s, 30);

        let last = rows.last().unwrap();
        assert_eq!(last.platform, "instagram");
        assert_eq!(last.action_type, "dm");
        assert_eq!(last.min_delay_s, 45);
    }

    // Parity-exempt: overrides reflected in `get_all_limits` (middle tier).
    #[test]
    fn all_limits_reports_effective_overrides() {
        let overrides = overrides_from(json!({
            "linkedin.invite.daily": 17,
            "linkedin.invite.weekly": 400,
        }));
        let policy = policy(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "21"),
            overrides,
        );
        let rows = policy.all_limits();
        let invite = &rows[1];
        // Env wins for daily, config wins for weekly.
        assert_eq!(invite.daily, Some(21));
        assert_eq!(invite.weekly, Some(400));
    }

    // Parity: `get_all_limits` JSON keys skip undefined windows.
    #[test]
    fn all_limits_json_skips_missing_windows() {
        let policy = policy(MapEnv::new(), Overrides::new());
        let value = serde_json::to_value(policy.all_limits()).unwrap();
        let first = &value[0];
        assert_eq!(first["platform"], "linkedin");
        assert_eq!(first["min_delay_s"], 5);
        assert!(first.get("weekly").is_none());
        assert!(first.get("weekly_max").is_none());
        assert!(first.get("weekly_default").is_none());
        assert_eq!(first["daily_max"], 400);

        let invite = &value[1];
        assert_eq!(invite["weekly"], 200);
        assert_eq!(invite["weekly_max"], 500);
    }

    #[test]
    fn overrides_read_from_configuration_json() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        fs::create_dir_all(&home.root).unwrap();
        fs::write(
            home.configuration_file(),
            serde_json::to_vec(&json!({
                "rate_limits": {"linkedin.invite.daily": 22},
            }))
            .unwrap(),
        )
        .unwrap();

        let overrides = Overrides::from_home(&home);
        let policy = policy(MapEnv::new(), overrides);
        assert_eq!(
            policy.resolve("linkedin", "invite", Window::Daily),
            Some(22)
        );
    }

    #[test]
    fn missing_configuration_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("absent"));
        assert!(Overrides::from_home(&home).is_empty());
    }
}
