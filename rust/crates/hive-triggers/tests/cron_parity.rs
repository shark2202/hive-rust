//! croniter parity corpus and semantic extension locks.
//!
//! Trace: DATA-13. Parity: `core/tests/test_cron_seconds_parity.py` and its
//! Go twin `go_hive/go-hive/internal/triggers/cron_seconds_parity_test.go`.
//! The committed fixture is generated from real croniter 6.0.0.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use hive_triggers::cron::parse_cron;
use hive_triggers::{format_iso, is_valid_cron, next_cron_match, parse_iso};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    #[serde(default)]
    anchors: Vec<String>,
    #[serde(default)]
    matches_per_anchor: usize,
    cases: Vec<Case>,
    invalid: Vec<String>,
    no_match: Vec<NoMatch>,
    accepted_without_iteration: Vec<String>,
}

#[derive(Deserialize)]
struct Case {
    family: String,
    expr: String,
    #[serde(default)]
    anchors: Vec<String>,
    #[serde(default)]
    steps: usize,
    sequences: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct NoMatch {
    expr: String,
    anchor: String,
}

fn fixture() -> Fixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("cron_seconds_parity.json");
    let raw = fs::read_to_string(&path).expect("read cron parity fixture");
    serde_json::from_str(&raw).expect("parse cron parity fixture")
}

fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
}

fn utc_sec(y: i32, m: u32, d: u32, h: u32, min: u32, sec: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, sec).unwrap()
}

/// Parity: test_fixture_matches_croniter
#[test]
fn fixture_matches_croniter_sequences() {
    let fixture = fixture();
    assert!(fixture.anchors.len() >= 3);
    assert!(fixture.cases.len() >= 100, "fixture cases");

    let mut families = BTreeSet::new();
    let mut total_steps = 0usize;
    for case in &fixture.cases {
        families.insert(case.family.clone());
        let anchors = if case.anchors.is_empty() {
            &fixture.anchors
        } else {
            &case.anchors
        };
        let steps = if case.steps == 0 {
            fixture.matches_per_anchor
        } else {
            case.steps
        };
        assert_eq!(
            case.sequences.len(),
            anchors.len(),
            "{}: sequence/anchor count",
            case.expr
        );
        assert!(
            is_valid_cron(&case.expr),
            "{}: croniter accepts it",
            case.expr
        );
        for (index, anchor_iso) in anchors.iter().enumerate() {
            let anchor = parse_iso(Some(anchor_iso)).expect("anchor parses");
            let want = &case.sequences[index];
            assert_eq!(want.len(), steps, "{}: fixture step count", case.expr);
            let mut cursor = anchor;
            for (step, expected) in want.iter().enumerate() {
                let got = next_cron_match(&case.expr, cursor).unwrap_or_else(|| {
                    panic!(
                        "{} from {} step {}: no match, want {}",
                        case.expr,
                        format_iso(cursor),
                        step,
                        expected
                    )
                });
                assert_eq!(
                    &format_iso(got),
                    expected,
                    "{} from {} step {}",
                    case.expr,
                    format_iso(cursor),
                    step
                );
                cursor = got;
            }
            total_steps += want.len();
        }
    }
    for family in [
        "numeric",
        "macro",
        "names",
        "dom-last",
        "dow-last",
        "nth-weekday",
        "question-mark",
        "wrap-range",
        "year-field",
        "field-alias",
        "combined",
    ] {
        assert!(families.contains(family), "missing family {family}");
    }
    assert!(
        total_steps >= 4_000,
        "fixture covers {total_steps} steps, want >= 4000"
    );
}

/// Parity: test_invalid_cron_corpus_rejected_by_croniter
#[test]
fn invalid_corpus_is_rejected() {
    let fixture = fixture();
    assert!(fixture.invalid.len() >= 60);
    for expr in &fixture.invalid {
        assert!(!is_valid_cron(expr), "croniter rejects {expr:?}");
    }
}

/// Parity: test_no_match_cases_raise_croniter_bad_date
#[test]
fn no_match_corpus_returns_none() {
    let fixture = fixture();
    assert!(fixture.no_match.len() >= 3);
    for case in &fixture.no_match {
        assert!(is_valid_cron(&case.expr), "{}", case.expr);
        let anchor = parse_iso(Some(&case.anchor)).expect("anchor");
        assert!(
            next_cron_match(&case.expr, anchor).is_none(),
            "{} should have no next tick from {}",
            case.expr,
            case.anchor
        );
    }
}

/// Parity: test_special_croniter_runtime_failures_are_documented
#[test]
fn accepted_without_iteration_lands_on_nth_weekday() {
    let fixture = fixture();
    assert!(!fixture.accepted_without_iteration.is_empty());
    let anchor = utc(2026, 5, 18, 9, 0);
    for expr in &fixture.accepted_without_iteration {
        assert!(is_valid_cron(expr), "{expr}");
        let got = next_cron_match(expr, anchor)
            .unwrap_or_else(|| panic!("{expr}: expected the nth-weekday schedule"));
        assert!(
            nth_weekday_time(expr, got),
            "{expr} matched {} which is not an nth weekday",
            format_iso(got)
        );
    }
}

fn nth_weekday_time(expr: &str, t: DateTime<Utc>) -> bool {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() < 5 {
        return false;
    }
    fields[4].split(',').any(|element| {
        let lower = element.to_lowercase();
        if let Some(hash) = lower.find('#') {
            let (he, ordinal) = lower.split_at(hash);
            let Ok(n) = ordinal[1..].parse::<u32>() else {
                return false;
            };
            if !(1..=5).contains(&n) {
                return false;
            }
            let Some(value) = dow_value(he) else {
                return false;
            };
            return weekday(t) == value && (t.day() - 1) / 7 + 1 == n;
        }
        if let Some(rest) = lower.strip_prefix('l') {
            let Some(value) = dow_value(rest) else {
                return false;
            };
            return weekday(t) == value
                && t.day() + 7
                    > hive_triggers::cron::days_in_month(t.year(), t.month() as i32) as u32;
        }
        false
    })
}

fn dow_value(token: &str) -> Option<u32> {
    let named = match token {
        "sun" => Some(0),
        "mon" => Some(1),
        "tue" => Some(2),
        "wed" => Some(3),
        "thu" => Some(4),
        "fri" => Some(5),
        "sat" => Some(6),
        _ => None,
    };
    named.or_else(|| {
        token
            .parse::<u32>()
            .ok()
            .map(|n| if n == 7 { 0 } else { n })
    })
}

fn weekday(t: DateTime<Utc>) -> u32 {
    t.weekday().num_days_from_sunday()
}

/// Parity: test_extension_families_are_croniter_features (macro half)
#[test]
fn macros_match_their_expansion() {
    let anchor = utc(2026, 5, 18, 9, 0);
    for (macro_expr, expanded) in [
        ("@yearly", "0 0 1 1 *"),
        ("@annually", "0 0 1 1 *"),
        ("@monthly", "0 0 1 * *"),
        ("@weekly", "0 0 * * 0"),
        ("@daily", "0 0 * * *"),
        ("@midnight", "0 0 * * *"),
        ("@hourly", "0 * * * *"),
        ("@DAILY", "0 0 * * *"),
    ] {
        let mut a = anchor;
        let mut b = anchor;
        for step in 0..20 {
            let na = next_cron_match(macro_expr, a);
            let nb = next_cron_match(expanded, b);
            assert_eq!(na.is_some(), nb.is_some(), "{macro_expr} step {step}");
            if let (Some(na), Some(nb)) = (na, nb) {
                assert_eq!(na, nb, "{macro_expr} vs {expanded} step {step}");
                a = na;
                b = nb;
            }
        }
    }
    for bad in [
        "@reboot",
        "@every_minute",
        "@daily 5",
        "@daily @hourly",
        " @daily",
        "@daily ",
    ] {
        assert!(!is_valid_cron(bad), "macro {bad:?} must be rejected");
    }
}

/// Parity: test_extension_families_are_croniter_features (names half)
#[test]
fn named_fields_match_numeric() {
    let anchor = utc(2026, 5, 18, 9, 0);
    let pairs = [
        ("0 0 * JAN *", "0 0 * 1 *"),
        ("0 0 * jan *", "0 0 * 1 *"),
        ("0 0 * * MON", "0 0 * * 1"),
        ("0 0 * * mon", "0 0 * * 1"),
        ("0 0 * * MON-FRI", "0 0 * * 1-5"),
        ("0 0 * * FRI-MON", "0 0 * * 5-1"),
        ("0 0 * * SUN-SUN", "0 0 * * 0-0"),
        ("0 0 * * SUN-SAT", "0 0 * * 0-6"),
        ("0 0 * JAN-DEC/2 *", "0 0 * 1-12/2 *"),
        ("0 0 * * MON/2", "0 0 * * 1/2"),
    ];
    for (named, numeric) in pairs {
        let mut a = anchor;
        let mut b = anchor;
        for step in 0..12 {
            let na = next_cron_match(named, a).unwrap();
            let nb = next_cron_match(numeric, b).unwrap();
            assert_eq!(
                format_iso(na),
                format_iso(nb),
                "{named} vs {numeric} step {step}"
            );
            a = na;
            b = nb;
        }
    }
    assert!(!is_valid_cron("0 0 * JANUARY *"));
    assert!(!is_valid_cron("0 0 * * SUNDAY"));
}

/// Parity: TestCronLastDayOfMonth
#[test]
fn last_day_of_month() {
    let mut cursor = utc(2026, 1, 15, 12, 0);
    for _ in 0..14 {
        let next = next_cron_match("0 0 L * *", cursor).expect("L match");
        assert_eq!(
            next.day(),
            hive_triggers::cron::days_in_month(next.year(), next.month() as i32) as u32
        );
        assert_eq!((next.hour(), next.minute(), next.second()), (0, 0, 0));
        cursor = next;
    }
    let mut cursor = utc(2026, 5, 18, 9, 0);
    let next = next_cron_match("0 0 L * MON", cursor).expect("L+MON");
    assert_eq!(format_iso(next), "2026-05-25T00:00:00+00:00");
    let next = next_cron_match("0 0 L * MON", next).expect("L+MON second");
    assert_eq!(format_iso(next), "2026-05-31T00:00:00+00:00");
    cursor = utc(2026, 5, 18, 9, 0);
    let _ = cursor;
}

/// Parity: TestCronLastWeekdayOfMonth
#[test]
fn last_weekday_of_month() {
    for (expr, dow) in [("0 0 * * L5", 5), ("0 0 * * L0", 0), ("0 0 * * L6", 6)] {
        let mut cursor = utc(2026, 1, 1, 0, 0);
        for _ in 0..12 {
            let next = next_cron_match(expr, cursor).expect("last weekday");
            assert_eq!(weekday(next), dow, "{expr} weekday");
            assert!(
                next.day() + 7
                    > hive_triggers::cron::days_in_month(next.year(), next.month() as i32) as u32,
                "{expr} is not the last such weekday"
            );
            cursor = next;
        }
    }
    let cursor = utc(2026, 1, 1, 0, 0);
    // l7 is Sunday only in the 5-field form; the 6-field form disables it.
    assert!(is_valid_cron("0 0 * * l7"));
    assert!(!is_valid_cron("0 0 * * l7 0"));
    let next = next_cron_match("0 0 * * l7", cursor).expect("l7");
    assert_eq!(weekday(next), 0);
}

/// Parity: TestCronNthWeekday
#[test]
fn nth_weekday() {
    let mut cursor = utc(2026, 1, 1, 0, 0);
    for _ in 0..12 {
        let next = next_cron_match("0 0 * * 1#2", cursor).expect("1#2");
        assert_eq!(weekday(next), 1);
        assert_eq!((next.day() - 1) / 7 + 1, 2);
        cursor = next;
    }
    let next = next_cron_match("0 0 * * MON-FRI#2", utc(2026, 5, 18, 9, 0)).expect("MON-FRI#2");
    assert_eq!(format_iso(next), "2026-06-08T00:00:00+00:00");
    assert!(!is_valid_cron("0 0 * * 1,2#3"));
    assert!(is_valid_cron("0 0 * * 1#2,1"));
    assert!(!is_valid_cron("0 0 * * 1#6"));
    assert!(!is_valid_cron("0 0 * * 1#0"));
    assert!(!is_valid_cron("0 0 * * 1-5#2"));
    assert!(is_valid_cron("0 0 * * MON-FRI#2"));
}

/// Parity: TestCronNthWeekdayDayOrBranches
#[test]
fn nth_weekday_day_or_branches() {
    let anchor = utc(2026, 5, 18, 9, 0);
    // DOW collapsed to "*": intersect day-of-month with nth weekday.
    let next = next_cron_match("0 0 */2 * MON-SUN#2", anchor).unwrap();
    assert_eq!(format_iso(next), "2026-06-09T00:00:00+00:00");
    // Literal DOW list: the union reduces to the nth weekday.
    let next = next_cron_match("0 0 */2 * MON#2", anchor).unwrap();
    assert_eq!(format_iso(next), "2026-06-08T00:00:00+00:00");
}

/// Parity: TestCronQuestionMark
#[test]
fn question_mark_in_day_fields() {
    let anchor = utc(2026, 5, 18, 9, 0);
    for (q, plain) in [
        ("0 0 ? * *", "0 0 * * *"),
        ("0 0 * * ?", "0 0 * * *"),
        ("0 0 ? * MON", "0 0 * * MON"),
        ("0 0 ? * * 0 2026-2030", "0 0 * * * 0 2026-2030"),
    ] {
        let mut a = anchor;
        let mut b = anchor;
        for step in 0..10 {
            let na = next_cron_match(q, a).unwrap();
            let nb = next_cron_match(plain, b).unwrap();
            assert_eq!(format_iso(na), format_iso(nb), "{q} step {step}");
            a = na;
            b = nb;
        }
    }
    for bad in ["0 0 ? ? *", "0 0 15 ? *", "0 0 ?/2 * *", "0 0 * ? *"] {
        assert!(!is_valid_cron(bad), "{bad} must be rejected");
    }
}

/// Parity: TestCronWrapRange
#[test]
fn wrap_ranges() {
    let mut cursor = utc(2026, 5, 18, 9, 0);
    let mut minutes = BTreeSet::new();
    for _ in 0..60 {
        let next = next_cron_match("5-1 * * * *", cursor).unwrap();
        minutes.insert(next.minute());
        cursor = next;
    }
    let want: BTreeSet<u32> = [0u32, 1].into_iter().chain(5..=59).collect();
    assert_eq!(minutes, want);

    let mut cursor = utc(2026, 5, 18, 9, 0);
    for expected in [
        "2026-05-18T09:05:00+00:00",
        "2026-05-18T09:10:00+00:00",
        "2026-05-18T09:15:00+00:00",
        "2026-05-18T09:20:00+00:00",
        "2026-05-18T09:25:00+00:00",
        "2026-05-18T09:30:00+00:00",
        "2026-05-18T09:35:00+00:00",
        "2026-05-18T09:40:00+00:00",
        "2026-05-18T09:45:00+00:00",
        "2026-05-18T09:50:00+00:00",
        "2026-05-18T09:55:00+00:00",
        "2026-05-18T10:00:00+00:00",
    ] {
        let next = next_cron_match("5-1/5 * * * *", cursor).unwrap();
        assert_eq!(format_iso(next), expected);
        cursor = next;
    }

    for (named, numeric) in [
        ("0 0 * * FRI-MON", "0 0 * * 5-1"),
        ("0 0 * NOV-FEB *", "0 0 * 11-2 *"),
        ("0 22-2 * * *", "0 22,23,0,1,2 * * *"),
    ] {
        let mut a = utc(2026, 5, 18, 9, 0);
        for step in 0..20 {
            let na = next_cron_match(named, a).unwrap();
            let nb = next_cron_match(numeric, a).unwrap();
            assert_eq!(format_iso(na), format_iso(nb), "{named} step {step}");
            a = na;
        }
    }
}

/// Parity: TestCronSevenFieldYear
#[test]
fn seven_field_year() {
    let anchor = utc(2026, 5, 18, 9, 0);
    assert!(next_cron_match("0 0 1 1 * 0 2026", anchor).is_none());
    let next = next_cron_match("0 0 1 1 * 0 2025-2030", anchor).unwrap();
    assert_eq!(format_iso(next), "2027-01-01T00:00:00+00:00");
    let next = next_cron_match("0 0 1 1 * 0 2027", anchor).unwrap();
    assert_eq!(format_iso(next), "2027-01-01T00:00:00+00:00");
    assert!(next_cron_match("0 0 1 1 * 0 2027", next).is_none());
    for bad in ["0 0 * * * 0 1969", "0 0 * * * 0 2100", "0 0 * * * 2026"] {
        assert!(!is_valid_cron(bad), "{bad}");
    }
    let next = next_cron_match("0 0 * * * 0 2028-2026", anchor).unwrap();
    assert_eq!(next.year(), 2026);
}

/// Parity: TestCronFieldAliasesAndWRejection
#[test]
fn field_aliases_and_w_rejection() {
    assert!(!is_valid_cron("0 0 0 * *"));
    assert!(is_valid_cron("0 0 0 * * 0"));
    assert!(!is_valid_cron("0 0 0 * * 0 2026"));
    let next = next_cron_match("0 0 0 * * 0", utc(2026, 5, 18, 9, 0)).unwrap();
    assert_eq!((next.day(), next.hour()), (1, 0));
    assert!(is_valid_cron("0 0 * * 7"));
    assert!(!is_valid_cron("0 0 * * 7 0"));
    assert!(!is_valid_cron("0 0 * * 7 0 2026"));
    for bad in ["0 0 15W * *", "0 0 1W * *", "0 0 LW * *", "0 0 * * 1W"] {
        assert!(!is_valid_cron(bad), "{bad}");
    }
}

/// Parity: TestNextCronMatchSixFieldLayoutAndBoundaries
#[test]
fn six_field_seconds_layout_and_boundaries() {
    let anchor = utc(2026, 5, 18, 9, 0);
    let next = next_cron_match("0 9 * * * 30", anchor).unwrap();
    assert_eq!(format_iso(next), "2026-05-18T09:00:30+00:00");

    let mut cursor = utc_sec(2026, 5, 18, 23, 59, 50);
    for expected in [
        "2026-05-18T23:59:55+00:00",
        "2026-05-19T00:00:00+00:00",
        "2026-05-19T00:00:05+00:00",
    ] {
        let got = next_cron_match("* * * * * */5", cursor).unwrap();
        assert_eq!(format_iso(got), expected);
        cursor = got;
    }

    let micro = Utc.with_ymd_and_hms(2026, 5, 18, 9, 0, 0).unwrap()
        + chrono::Duration::microseconds(500_000);
    let got = next_cron_match("* * * * * *", micro).unwrap();
    assert_eq!(format_iso(got), "2026-05-18T09:00:01+00:00");
    let got = next_cron_match("* * * * *", micro).unwrap();
    assert_eq!(format_iso(got), "2026-05-18T09:01:00+00:00");
}

/// Parity: TestCronNextMatchAcrossLeapCenturyGap
#[test]
fn next_match_across_leap_century_gap() {
    let next = next_cron_match("0 0 29 2 *", utc(2097, 3, 1, 0, 0)).expect("leap match");
    assert_eq!(format_iso(next), "2104-02-29T00:00:00+00:00");
    assert!(next_cron_match("0 0 30 2 *", utc(2026, 1, 1, 0, 0)).is_none());
}

/// Basic structural coverage that does not need the fixture.
#[test]
fn schedule_exposes_matching_and_parsing() {
    let schedule = parse_cron("0 9 * * 1-5 30").unwrap();
    assert!(schedule.matches(utc_sec(2026, 5, 18, 9, 0, 30)));
    assert!(!schedule.matches(utc_sec(2026, 5, 18, 9, 0, 31)));
    assert!(!schedule.matches(utc_sec(2026, 5, 17, 9, 0, 30)));
    assert!(!schedule.matches(utc_sec(2026, 5, 18, 9, 1, 30)));
    assert!(parse_cron("not a cron").is_none());
    assert!(parse_cron("").is_none());
    assert!(parse_cron("* * * *").is_none());
    assert!(parse_cron("* * * * * * * *").is_none());
}
