//! Sender rotation and per-day usage counters.
//!
//! Trace: TOOL-07 (GAP-05). Upstream:
//! `tools/src/aden_tools/senders/rotation.py`. Reference:
//! `go_hive/go-hive/internal/senders/rotation.go`.
//!
//! State file: `$HIVE_HOME/senders/usage.json`. Upstream writes it with
//! `json.dump` (compact separators, ASCII-only) after a `tempfile.mkstemp` +
//! `os.replace`; both properties are reproduced here. The file is not versioned:
//! it is a bare `{"date": "YYYY-MM-DD", "usage": {id: count}, "cursors": {...}}`
//! object, with `cursors` present only after a [`RotationStore::pick`].
//!
//! The counter is best-effort: upstream swallows read/write failures, and so
//! do [`RotationStore::usage_today`] and [`RotationStore::pick`]. The explicit
//! [`RotationStore::record_send`] returns the write error so callers that care
//! can observe it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::SenderError;
use crate::atomic::write_atomic;
use crate::pyjson;
use crate::registry::SenderConfig;

/// Supported policies (`_POLICIES`).
pub const POLICIES: [&str; 3] = ["round_robin", "weighted", "least_used"];
/// Default policy.
pub const DEFAULT_POLICY: &str = "round_robin";
/// State file name.
pub const USAGE_FILE: &str = "usage.json";

/// Clock returning the current instant; tests inject a fixed one.
pub type DateTimeClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

fn system_now() -> DateTime<Utc> {
    Utc::now()
}

fn today_of(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d").to_string()
}

/// `$HIVE_HOME/senders/usage.json` reader/writer.
pub struct RotationStore {
    dir: PathBuf,
    now: DateTimeClock,
}

impl RotationStore {
    /// Bind the store to the senders directory (the parent of `usage.json`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_clock(dir, Arc::new(system_now))
    }

    /// Bind with an injected clock.
    pub fn with_clock(dir: impl Into<PathBuf>, now: DateTimeClock) -> Self {
        Self {
            dir: dir.into(),
            now,
        }
    }

    /// The default `$HIVE_HOME/senders` store.
    pub fn default_store() -> Result<Self, SenderError> {
        Ok(Self::new(crate::senders_dir()?))
    }

    /// `usage.json` path.
    pub fn path(&self) -> PathBuf {
        self.dir.join(USAGE_FILE)
    }

    /// The state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `_load_state`: a missing or unreadable/non-object file is `{}`.
    pub fn load_state(&self) -> Map<String, Value> {
        match std::fs::read_to_string(self.path()) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(map)) => map,
                Ok(_) => Map::new(),
                Err(_) => Map::new(),
            },
            Err(_) => Map::new(),
        }
    }

    /// Write the state atomically with Python's compact separators.
    pub fn save_state(&self, state: &Map<String, Value>) -> Result<(), SenderError> {
        let text = pyjson::dumps(&Value::Object(state.clone()), None);
        write_atomic(&self.path(), text.as_bytes(), 0o600)?;
        Ok(())
    }

    fn today(&self) -> String {
        today_of((self.now)())
    }

    fn usage_map<'a>(
        state: &'a mut Map<String, Value>,
        today: &str,
    ) -> Result<&'a mut Map<String, Value>, SenderError> {
        let current = state.get("date").map(pyjson::py_str);
        if current.as_deref() != Some(today) {
            state.insert("date".into(), Value::String(today.to_string()));
            state.insert("usage".into(), Value::Object(Map::new()));
        }
        let entry = state
            .entry("usage".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        match entry {
            Value::Object(map) => Ok(map),
            // INFALLIBLE: the branch above replaces every non-object value.
            _ => Err(SenderError::Message("usage state is not an object".into())),
        }
    }

    fn cursors_map(state: &mut Map<String, Value>) -> Result<&mut Map<String, Value>, SenderError> {
        let entry = state
            .entry("cursors".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        match entry {
            Value::Object(map) => Ok(map),
            // INFALLIBLE: the branch above replaces every non-object value.
            _ => Err(SenderError::Message("cursor state is not an object".into())),
        }
    }

    /// `usage_today`: today's per-sender counts, resetting on a new UTC day.
    pub fn usage_today(&self) -> BTreeMap<String, i64> {
        let mut state = self.load_state();
        let today = self.today();
        match Self::usage_map(&mut state, &today) {
            Ok(usage) => usage
                .iter()
                .map(|(sender, count)| (sender.clone(), pyjson::int_of(count).unwrap_or(0)))
                .collect(),
            Err(_) => BTreeMap::new(),
        }
    }

    /// `record_send`: increment today's counter after a successful send.
    pub fn record_send(&self, sender_id: &str) -> Result<(), SenderError> {
        let mut state = self.load_state();
        let today = self.today();
        let usage = Self::usage_map(&mut state, &today)?;
        let count = match usage.get(sender_id) {
            None => 0,
            Some(value) => pyjson::int_of(value).ok_or_else(|| {
                SenderError::Message(format!(
                    "invalid literal for int() with base 10: {}",
                    pyjson::repr(value)
                ))
            })?,
        }
        .saturating_add(1);
        usage.insert(sender_id.to_string(), Value::from(count));
        self.save_state(&state)
    }

    /// `remaining_today`: sends left for this sender, or `None` when unlimited.
    pub fn remaining_today(&self, sender: &SenderConfig) -> Option<i64> {
        let limit = sender.daily_limit?;
        let sent = self.usage_today().get(&sender.id).copied().unwrap_or(0);
        Some((limit - sent).max(0))
    }

    /// `pick`: choose the next eligible sender under `policy`.
    ///
    /// `usage` is the team-wide count from the cloud send log when the caller
    /// has it; when `None`, the local per-device counter is used. The rotation
    /// cursors are always local, matching upstream.
    pub fn pick(
        &self,
        senders: &[SenderConfig],
        policy: &str,
        usage: Option<&BTreeMap<String, i64>>,
    ) -> Option<SenderConfig> {
        let policy = if POLICIES.contains(&policy) {
            policy
        } else {
            DEFAULT_POLICY
        };
        let mut state = self.load_state();
        let local_usage: BTreeMap<String, i64>;
        let usage: &BTreeMap<String, i64> = match usage {
            Some(usage) => usage,
            None => {
                let today = self.today();
                local_usage = match Self::usage_map(&mut state, &today) {
                    Ok(map) => map
                        .iter()
                        .map(|(sender, count)| (sender.clone(), pyjson::int_of(count).unwrap_or(0)))
                        .collect(),
                    Err(_) => BTreeMap::new(),
                };
                &local_usage
            }
        };

        let eligible: Vec<&SenderConfig> = senders
            .iter()
            .filter(|sender| sender.enabled)
            .filter(|sender| {
                !sender
                    .daily_limit
                    .is_some_and(|limit| usage.get(&sender.id).copied().unwrap_or(0) >= limit)
            })
            .collect();
        if eligible.is_empty() {
            return None;
        }

        let mut persist = false;
        let chosen = match policy {
            "least_used" => {
                let mut best = eligible[0];
                for sender in eligible[1..].iter().copied() {
                    let sender_count = usage.get(&sender.id).copied().unwrap_or(0);
                    let best_count = usage.get(&best.id).copied().unwrap_or(0);
                    if sender_count < best_count {
                        best = sender;
                    }
                }
                best.clone()
            }
            "weighted" => {
                let key = format!("w:{}", pool_key(&eligible));
                let total: i128 = eligible
                    .iter()
                    .map(|sender| i128::from(sender.weight.max(1)))
                    .sum();
                let current = Self::cursors_map(&mut state)
                    .ok()
                    .and_then(|cursors| cursors.get(&key).and_then(pyjson::int_of))
                    .unwrap_or(0);
                let index = i128::from(current).rem_euclid(total);
                let mut start = 0i128;
                let mut chosen = eligible[0];
                for sender in eligible.iter().copied() {
                    let weight = i128::from(sender.weight.max(1));
                    if index >= start && index < start + weight {
                        chosen = sender;
                        break;
                    }
                    start += weight;
                }
                if let Ok(cursors) = Self::cursors_map(&mut state) {
                    cursors.insert(key, Value::from(((index + 1) % total) as i64));
                }
                persist = true;
                chosen.clone()
            }
            _ => {
                let key = format!("r:{}", pool_key(&eligible));
                let length = eligible.len() as i64;
                let current = Self::cursors_map(&mut state)
                    .ok()
                    .and_then(|cursors| cursors.get(&key).and_then(pyjson::int_of))
                    .unwrap_or(0);
                let index = current.rem_euclid(length) as usize;
                let chosen = (*eligible[index]).clone();
                if let Ok(cursors) = Self::cursors_map(&mut state) {
                    cursors.insert(key, Value::from((index as i64 + 1) % length));
                }
                persist = true;
                chosen
            }
        };
        // Cursor persistence is a fairness heuristic, not a safety rail. Like
        // upstream, `least_used` does not advance a cursor and writes nothing.
        if persist {
            let _ = self.save_state(&state);
        }
        Some(chosen)
    }
}

fn pool_key(senders: &[&SenderConfig]) -> String {
    let mut ids: Vec<&str> = senders.iter().map(|sender| sender.id.as_str()).collect();
    ids.sort_unstable();
    ids.join("|")
}

/// Default-store `usage_today`.
pub fn usage_today() -> Result<BTreeMap<String, i64>, SenderError> {
    Ok(RotationStore::default_store()?.usage_today())
}

/// Default-store `record_send`.
pub fn record_send(sender_id: &str) -> Result<(), SenderError> {
    RotationStore::default_store()?.record_send(sender_id)
}

/// Default-store `remaining_today`.
pub fn remaining_today(sender: &SenderConfig) -> Result<Option<i64>, SenderError> {
    Ok(RotationStore::default_store()?.remaining_today(sender))
}

/// Default-store `pick`.
pub fn pick(
    senders: &[SenderConfig],
    policy: &str,
    usage: Option<&BTreeMap<String, i64>>,
) -> Result<Option<SenderConfig>, SenderError> {
    Ok(RotationStore::default_store()?.pick(senders, policy, usage))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};

    use super::{RotationStore, USAGE_FILE};
    use crate::registry::SenderConfig;

    fn fixed_now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0)
            .single()
            .expect("timestamp")
    }

    fn store() -> (tempfile::TempDir, RotationStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let senders = dir.path().join("senders");
        let store = RotationStore::with_clock(&senders, Arc::new(fixed_now));
        (dir, store)
    }

    fn sender(id: &str, weight: i64, limit: Option<i64>) -> SenderConfig {
        SenderConfig {
            id: id.into(),
            name: id.into(),
            provider: "sendgrid".into(),
            auth_type: "api_key".into(),
            from_email: format!("{id}@example.com"),
            from_name: None,
            integration_id: None,
            secret: None,
            weight,
            daily_limit: limit,
            enabled: true,
            tags: Vec::new(),
            can_receive: false,
        }
    }

    #[test]
    fn record_send_writes_python_compact_json_with_private_mode() {
        let (_dir, store) = store();
        store.record_send("a").expect("record");
        let text = std::fs::read_to_string(store.path()).expect("read");
        assert_eq!(text, r#"{"date": "2026-11-30", "usage": {"a": 1}}"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path())
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        store.record_send("a").expect("record");
        store.record_send("b").expect("record");
        assert_eq!(store.usage_today().get("a"), Some(&2));
        assert_eq!(store.usage_today().get("b"), Some(&1));
    }

    #[test]
    fn new_utc_day_resets_usage_but_keeps_cursors() {
        let (_dir, store) = store();
        let path = store.path();
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(
            &path,
            r#"{"date": "2026-11-29", "usage": {"a": 5}, "cursors": {"r:a": 1}}"#,
        )
        .expect("seed");
        assert!(store.usage_today().is_empty());
        store.record_send("a").expect("record");
        let text = std::fs::read_to_string(store.path()).expect("read");
        assert!(text.contains(r#""date": "2026-11-30""#));
        assert!(text.contains(r#""usage": {"a": 1}"#));
        assert!(text.contains(r#""cursors": {"r:a": 1}"#));
    }

    #[test]
    fn pick_round_robin_advances_and_persists_cursor() {
        let (_dir, store) = store();
        let pool = vec![sender("a", 1, None), sender("b", 1, None)];
        assert_eq!(
            store.pick(&pool, "round_robin", None).expect("pick").id,
            "a"
        );
        assert_eq!(
            store.pick(&pool, "round_robin", None).expect("pick").id,
            "b"
        );
        assert_eq!(
            store.pick(&pool, "round_robin", None).expect("pick").id,
            "a"
        );
        let state = store.load_state();
        assert_eq!(state["cursors"]["r:a|b"], serde_json::json!(1));
    }

    #[test]
    fn pick_weighted_expands_by_weight() {
        let (_dir, store) = store();
        let pool = vec![sender("a", 2, None), sender("b", 1, None)];
        let sequence: Vec<String> = (0..3)
            .map(|_| store.pick(&pool, "weighted", None).expect("pick").id)
            .collect();
        assert_eq!(sequence, ["a", "a", "b"]);
        // A zero/negative weight is clamped to 1.
        let zero = vec![sender("x", 0, None), sender("y", -3, None)];
        let first = store.pick(&zero, "weighted", None).expect("pick");
        let second = store.pick(&zero, "weighted", None).expect("pick");
        assert!(first.id != second.id);
    }

    #[test]
    fn pick_least_used_and_eligibility_rules() {
        let (_dir, store) = store();
        let mut disabled = sender("d", 1, None);
        disabled.enabled = false;
        let pool = vec![
            sender("a", 1, None),
            sender("b", 1, None),
            sender("c", 1, Some(1)),
            disabled,
        ];
        let usage = std::collections::BTreeMap::from([
            ("a".to_string(), 3),
            ("b".to_string(), 1),
            ("c".to_string(), 0),
        ]);
        assert_eq!(
            store
                .pick(&pool, "least_used", Some(&usage))
                .expect("pick")
                .id,
            "c"
        );
        assert!(
            !store.path().exists(),
            "least_used does not advance or persist a cursor"
        );

        let limited_pool = vec![sender("a", 1, Some(1)), sender("b", 1, Some(1))];
        let exhausted =
            std::collections::BTreeMap::from([("a".to_string(), 1), ("b".to_string(), 1)]);
        assert!(
            store
                .pick(&limited_pool, "round_robin", Some(&exhausted))
                .is_none()
        );

        // Invalid policy falls back to round-robin.
        assert!(store.pick(&pool, "nonsense", Some(&usage)).is_some());
    }

    #[test]
    fn remaining_today_clamps_at_zero_and_none_is_unlimited() {
        let (_dir, store) = store();
        let limited = sender("a", 1, Some(3));
        assert_eq!(store.remaining_today(&limited), Some(3));
        store.record_send("a").expect("record");
        assert_eq!(store.remaining_today(&limited), Some(2));
        store.record_send("a").expect("record");
        store.record_send("a").expect("record");
        store.record_send("a").expect("record");
        assert_eq!(store.remaining_today(&limited), Some(0));
        assert_eq!(store.remaining_today(&sender("b", 1, None)), None);
    }

    #[test]
    fn record_send_rejects_a_non_integer_counter() {
        let (_dir, store) = store();
        std::fs::create_dir_all(store.path().parent().expect("parent")).expect("dir");
        std::fs::write(
            store.path(),
            r#"{"date": "2026-11-30", "usage": {"a": "many"}}"#,
        )
        .expect("seed");
        let error = store.record_send("a").expect_err("invalid counter");
        assert!(matches!(
            error,
            crate::SenderError::Message(message) if message.contains("invalid literal for int()")
        ));
    }

    #[test]
    fn malformed_state_reads_as_empty() {
        let (_dir, store) = store();
        std::fs::create_dir_all(store.path().parent().expect("parent")).expect("dir");
        std::fs::write(store.path(), "not json").expect("seed");
        assert!(store.usage_today().is_empty());
        store.record_send("a").expect("record");
        let state = store.load_state();
        assert_eq!(state["usage"]["a"], serde_json::json!(1));
        assert_eq!(
            store.path().file_name().and_then(|name| name.to_str()),
            Some(USAGE_FILE)
        );
    }
}
