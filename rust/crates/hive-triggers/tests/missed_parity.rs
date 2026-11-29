//! Missed-fire parity tests.
//!
//! Trace: DATA-13. Parity: `core/tests/test_missed_triggers.py`,
//! `core/tests/test_cron_seconds_parity.py`, and the Go twins in
//! `go_hive/go-hive/internal/triggers/missed_test.go`.

use chrono::{DateTime, TimeZone, Utc};
use hive_triggers::{MAX_REPORTED_TICKS, compute_missed, missed_for_cron, missed_for_interval};
use serde_json::{Value, json};

fn utc(y: i32, m: u32, d: u32, h: u32, min: u32, sec: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, sec).unwrap()
}

fn entry(id: &str, trigger_type: &str, config: Value, enabled: Value, last: Value) -> Value {
    json!({
        "id": id,
        "name": id,
        "trigger_type": trigger_type,
        "trigger_config": config,
        "task": "do it",
        "enabled": enabled,
        "last_fired_at": last,
        "next_due_at": null,
    })
}

/// Parity: TestCronNextDueStrictlyAfterNow — `next_due_at` skips a tick that
/// coincides with `now`.
#[test]
fn next_due_is_strictly_after_now() {
    let now = utc(2026, 5, 18, 9, 0, 0);
    let (count, ticks, next) = missed_for_cron("0 9 * * *", now, now);
    assert_eq!(count, 0);
    assert!(ticks.is_empty());
    assert_eq!(next.as_deref(), Some("2026-05-19T09:00:00+00:00"));
}

/// Parity: test_compute_missed_cron_seconds_counts_and_ticks
#[test]
fn cron_seconds_counts_and_ticks() {
    let (count, ticks, next) = missed_for_cron(
        "* * * * * */5",
        utc(2026, 5, 18, 9, 0, 0),
        utc(2026, 5, 18, 9, 0, 17),
    );
    assert_eq!(count, 3);
    assert_eq!(
        ticks,
        [
            "2026-05-18T09:00:05+00:00",
            "2026-05-18T09:00:10+00:00",
            "2026-05-18T09:00:15+00:00",
        ]
    );
    assert_eq!(next.as_deref(), Some("2026-05-18T09:00:20+00:00"));
}

/// Parity: test_compute_missed_cron_seconds_crosses_minute_boundary
#[test]
fn cron_seconds_crosses_minute_boundary() {
    let (count, ticks, next) = missed_for_cron(
        "* * * * * */5",
        utc(2026, 5, 18, 9, 0, 55),
        utc(2026, 5, 18, 9, 1, 10),
    );
    assert_eq!(count, 3);
    assert_eq!(
        ticks,
        [
            "2026-05-18T09:01:00+00:00",
            "2026-05-18T09:01:05+00:00",
            "2026-05-18T09:01:10+00:00",
        ]
    );
    assert_eq!(next.as_deref(), Some("2026-05-18T09:01:15+00:00"));
}

/// Parity: test_compute_missed_cron_seconds_caps_ticks_at_100
#[test]
fn cron_seconds_caps_ticks_at_100() {
    let (count, ticks, next) = missed_for_cron(
        "* * * * * */5",
        utc(2026, 5, 18, 9, 0, 0),
        utc(2026, 5, 18, 9, 10, 0),
    );
    assert_eq!(count, 120);
    assert_eq!(ticks.len(), MAX_REPORTED_TICKS);
    assert_eq!(ticks[0], "2026-05-18T09:00:05+00:00");
    assert_eq!(ticks[MAX_REPORTED_TICKS - 1], "2026-05-18T09:08:20+00:00");
    assert_eq!(next.as_deref(), Some("2026-05-18T09:10:05+00:00"));
}

/// Parity: TestComputeMissedCronCountsBeyondFiveYears
#[test]
fn cron_counts_beyond_five_years() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"cron": "0 0 1 1 *"}),
        json!(true),
        json!("2018-01-01T00:00:00+00:00"),
    )];
    let missed = compute_missed(&triggers, Some(utc(2026, 5, 1, 0, 0, 0)));
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].count, 8);
    assert_eq!(missed[0].ticks.len(), 8);
    assert_eq!(missed[0].ticks[0], "2019-01-01T00:00:00+00:00");
    assert_eq!(
        missed[0].next_due_at.as_deref(),
        Some("2027-01-01T00:00:00+00:00")
    );
}

/// Parity: TestCronNextMatchAcrossLeapCenturyGap (missed half)
#[test]
fn cron_missed_across_leap_century_gap() {
    let (count, _, next) = missed_for_cron(
        "0 0 29 2 *",
        utc(2097, 3, 1, 0, 0, 0),
        utc(2104, 3, 1, 0, 0, 0),
    );
    assert_eq!(count, 1);
    assert_eq!(next.as_deref(), Some("2108-02-29T00:00:00+00:00"));
}

/// Parity: test_compute_missed_interval_floors_division (fractional step)
#[test]
fn interval_fractional_minutes() {
    let (count, ticks, next) =
        missed_for_interval(0.5, utc(2026, 5, 18, 9, 0, 0), utc(2026, 5, 18, 12, 0, 0));
    assert_eq!(count, 360);
    assert_eq!(ticks.len(), MAX_REPORTED_TICKS);
    assert_eq!(ticks[0], "2026-05-18T09:00:30+00:00");
    assert_eq!(next.as_deref(), Some("2026-05-18T12:00:30+00:00"));
}

/// Python: `now <= since` returns the anchor plus one step.
#[test]
fn interval_now_at_or_before_since() {
    let since = utc(2026, 5, 18, 9, 0, 0);
    let (count, ticks, next) = missed_for_interval(60.0, since, since);
    assert_eq!(count, 0);
    assert!(ticks.is_empty());
    assert_eq!(next.as_deref(), Some("2026-05-18T10:00:00+00:00"));

    let (count, ticks, next) = missed_for_interval(60.0, since, utc(2026, 5, 18, 8, 0, 0));
    assert_eq!(count, 0);
    assert!(ticks.is_empty());
    assert_eq!(next.as_deref(), Some("2026-05-18T10:00:00+00:00"));
}

#[test]
fn interval_non_positive_or_invalid_returns_empty() {
    let since = utc(2026, 5, 18, 9, 0, 0);
    let now = utc(2026, 5, 18, 12, 0, 0);
    for minutes in [0.0, -5.0, f64::NAN, f64::INFINITY] {
        let (count, ticks, next) = missed_for_interval(minutes, since, now);
        assert_eq!(count, 0, "{minutes}");
        assert!(ticks.is_empty(), "{minutes}");
        assert_eq!(next, None, "{minutes}");
    }
}

/// The interval value may arrive as a Python-float-compatible string.
#[test]
fn compute_missed_accepts_numeric_string_interval() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"interval_minutes": "60"}),
        json!(true),
        json!("2026-05-21T09:00:00+00:00"),
    )];
    let missed = compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25, 0)));
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].count, 3);
    assert_eq!(
        missed[0].next_due_at.as_deref(),
        Some("2026-05-21T13:00:00+00:00")
    );
}

#[test]
fn compute_missed_skips_non_numeric_interval() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"interval_minutes": "soon"}),
        json!(true),
        json!("2026-05-21T09:00:00+00:00"),
    )];
    assert!(compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25, 0))).is_empty());
}

/// Python truthiness: non-empty strings and non-zero numbers are enabled.
#[test]
fn compute_missed_uses_python_truthiness_for_enabled() {
    let now = Some(utc(2026, 5, 21, 12, 25, 0));
    for enabled in [json!(true), json!(1), json!("false")] {
        let triggers = vec![entry(
            "t",
            "timer",
            json!({"interval_minutes": 60}),
            enabled.clone(),
            json!("2026-05-21T09:00:00+00:00"),
        )];
        assert_eq!(
            compute_missed(&triggers, now).len(),
            1,
            "enabled={enabled} is truthy"
        );
    }
    for enabled in [json!(false), json!(0), json!(""), json!(null)] {
        let triggers = vec![entry(
            "t",
            "timer",
            json!({"interval_minutes": 60}),
            enabled.clone(),
            json!("2026-05-21T09:00:00+00:00"),
        )];
        assert!(
            compute_missed(&triggers, now).is_empty(),
            "enabled={enabled} is falsy"
        );
    }
}

/// `last_fired_at` offsets are converted to UTC before the walk.
#[test]
fn compute_missed_converts_offsets_to_utc() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"interval_minutes": 60}),
        json!(true),
        json!("2026-05-21T11:00:00+02:00"),
    )];
    let missed = compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25, 0)));
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].count, 3);
    assert_eq!(
        missed[0].next_due_at.as_deref(),
        Some("2026-05-21T13:00:00+00:00")
    );
}

#[test]
fn compute_missed_skips_unparseable_last_fired_at() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"interval_minutes": 60}),
        json!(true),
        json!("yesterday-ish"),
    )];
    assert!(compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25, 0))).is_empty());
}

#[test]
fn compute_missed_defaults_now_without_panicking() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"interval_minutes": 60}),
        json!(true),
        json!("2020-01-01T00:00:00+00:00"),
    )];
    let missed = compute_missed(&triggers, None);
    assert_eq!(missed.len(), 1);
    assert!(missed[0].count > 0);
}

#[test]
fn compute_missed_preserves_entry_order() {
    let triggers = vec![
        entry(
            "a",
            "timer",
            json!({"interval_minutes": 60}),
            json!(true),
            json!("2026-05-21T09:00:00+00:00"),
        ),
        entry(
            "b",
            "timer",
            json!({"interval_minutes": 60}),
            json!(true),
            json!("2026-05-21T10:00:00+00:00"),
        ),
    ];
    let missed = compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25, 0)));
    assert_eq!(
        missed
            .iter()
            .map(|m| m.trigger_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
}

#[test]
fn missed_trigger_to_dict_includes_null_next_due() {
    let triggers = vec![entry(
        "t",
        "timer",
        json!({"interval_minutes": 60}),
        json!(true),
        json!("2026-05-21T09:00:00+00:00"),
    )];
    let missed = compute_missed(&triggers, Some(utc(2026, 5, 21, 12, 25, 0)));
    let dict = missed[0].to_dict();
    assert_eq!(dict["trigger_id"], json!("t"));
    assert_eq!(dict["count"], json!(3));
    assert_eq!(dict["next_due_at"], json!("2026-05-21T13:00:00+00:00"));
}
