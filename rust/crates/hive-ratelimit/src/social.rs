//! Per-account, per-action social rate limiter backed by SQLite.
//!
//! Parity: `framework/rate_limiter.py::SocialRateLimiter`. Reference:
//! `go_hive/go-hive/internal/ratelimit/rate_limiter.go`. The `actions` table
//! and its `idx_actions_lookup` index are the on-disk contract (ADR-004).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hive_home::Home;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::RateLimitError;
use crate::limits::{LimitPolicy, Window, py_round1};

/// Default database file name under `HIVE_HOME`.
pub const DEFAULT_DB_FILE: &str = "social_rate_limits.db";

/// Upstream schema, verbatim.
///
/// Parity: `framework/rate_limiter.py::_SCHEMA`.
pub const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS actions (
    id           INTEGER PRIMARY KEY,
    platform     TEXT    NOT NULL,
    account_id   TEXT    NOT NULL,
    action_type  TEXT    NOT NULL,
    target_id    TEXT,
    performed_at REAL    NOT NULL,
    session_id   TEXT
);
CREATE INDEX IF NOT EXISTS idx_actions_lookup
    ON actions(platform, account_id, action_type, performed_at);
";

/// Injected wall clock returning Python-shaped epoch seconds.
pub type NowFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// The production clock (`time.time()` shape, including `HIVE_FAKE_NOW`).
pub fn system_now() -> NowFn {
    Arc::new(hive_foundation::clock::epoch_seconds as fn() -> f64)
}

/// `HIVE_HOME/social_rate_limits.db`.
pub fn default_db_path() -> Result<PathBuf, RateLimitError> {
    Ok(default_db_path_in(&hive_home::resolve()?))
}

/// `home.root/social_rate_limits.db`.
pub fn default_db_path_in(home: &Home) -> PathBuf {
    home.root.join(DEFAULT_DB_FILE)
}

/// Result of [`SocialRateLimiter::check`].
///
/// Serialization reproduces the upstream dicts field-for-field: rejected
/// results only carry the window that tripped, allowed results carry all six
/// count/limit pairs (null where a window has no limit).
#[derive(Clone, Debug, PartialEq)]
pub struct CheckResult {
    pub allowed: bool,
    pub reason: Option<String>,
    pub retry_after_seconds: Option<f64>,
    pub min_delay_seconds: Option<f64>,
    pub halt_campaign: Option<bool>,
    pub hourly_count: Option<i64>,
    pub hourly_limit: Option<i64>,
    pub daily_count: Option<i64>,
    pub daily_limit: Option<i64>,
    pub weekly_count: Option<i64>,
    pub weekly_limit: Option<i64>,
}

impl CheckResult {
    /// Whether the action may proceed.
    pub fn is_allowed(&self) -> bool {
        self.allowed
    }

    fn allowed(
        hourly: (Option<i64>, Option<i64>),
        daily: (Option<i64>, Option<i64>),
        weekly: (Option<i64>, Option<i64>),
    ) -> Self {
        Self {
            allowed: true,
            reason: None,
            retry_after_seconds: None,
            min_delay_seconds: None,
            halt_campaign: None,
            hourly_count: hourly.0,
            hourly_limit: hourly.1,
            daily_count: daily.0,
            daily_limit: daily.1,
            weekly_count: weekly.0,
            weekly_limit: weekly.1,
        }
    }

    fn too_fast(retry_after_seconds: f64, min_delay_seconds: f64) -> Self {
        Self {
            allowed: false,
            reason: Some("too_fast".to_string()),
            retry_after_seconds: Some(retry_after_seconds),
            min_delay_seconds: Some(min_delay_seconds),
            halt_campaign: Some(false),
            hourly_count: None,
            hourly_limit: None,
            daily_count: None,
            daily_limit: None,
            weekly_count: None,
            weekly_limit: None,
        }
    }

    fn window_limit(window: Window, count: i64, limit: i64, retry_after_seconds: f64) -> Self {
        let mut result = Self {
            allowed: false,
            reason: Some(format!("{}_limit_reached", window.name())),
            retry_after_seconds: Some(retry_after_seconds),
            min_delay_seconds: None,
            halt_campaign: Some(window.halts_campaign()),
            hourly_count: None,
            hourly_limit: None,
            daily_count: None,
            daily_limit: None,
            weekly_count: None,
            weekly_limit: None,
        };
        match window {
            Window::Hourly => {
                result.hourly_count = Some(count);
                result.hourly_limit = Some(limit);
            }
            Window::Daily => {
                result.daily_count = Some(count);
                result.daily_limit = Some(limit);
            }
            Window::Weekly => {
                result.weekly_count = Some(count);
                result.weekly_limit = Some(limit);
            }
        }
        result
    }

    /// The upstream dict, in insertion order.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("allowed".to_string(), Value::Bool(self.allowed));
        if let Some(reason) = &self.reason {
            map.insert("reason".to_string(), Value::String(reason.clone()));
            if self.min_delay_seconds.is_some() {
                insert_number(&mut map, "retry_after_seconds", self.retry_after_seconds);
                insert_number(&mut map, "min_delay_seconds", self.min_delay_seconds);
                insert_bool(&mut map, "halt_campaign", self.halt_campaign);
            } else {
                for (window, count, limit) in [
                    (Window::Hourly, self.hourly_count, self.hourly_limit),
                    (Window::Daily, self.daily_count, self.daily_limit),
                    (Window::Weekly, self.weekly_count, self.weekly_limit),
                ] {
                    let (count_field, limit_field) = window.fields();
                    if let Some(count) = count {
                        map.insert(count_field.to_string(), Value::from(count));
                    }
                    if let Some(limit) = limit {
                        map.insert(limit_field.to_string(), Value::from(limit));
                    }
                }
                insert_number(&mut map, "retry_after_seconds", self.retry_after_seconds);
                insert_bool(&mut map, "halt_campaign", self.halt_campaign);
            }
        } else {
            for (field, value) in [
                ("hourly_count", self.hourly_count),
                ("hourly_limit", self.hourly_limit),
                ("daily_count", self.daily_count),
                ("daily_limit", self.daily_limit),
                ("weekly_count", self.weekly_count),
                ("weekly_limit", self.weekly_limit),
            ] {
                map.insert(field.to_string(), value.map_or(Value::Null, Value::from));
            }
        }
        Value::Object(map)
    }
}

fn insert_number(map: &mut Map<String, Value>, key: &str, value: Option<f64>) {
    let value = value
        .and_then(serde_json::Number::from_f64)
        .map_or(Value::Null, Value::Number);
    map.insert(key.to_string(), value);
}

fn insert_bool(map: &mut Map<String, Value>, key: &str, value: Option<bool>) {
    map.insert(key.to_string(), Value::Bool(value.unwrap_or(false)));
}

impl Serialize for CheckResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.to_json().serialize(serializer)
    }
}

/// SQLite-backed social limiter.
pub struct SocialRateLimiter {
    db_path: PathBuf,
    policy: LimitPolicy,
    now: NowFn,
}

impl SocialRateLimiter {
    /// Open (or create) the database at `db_path`, using the process
    /// environment and `HIVE_HOME` configuration for overrides.
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, RateLimitError> {
        Self::open_with(db_path, LimitPolicy::process(), system_now())
    }

    /// Open the default `HIVE_HOME/social_rate_limits.db`.
    ///
    /// Parity: `framework/rate_limiter.py::SocialRateLimiter.__init__` with
    /// `db_path=None`.
    pub fn open_default() -> Result<Self, RateLimitError> {
        Self::open(default_db_path()?)
    }

    /// Open the default path with explicit policy and clock.
    pub fn open_default_with(policy: LimitPolicy, now: NowFn) -> Result<Self, RateLimitError> {
        Self::open_with(default_db_path()?, policy, now)
    }

    /// Open with explicit policy and clock (tests, embedded callers).
    pub fn open_with(
        db_path: impl AsRef<Path>,
        policy: LimitPolicy,
        now: NowFn,
    ) -> Result<Self, RateLimitError> {
        let expanded = hive_home::expand_user(&db_path.as_ref().to_string_lossy())?;
        if let Some(parent) = expanded.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let limiter = Self {
            db_path: expanded,
            policy,
            now,
        };
        limiter.ensure_schema()?;
        Ok(limiter)
    }

    /// The database file in use.
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Return whether `action_type` is currently allowed.
    ///
    /// Checks the minimum delay since the last action of the same kind first,
    /// then the hourly → daily → weekly windows.
    ///
    /// Parity: `framework/rate_limiter.py::SocialRateLimiter.check`.
    pub fn check(
        &self,
        platform: &str,
        account_id: &str,
        action_type: &str,
    ) -> Result<CheckResult, RateLimitError> {
        let platform = platform.to_lowercase();
        let action_type = action_type.to_lowercase();
        let now = (self.now)();

        let con = self.connect()?;

        let delay = self.policy.min_delay(&platform, &action_type);
        if delay > 0.0 {
            let last: Option<f64> = con
                .query_row(
                    "SELECT performed_at FROM actions WHERE platform = ? AND account_id = ? AND action_type = ? ORDER BY performed_at DESC LIMIT 1",
                    params![platform, account_id, action_type],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(performed_at) = last {
                let elapsed = now - performed_at;
                if elapsed < delay {
                    return Ok(CheckResult::too_fast(py_round1(delay - elapsed), delay));
                }
            }
        }

        let mut hourly: (Option<i64>, Option<i64>) = (None, None);
        let mut daily: (Option<i64>, Option<i64>) = (None, None);
        let mut weekly: (Option<i64>, Option<i64>) = (None, None);

        for window in [Window::Hourly, Window::Daily, Window::Weekly] {
            let Some(limit) = self.policy.resolve(&platform, &action_type, window) else {
                continue;
            };
            let window_start = now - window.seconds();
            let count: i64 = con.query_row(
                "SELECT COUNT(*) FROM actions WHERE platform = ? AND account_id = ? AND action_type = ? AND performed_at >= ?",
                params![platform, account_id, action_type, window_start],
                |row| row.get(0),
            )?;
            match window {
                Window::Hourly => hourly = (Some(count), Some(limit)),
                Window::Daily => daily = (Some(count), Some(limit)),
                Window::Weekly => weekly = (Some(count), Some(limit)),
            }

            if count >= limit {
                let oldest: Option<f64> = con
                    .query_row(
                        "SELECT performed_at FROM actions WHERE platform = ? AND account_id = ? AND action_type = ? AND performed_at >= ? ORDER BY performed_at ASC LIMIT 1",
                        params![platform, account_id, action_type, window_start],
                        |row| row.get(0),
                    )
                    .optional()?;
                let mut retry_after = match oldest {
                    Some(oldest) => py_round1((oldest + window.seconds()) - now),
                    None => window.seconds(),
                };
                if retry_after < 0.0 {
                    retry_after = 0.0;
                }
                return Ok(CheckResult::window_limit(window, count, limit, retry_after));
            }
        }

        Ok(CheckResult::allowed(hourly, daily, weekly))
    }

    /// Record a successfully completed action.
    ///
    /// Parity: `framework/rate_limiter.py::SocialRateLimiter.record`.
    pub fn record(
        &self,
        platform: &str,
        account_id: &str,
        action_type: &str,
        target_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<(), RateLimitError> {
        let con = self.connect()?;
        con.execute(
            "INSERT INTO actions (platform, account_id, action_type, target_id, performed_at, session_id) VALUES (?, ?, ?, ?, ?, ?)",
            params![
                platform.to_lowercase(),
                account_id,
                action_type.to_lowercase(),
                target_id,
                (self.now)(),
                session_id
            ],
        )?;
        Ok(())
    }

    /// Action counts in the last 24 hours.
    ///
    /// Parity: `framework/rate_limiter.py::get_daily_counts`.
    pub fn get_daily_counts(
        &self,
        platform: &str,
        account_id: &str,
    ) -> Result<BTreeMap<String, i64>, RateLimitError> {
        self.counts(platform, account_id, (self.now)() - 86_400.0)
    }

    /// Action counts in the last 7 days.
    ///
    /// Parity: `framework/rate_limiter.py::get_weekly_counts`.
    pub fn get_weekly_counts(
        &self,
        platform: &str,
        account_id: &str,
    ) -> Result<BTreeMap<String, i64>, RateLimitError> {
        self.counts(platform, account_id, (self.now)() - 604_800.0)
    }

    fn counts(
        &self,
        platform: &str,
        account_id: &str,
        since: f64,
    ) -> Result<BTreeMap<String, i64>, RateLimitError> {
        let con = self.connect()?;
        let mut statement = con.prepare(
            "SELECT action_type, COUNT(*) FROM actions WHERE platform = ? AND account_id = ? AND performed_at >= ? GROUP BY action_type",
        )?;
        let rows = statement
            .query_map(params![platform.to_lowercase(), account_id, since], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
        let mut counts = BTreeMap::new();
        for row in rows {
            let (action_type, count) = row?;
            counts.insert(action_type, count);
        }
        Ok(counts)
    }

    fn connect(&self) -> Result<Connection, RateLimitError> {
        let con = Connection::open(&self.db_path)?;
        // Parity: WAL + a 5s busy timeout keep concurrent users from failing
        // immediately (`PRAGMA journal_mode = WAL`, `busy_timeout = 5000`).
        con.execute_batch("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")?;
        Ok(con)
    }

    fn ensure_schema(&self) -> Result<(), RateLimitError> {
        let con = self.connect()?;
        con.execute_batch(SCHEMA)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{MapEnv, Overrides};
    use serde_json::json;

    const FIXED_NOW: f64 = 1_800_000_000.0;

    fn fixed_now() -> NowFn {
        Arc::new(|| FIXED_NOW)
    }

    fn policy() -> LimitPolicy {
        LimitPolicy::fixed(MapEnv::new(), Overrides::new())
    }

    fn new_limiter() -> (tempfile::TempDir, SocialRateLimiter) {
        let dir = tempfile::tempdir().unwrap();
        let limiter =
            SocialRateLimiter::open_with(dir.path().join("rate_limits.db"), policy(), fixed_now())
                .unwrap();
        (dir, limiter)
    }

    fn insert_raw(
        limiter: &SocialRateLimiter,
        platform: &str,
        account: &str,
        action: &str,
        performed_at: f64,
    ) {
        let con = Connection::open(limiter.db_path()).unwrap();
        con.execute(
            "INSERT INTO actions (platform, account_id, action_type, performed_at) VALUES (?, ?, ?, ?)",
            params![platform, account, action, performed_at],
        )
        .unwrap();
    }

    fn check(
        limiter: &SocialRateLimiter,
        platform: &str,
        account: &str,
        action: &str,
    ) -> CheckResult {
        limiter.check(platform, account, action).unwrap()
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_creates_db_and_table
    #[test]
    fn creates_db_table_and_index() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("sub").join("rate_limits.db");
        let limiter = SocialRateLimiter::open_with(&db_path, policy(), fixed_now()).unwrap();
        assert!(db_path.exists());
        assert_eq!(limiter.db_path(), db_path);

        let con = Connection::open(&db_path).unwrap();
        let mut names: Vec<String> = con
            .prepare("SELECT name FROM sqlite_master WHERE type IN ('table', 'index')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        names.sort();
        assert!(names.contains(&"actions".to_string()));
        assert!(names.contains(&"idx_actions_lookup".to_string()));

        let journal_mode: String = con
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");

        // Reopening is idempotent.
        SocialRateLimiter::open_with(&db_path, policy(), fixed_now()).unwrap();
    }

    #[test]
    fn default_db_path_lives_under_home() {
        let home = Home::new("/tmp/hive-test-home");
        assert_eq!(
            default_db_path_in(&home),
            Path::new("/tmp/hive-test-home/social_rate_limits.db")
        );
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_check_allowed_when_empty
    #[test]
    fn check_allowed_when_empty() {
        let (_dir, limiter) = new_limiter();
        let result = check(&limiter, "linkedin", "user1", "invite");
        assert!(result.allowed);
        assert_eq!(result.hourly_count, Some(0));
        assert_eq!(result.hourly_limit, Some(10));
        assert_eq!(result.daily_count, Some(0));
        assert_eq!(result.daily_limit, Some(50));
        assert_eq!(result.weekly_count, Some(0));
        assert_eq!(result.weekly_limit, Some(200));

        let value = result.to_json();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "allowed",
                "hourly_count",
                "hourly_limit",
                "daily_count",
                "daily_limit",
                "weekly_count",
                "weekly_limit"
            ]
        );
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_check_allowed_after_some_records
    #[test]
    fn check_allowed_after_some_records() {
        let (_dir, limiter) = new_limiter();
        for index in 0..5 {
            limiter
                .record(
                    "linkedin",
                    "user1",
                    "invite",
                    Some(&format!("target_{index}")),
                    None,
                )
                .unwrap();
        }
        let con = Connection::open(limiter.db_path()).unwrap();
        con.execute("DELETE FROM actions", []).unwrap();
        for index in 0..5 {
            insert_raw(
                &limiter,
                "linkedin",
                "user1",
                "invite",
                FIXED_NOW - 60.0 * f64::from(index + 1),
            );
        }

        let result = check(&limiter, "linkedin", "user1", "invite");
        assert!(result.allowed);
        assert_eq!(result.daily_count, Some(5));
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_daily_limit_blocks
    #[test]
    fn daily_limit_blocks() {
        let (_dir, limiter) = new_limiter();
        for index in 0..50 {
            insert_raw(
                &limiter,
                "linkedin",
                "acct1",
                "invite",
                FIXED_NOW - 900.0 * f64::from(index + 1),
            );
        }

        let result = check(&limiter, "linkedin", "acct1", "invite");
        assert!(!result.allowed);
        assert_eq!(result.reason.as_deref(), Some("daily_limit_reached"));
        assert_eq!(result.halt_campaign, Some(true));
        assert_eq!(result.daily_count, Some(50));
        assert_eq!(result.daily_limit, Some(50));
        assert_eq!(
            result.retry_after_seconds,
            Some(py_round1((FIXED_NOW - 900.0 * 50.0 + 86_400.0) - FIXED_NOW))
        );

        // Python's rejected dict carries only the window that tripped.
        let value = result.to_json();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "allowed",
                "reason",
                "daily_count",
                "daily_limit",
                "retry_after_seconds",
                "halt_campaign"
            ]
        );
        assert_eq!(value["halt_campaign"], true);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_daily_limit_different_accounts_independent
    #[test]
    fn daily_limit_different_accounts_independent() {
        let (_dir, limiter) = new_limiter();
        for index in 0..50 {
            insert_raw(
                &limiter,
                "linkedin",
                "acct_a",
                "invite",
                FIXED_NOW - 900.0 * f64::from(index + 1),
            );
        }

        assert!(!check(&limiter, "linkedin", "acct_a", "invite").allowed);
        assert!(check(&limiter, "linkedin", "acct_b", "invite").allowed);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_weekly_limit_blocks
    #[test]
    fn weekly_limit_blocks() {
        let (_dir, limiter) = new_limiter();
        let base = FIXED_NOW - 2.0 * 86_400.0;
        for index in 0..200 {
            insert_raw(
                &limiter,
                "linkedin",
                "user1",
                "invite",
                base - 1_800.0 * f64::from(index),
            );
        }

        let result = check(&limiter, "linkedin", "user1", "invite");
        assert!(!result.allowed);
        assert_eq!(result.reason.as_deref(), Some("weekly_limit_reached"));
        assert_eq!(result.weekly_count, Some(200));
        assert_eq!(result.weekly_limit, Some(200));
        assert_eq!(result.halt_campaign, Some(true));
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_no_weekly_limit_for_actions_without_one
    #[test]
    fn no_weekly_limit_for_actions_without_one() {
        let (_dir, limiter) = new_limiter();
        for index in 0..19 {
            insert_raw(
                &limiter,
                "linkedin",
                "user1",
                "message",
                FIXED_NOW - 3_600.0 * f64::from(index + 1),
            );
        }

        let result = check(&limiter, "linkedin", "user1", "message");
        assert!(result.allowed);
        assert_eq!(result.weekly_count, None);
        assert_eq!(result.weekly_limit, None);
        assert_eq!(result.to_json()["weekly_count"], Value::Null);
    }

    // Parity: `check` evaluates hourly before daily and weekly.
    #[test]
    fn hourly_limit_trips_before_daily() {
        let (_dir, limiter) = new_limiter();
        // linkedin comment: hourly 8, min delay 20s.
        for index in 0..8 {
            insert_raw(
                &limiter,
                "linkedin",
                "user1",
                "comment",
                FIXED_NOW - 300.0 - 40.0 * f64::from(index),
            );
        }

        let result = check(&limiter, "linkedin", "user1", "comment");
        assert!(!result.allowed);
        assert_eq!(result.reason.as_deref(), Some("hourly_limit_reached"));
        assert_eq!(result.hourly_count, Some(8));
        assert_eq!(result.hourly_limit, Some(8));
        assert_eq!(result.halt_campaign, Some(false));
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_min_delay_blocks_too_fast
    #[test]
    fn min_delay_blocks_too_fast() {
        let (_dir, limiter) = new_limiter();
        insert_raw(&limiter, "linkedin", "user1", "invite", FIXED_NOW - 5.0);

        let result = check(&limiter, "linkedin", "user1", "invite");
        assert!(!result.allowed);
        assert_eq!(result.reason.as_deref(), Some("too_fast"));
        assert_eq!(result.halt_campaign, Some(false));
        assert_eq!(result.min_delay_seconds, Some(30.0));
        assert_eq!(result.retry_after_seconds, Some(25.0));

        let value = result.to_json();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "allowed",
                "reason",
                "retry_after_seconds",
                "min_delay_seconds",
                "halt_campaign"
            ]
        );
        assert_eq!(value["min_delay_seconds"], json!(30.0));
        assert_eq!(value["retry_after_seconds"], json!(25.0));
        // The `Serialize` impl is the same upstream dict.
        assert_eq!(serde_json::to_value(&result).unwrap(), value);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_min_delay_allows_after_enough_time
    #[test]
    fn min_delay_allows_after_enough_time() {
        let (_dir, limiter) = new_limiter();
        insert_raw(&limiter, "linkedin", "user1", "invite", FIXED_NOW - 31.0);
        assert!(check(&limiter, "linkedin", "user1", "invite").allowed);
    }

    // Parity: `round(remaining, 1)` in the too_fast path.
    #[test]
    fn min_delay_retry_after_is_rounded_to_one_decimal() {
        let (_dir, limiter) = new_limiter();
        insert_raw(&limiter, "linkedin", "user1", "invite", FIXED_NOW - 4.444);
        let result = check(&limiter, "linkedin", "user1", "invite");
        assert_eq!(result.retry_after_seconds, Some(25.6));
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_record_inserts_action
    #[test]
    fn record_inserts_action() {
        let (_dir, limiter) = new_limiter();
        limiter
            .record(
                "x",
                "@handle",
                "reply",
                Some("https://x.com/post/123"),
                Some("s1"),
            )
            .unwrap();

        let con = Connection::open(limiter.db_path()).unwrap();
        let row: (String, String, String, Option<String>, Option<String>, f64) = con
            .query_row(
                "SELECT platform, account_id, action_type, target_id, session_id, performed_at FROM actions",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(row.0, "x");
        assert_eq!(row.1, "@handle");
        assert_eq!(row.2, "reply");
        assert_eq!(row.3.as_deref(), Some("https://x.com/post/123"));
        assert_eq!(row.4.as_deref(), Some("s1"));
        assert_eq!(row.5, FIXED_NOW);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_record_normalizes_platform_and_action
    #[test]
    fn record_normalizes_platform_and_action() {
        let (_dir, limiter) = new_limiter();
        limiter
            .record("LinkedIn", "@user", "INVITE", None, None)
            .unwrap();
        let con = Connection::open(limiter.db_path()).unwrap();
        let row: (String, String) = con
            .query_row("SELECT platform, action_type FROM actions", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(row, ("linkedin".to_string(), "invite".to_string()));
    }

    // Parity: checks lowercase the platform/action before querying.
    #[test]
    fn check_is_case_insensitive() {
        let (_dir, limiter) = new_limiter();
        insert_raw(&limiter, "linkedin", "user1", "invite", FIXED_NOW - 5.0);
        let result = check(&limiter, "LinkedIn", "user1", "INVITE");
        assert_eq!(result.reason.as_deref(), Some("too_fast"));
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_get_daily_counts
    #[test]
    fn get_daily_counts() {
        let (_dir, limiter) = new_limiter();
        insert_raw(&limiter, "linkedin", "u1", "invite", FIXED_NOW - 100.0);
        insert_raw(&limiter, "linkedin", "u1", "invite", FIXED_NOW - 200.0);
        insert_raw(&limiter, "linkedin", "u1", "message", FIXED_NOW - 300.0);
        // Older than 24h: not counted.
        insert_raw(&limiter, "linkedin", "u1", "invite", FIXED_NOW - 90_000.0);

        let counts = limiter.get_daily_counts("linkedin", "u1").unwrap();
        assert_eq!(counts.len(), 2);
        assert_eq!(counts["invite"], 2);
        assert_eq!(counts["message"], 1);
        // Counts are queried case-insensitively, like upstream.
        assert_eq!(limiter.get_daily_counts("LinkedIn", "u1").unwrap(), counts);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_get_weekly_counts
    #[test]
    fn get_weekly_counts() {
        let (_dir, limiter) = new_limiter();
        for index in 0..10 {
            insert_raw(
                &limiter,
                "x",
                "@h",
                "reply",
                FIXED_NOW - 3_600.0 * f64::from(index + 1),
            );
        }
        insert_raw(&limiter, "x", "@h", "reply", FIXED_NOW - 700_000.0);

        let counts = limiter.get_weekly_counts("x", "@h").unwrap();
        assert_eq!(counts.len(), 1);
        assert_eq!(counts["reply"], 10);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_unknown_action_always_allowed
    #[test]
    fn unknown_action_always_allowed() {
        let (_dir, limiter) = new_limiter();
        let result = check(&limiter, "tiktok", "user1", "dance");
        assert!(result.allowed);
        assert_eq!(result.daily_limit, None);
        assert_eq!(result.to_json()["daily_limit"], Value::Null);
    }

    // Parity: core/tests/test_social_rate_limiter.py::test_cross_platform_counts_isolated
    #[test]
    fn cross_platform_counts_isolated() {
        let (_dir, limiter) = new_limiter();
        for index in 0..15 {
            insert_raw(
                &limiter,
                "linkedin",
                "user1",
                "comment",
                FIXED_NOW - 60.0 * f64::from(index + 1),
            );
        }

        assert!(!check(&limiter, "linkedin", "user1", "comment").allowed);
        assert!(check(&limiter, "x", "user1", "reply").allowed);
    }

    // Parity: configuration overrides take effect inside `check`.
    #[test]
    fn check_uses_configuration_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let mut overrides = Overrides::new();
        overrides.insert("linkedin.invite.daily", json!(2));
        let limiter = SocialRateLimiter::open_with(
            dir.path().join("rate_limits.db"),
            LimitPolicy::fixed(MapEnv::new(), overrides),
            fixed_now(),
        )
        .unwrap();
        insert_raw(&limiter, "linkedin", "u1", "invite", FIXED_NOW - 3_600.0);
        insert_raw(&limiter, "linkedin", "u1", "invite", FIXED_NOW - 7_200.0);

        let result = check(&limiter, "linkedin", "u1", "invite");
        assert!(!result.allowed);
        assert_eq!(result.reason.as_deref(), Some("daily_limit_reached"));
        assert_eq!(result.daily_limit, Some(2));
    }

    // Parity: environment overrides clamp to the ceiling inside `check`.
    #[test]
    fn check_uses_environment_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let policy = LimitPolicy::fixed(
            MapEnv::new().set("HIVE_RATE_LINKEDIN_INVITE_DAILY", "999"),
            Overrides::new(),
        );
        let limiter =
            SocialRateLimiter::open_with(dir.path().join("rate_limits.db"), policy, fixed_now())
                .unwrap();
        insert_raw(&limiter, "linkedin", "u1", "invite", FIXED_NOW - 3_600.0);

        let result = check(&limiter, "linkedin", "u1", "invite");
        assert_eq!(result.daily_limit, Some(125));
    }

    // Parity: SQLite persistence across limiter instances.
    #[test]
    fn actions_persist_across_instances() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("rate_limits.db");
        {
            let limiter = SocialRateLimiter::open_with(&db_path, policy(), fixed_now()).unwrap();
            limiter
                .record("x", "@h", "post", Some("t1"), Some("s1"))
                .unwrap();
        }
        let reopened = SocialRateLimiter::open_with(&db_path, policy(), fixed_now()).unwrap();
        assert!(!reopened.check("x", "@h", "post").unwrap().allowed);
        let counts = reopened.get_daily_counts("x", "@h").unwrap();
        assert_eq!(counts["post"], 1);
    }

    // Parity-exempt: upstream opens a connection per call; this locks the
    // concurrent-writer behaviour under WAL + busy_timeout.
    #[test]
    fn concurrent_records_are_serialized_by_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let limiter = Arc::new(
            SocialRateLimiter::open_with(dir.path().join("rate_limits.db"), policy(), fixed_now())
                .unwrap(),
        );
        let mut handles = Vec::new();
        for worker in 0..8 {
            let limiter = Arc::clone(&limiter);
            handles.push(std::thread::spawn(move || {
                for index in 0..5 {
                    limiter
                        .record(
                            "linkedin",
                            "shared",
                            "invite",
                            Some(&format!("{worker}-{index}")),
                            None,
                        )
                        .unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let counts = limiter.get_daily_counts("linkedin", "shared").unwrap();
        assert_eq!(counts["invite"], 40);
    }

    // Parity-exempt: a failed write must not leave a partial row behind; each
    // `record` is a single autocommitted INSERT.
    #[test]
    fn record_is_atomic_per_statement() {
        let (_dir, limiter) = new_limiter();
        let con = Connection::open(limiter.db_path()).unwrap();
        con.execute_batch(
            "CREATE TRIGGER reject_target BEFORE INSERT ON actions
             WHEN NEW.target_id = 'reject' BEGIN SELECT RAISE(ABORT, 'rejected'); END;",
        )
        .unwrap();
        assert!(
            limiter
                .record("x", "@h", "reply", Some("reject"), None)
                .is_err()
        );
        assert!(limiter.record("x", "@h", "reply", Some("ok"), None).is_ok());

        let total: i64 = con
            .query_row("SELECT COUNT(*) FROM actions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, 1);
    }
}
