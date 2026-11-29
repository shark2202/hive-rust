//! Missed-fire reconstruction (`compute_missed`).
//!
//! Trace: DATA-13. Parity: `framework/host/triggers.py::compute_missed`,
//! `_missed_for_cron`, `_missed_for_interval`; tests in
//! `core/tests/test_missed_triggers.py` and `test_cron_seconds_parity.py`.

use chrono::{DateTime, Datelike, Days, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::MAX_REPORTED_TICKS;
use crate::cron::{floor_second, parse_cron};
use crate::iso::format_iso;

/// One trigger's missed-fire summary for the missed-trigger handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedTrigger {
    pub trigger_id: String,
    pub trigger_type: String,
    pub count: i64,
    /// ISO-8601 UTC ticks, capped at [`MAX_REPORTED_TICKS`].
    pub ticks: Vec<String>,
    pub next_due_at: Option<String>,
}

impl MissedTrigger {
    /// The JSON shape of `MissedTrigger.to_dict`.
    pub fn to_dict(&self) -> Value {
        json!({
            "trigger_id": self.trigger_id,
            "trigger_type": self.trigger_type,
            "count": self.count,
            "ticks": self.ticks,
            "next_due_at": self.next_due_at,
        })
    }
}

/// Inspect persisted trigger entries and return missed-fire summaries.
///
/// Only `enabled` timer triggers with a parseable `last_fired_at` are
/// considered; webhook triggers and never-fired triggers are skipped.
/// `now` defaults to the current UTC instant.
pub fn compute_missed(triggers: &[Value], now: Option<DateTime<Utc>>) -> Vec<MissedTrigger> {
    let now = now.unwrap_or_else(Utc::now);
    let mut out = Vec::new();

    for entry in triggers {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        if !json_truthy(entry.get("enabled")) {
            continue;
        }
        if entry.get("trigger_type").and_then(Value::as_str) != Some("timer") {
            continue;
        }
        let trigger_type = "timer";

        let last = match entry.get("last_fired_at") {
            Some(Value::String(s)) => match crate::iso::parse_iso(Some(s)) {
                Some(dt) => dt,
                None => continue,
            },
            _ => continue,
        };

        let cfg = entry.get("trigger_config").and_then(Value::as_object);
        let empty = Map::new();
        let cfg = cfg.unwrap_or(&empty);
        let cron_expr = cfg
            .get("cron")
            .filter(|v| json_truthy(Some(v)))
            .and_then(Value::as_str);
        let interval = cfg.get("interval_minutes").filter(|v| json_truthy(Some(v)));

        let (count, ticks, next_due) = if let Some(expr) = cron_expr {
            missed_for_cron(expr, last, now)
        } else if let Some(value) = interval {
            match json_to_f64(value) {
                Some(minutes) => missed_for_interval(minutes, last, now),
                None => continue,
            }
        } else {
            continue;
        };

        if count == 0 {
            continue;
        }
        out.push(MissedTrigger {
            trigger_id: entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            trigger_type: trigger_type.to_string(),
            count,
            ticks,
            next_due_at: next_due,
        });
    }
    out
}

/// `(count, ticks_iso, next_due_iso)` for a cron trigger.
///
/// Ticks are strictly after `since` and at-or-before `now`; `next_due_at`
/// is the first match strictly after `now`.
pub fn missed_for_cron(
    cron_expr: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> (i64, Vec<String>, Option<String>) {
    let Some(schedule) = parse_cron(cron_expr) else {
        return (0, Vec::new(), None);
    };

    let mut ticks = Vec::new();
    let mut count: i64 = 0;
    let Some(start) =
        floor_second(since).and_then(|t| t.checked_add_signed(chrono::Duration::seconds(1)))
    else {
        return (0, Vec::new(), None);
    };

    if start <= now {
        let Some(start_day) = midnight(start) else {
            return (0, Vec::new(), None);
        };
        let Some(end_day) = midnight(now) else {
            return (0, Vec::new(), None);
        };
        let mut day = start_day;
        while day <= end_day {
            if schedule.matches_day(day) {
                let lo = if same_date(day, start) { start } else { day };
                let hi = if same_date(day, now) {
                    now
                } else {
                    match day
                        .date_naive()
                        .and_hms_opt(23, 59, 59)
                        .map(|n| Utc.from_utc_datetime(&n))
                    {
                        Some(h) => h,
                        None => return (0, Vec::new(), None),
                    }
                };
                count = count.saturating_add(schedule.count_between(lo, hi) as i64);
                if ticks.len() < MAX_REPORTED_TICKS {
                    schedule.append_ticks(lo, hi, &mut ticks, MAX_REPORTED_TICKS);
                }
            }
            let Some(next) = day.checked_add_days(Days::new(1)) else {
                break;
            };
            day = next;
        }
    }

    let next_due = schedule.next(now).map(format_iso);
    (count, ticks, next_due)
}

/// `(count, ticks_iso, next_due_iso)` for an interval timer.
///
/// Floors `(now - since) / interval` for the count; ticks walk forward from
/// `since` in `interval` steps through the last one at-or-before `now`.
pub fn missed_for_interval(
    interval_minutes: f64,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> (i64, Vec<String>, Option<String>) {
    if !interval_minutes.is_finite() || interval_minutes <= 0.0 {
        return (0, Vec::new(), None);
    }
    let Some(step_us) = minutes_to_micros(interval_minutes) else {
        return (0, Vec::new(), None);
    };
    let step = chrono::Duration::microseconds(step_us);

    if now <= since {
        return (
            0,
            Vec::new(),
            since.checked_add_signed(step).map(format_iso),
        );
    }
    let Some(elapsed_us) = (now - since).num_microseconds() else {
        return (0, Vec::new(), None);
    };
    let count = elapsed_us / step_us;
    if count <= 0 {
        return (
            0,
            Vec::new(),
            since.checked_add_signed(step).map(format_iso),
        );
    }

    let mut ticks = Vec::new();
    let mut cursor = match since.checked_add_signed(step) {
        Some(c) => c,
        None => return (0, Vec::new(), None),
    };
    while cursor <= now && ticks.len() < MAX_REPORTED_TICKS {
        ticks.push(format_iso(cursor));
        cursor = match cursor.checked_add_signed(step) {
            Some(c) => c,
            None => break,
        };
    }

    let next_due = count
        .checked_add(1)
        .and_then(|n| step_us.checked_mul(n))
        .and_then(duration_micros)
        .and_then(|d| since.checked_add_signed(d))
        .map(format_iso);
    (count, ticks, next_due)
}

/// `chrono::Duration` from microseconds, rejecting values whose span would
/// exceed chrono's representable range (Python has no such limit, but a next
/// due centuries away is unpractically large; no real interval reaches it).
fn duration_micros(us: i64) -> Option<chrono::Duration> {
    if !(-(i64::MAX / 1_000)..=(i64::MAX / 1_000)).contains(&us) {
        return None;
    }
    Some(chrono::Duration::microseconds(us))
}

fn minutes_to_micros(minutes: f64) -> Option<i64> {
    let micros = minutes * 60.0 * 1_000_000.0;
    if !micros.is_finite() || micros <= 0.0 || micros > i64::MAX as f64 {
        return None;
    }
    Some(micros.round() as i64)
}

fn midnight(t: DateTime<Utc>) -> Option<DateTime<Utc>> {
    Utc.with_ymd_and_hms(t.year(), t.month(), t.day(), 0, 0, 0)
        .single()
}

fn same_date(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    a.date_naive() == b.date_naive()
}

/// Python truthiness for JSON values (`None`, `False`, `0`, `""`, `[]`, `{}`).
pub(crate) fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python `float()` for the JSON scalars `interval_minutes` can hold.
fn json_to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    fn entry(config: Value, last: Option<&str>) -> Value {
        json!({
            "id": "t",
            "name": "t",
            "trigger_type": "timer",
            "trigger_config": config,
            "task": "do it",
            "enabled": true,
            "last_fired_at": last,
            "next_due_at": null,
        })
    }

    #[test]
    fn cron_counts_ticks_between_last_fired_and_now() {
        let triggers = vec![entry(
            json!({"cron": "0 9 * * 1-5"}),
            Some("2026-05-18T09:00:00+00:00"),
        )];
        let missed = compute_missed(&triggers, Some(utc(2026, 5, 21, 10, 0)));
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].count, 3);
        assert_eq!(
            missed[0].ticks,
            [
                "2026-05-19T09:00:00+00:00",
                "2026-05-20T09:00:00+00:00",
                "2026-05-21T09:00:00+00:00",
            ]
        );
        assert_eq!(
            missed[0].next_due_at.as_deref(),
            Some("2026-05-22T09:00:00+00:00")
        );
    }

    #[test]
    fn cron_zero_when_no_full_tick_elapsed() {
        let triggers = vec![entry(
            json!({"cron": "0 9 * * *"}),
            Some("2026-05-21T09:00:00+00:00"),
        )];
        assert!(compute_missed(&triggers, Some(utc(2026, 5, 21, 15, 0))).is_empty());
    }

    #[test]
    fn interval_floors_division() {
        let triggers = vec![entry(
            json!({"interval_minutes": 60}),
            Some("2026-05-21T09:00:00+00:00"),
        )];
        let missed = compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25)));
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].count, 3);
        assert_eq!(
            missed[0].next_due_at.as_deref(),
            Some("2026-05-21T13:00:00+00:00")
        );
    }

    #[test]
    fn interval_zero_when_under_one_step() {
        let triggers = vec![entry(
            json!({"interval_minutes": 60}),
            Some("2026-05-21T09:00:00+00:00"),
        )];
        assert!(compute_missed(&triggers, Some(utc(2026, 5, 21, 9, 30))).is_empty());
    }

    #[test]
    fn skips_disabled_webhook_and_never_fired() {
        let now = Some(utc(2026, 5, 21, 0, 0));
        let mut disabled = entry(
            json!({"interval_minutes": 5}),
            Some("2026-05-01T00:00:00+00:00"),
        );
        disabled["enabled"] = json!(false);
        let mut webhook = entry(json!({"path": "/x"}), Some("2026-05-01T00:00:00+00:00"));
        webhook["trigger_type"] = json!("webhook");
        let never = entry(json!({"interval_minutes": 5}), None);
        assert!(compute_missed(&[disabled, webhook, never], now).is_empty());
    }

    #[test]
    fn invalid_cron_is_skipped() {
        let triggers = vec![entry(
            json!({"cron": "not-a-cron"}),
            Some("2026-05-01T00:00:00+00:00"),
        )];
        assert!(compute_missed(&triggers, Some(utc(2026, 5, 21, 0, 0))).is_empty());
    }

    #[test]
    fn ticks_are_capped_while_count_stays_accurate() {
        let triggers = vec![entry(
            json!({"cron": "* * * * *"}),
            Some("2026-05-01T00:00:00+00:00"),
        )];
        let missed = compute_missed(&triggers, Some(utc(2026, 5, 11, 0, 0)));
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].count, 14_400);
        assert_eq!(missed[0].ticks.len(), MAX_REPORTED_TICKS);
    }

    #[test]
    fn to_dict_shape() {
        let m = MissedTrigger {
            trigger_id: "x".into(),
            trigger_type: "timer".into(),
            count: 2,
            ticks: vec!["a".into(), "b".into()],
            next_due_at: Some("c".into()),
        };
        assert_eq!(
            m.to_dict(),
            json!({
                "trigger_id": "x",
                "trigger_type": "timer",
                "count": 2,
                "ticks": ["a", "b"],
                "next_due_at": "c",
            })
        );
    }
}
