//! croniter 6.0.0-compatible schedule parsing and next-match search.
//!
//! Trace: DATA-13. Parity: Python `croniter` (via
//! `framework/host/triggers.py::_missed_for_cron`) and
//! `core/tests/test_cron_seconds_parity.py`; structure reference
//! `go_hive/go-hive/internal/triggers/cron.go`.
//!
//! Accepted grammar:
//!
//! * 5 fields — `minute hour day month weekday`, fires at second 0;
//! * 6 fields — croniter's default layout with seconds **last**;
//! * 7 fields — the same plus a trailing year (1970..2099).
//!
//! Names, macros, `L`, `#n`, `?`, wrap-around ranges and the field-count
//! dependent aliases follow croniter's expansion rules. Quartz extensions
//! croniter 6.0.0 rejects (`W`, `L-n`, bare `L` in day-of-week) are rejected
//! here too.

use std::sync::OnceLock;

use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc};
use regex::Regex;

const F_MINUTE: usize = 0;
const F_HOUR: usize = 1;
const F_DAY: usize = 2;
const F_MONTH: usize = 3;
const F_DOW: usize = 4;
const F_SECOND: usize = 5;
const F_YEAR: usize = 6;

const FIELD_RANGES: [(i32, i32); 7] = [
    (0, 59),
    (0, 23),
    (1, 31),
    (1, 12),
    (0, 6),
    (0, 59),
    (1970, 2099),
];

/// croniter's `LEN_MEANS_ALL`: an expansion covering the whole domain
/// collapses to `*` in the day fields when its sibling contains a wildcard.
const LEN_MEANS_ALL: [usize; 7] = [60, 24, 31, 12, 7, 60, 130];

const YEAR_BASE: i32 = 1970;
const YEAR_SPAN: usize = 130;

/// croniter's complete macro table, matched against the whole lowercased
/// expression. No other macro exists.
fn macro_expansion(expr: &str) -> Option<&'static str> {
    Some(match expr {
        "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        "@daily" => "0 0 * * *",
        "@weekly" => "0 0 * * 0",
        "@monthly" => "0 0 1 * *",
        "@yearly" | "@annually" => "0 0 1 1 *",
        _ => return None,
    })
}

fn month_name(token: &str) -> Option<i32> {
    Some(match token {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    })
}

fn dow_name(token: &str) -> Option<i32> {
    Some(match token {
        "sun" => 0,
        "mon" => 1,
        "tue" => 2,
        "wed" => 3,
        "thu" => 4,
        "fri" => 5,
        "sat" => 6,
        _ => return None,
    })
}

fn step_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^([^-]+)-([^-/]+)(/([0-9]+))?$").expect("INFALLIBLE: constant cron regex")
    })
}

fn star_step_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\*(/.+)$").expect("INFALLIBLE: constant cron regex"))
}

fn slash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.+)/(.+)$").expect("INFALLIBLE: constant cron regex"))
}

fn star_or_int_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([0-9]+|\*)$").expect("INFALLIBLE: constant cron regex"))
}

fn digits_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9]+$").expect("INFALLIBLE: constant cron regex"))
}

/// The `#n` / `l<dow>` constraints attached to one weekday.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NthSet {
    /// Bit `n` is set for "nth weekday" 1..=5.
    mask: u8,
    /// "last such weekday".
    last: bool,
}

#[derive(Clone, Debug)]
struct FieldExpansion {
    values: Vec<i32>,
    last: bool,
    star_token: bool,
    count: usize,
    nth: Vec<(i32, NthSet)>,
}

impl FieldExpansion {
    fn bits(&self, min: i32, max: i32) -> u64 {
        if self.star_token {
            let mut set = 0u64;
            for v in min..=max {
                set |= 1u64 << (v as u32);
            }
            return set;
        }
        let mut set = 0u64;
        for &v in &self.values {
            set |= 1u64 << (v as u32);
        }
        set
    }

    fn nth_set(&self, dow: i32) -> Option<NthSet> {
        self.nth.iter().find(|(v, _)| *v == dow).map(|(_, s)| *s)
    }
}

/// A parsed cron schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronSchedule {
    seconds: u64,
    minutes: u64,
    hours: u64,
    doms: u64,
    months: u64,
    dows: u64,
    dom_last: bool,
    nth: Vec<(i32, NthSet)>,
    has_nth: bool,
    dom_restricted: bool,
    dow_restricted: bool,
    years: [u64; 3],
    year_set: bool,
}

/// Parse a cron expression, returning `None` for anything croniter rejects.
pub fn parse_cron(expr: &str) -> Option<CronSchedule> {
    let mut lowered = expr.to_lowercase();
    if let Some(macro_expr) = macro_expansion(&lowered) {
        lowered = macro_expr.to_string();
    }
    let fields: Vec<&str> = lowered.split_whitespace().collect();
    let nfields = fields.len();
    if !matches!(nfields, 5..=7) {
        return None;
    }

    let minute_exp = expand_field(F_MINUTE, fields[0], nfields)?;
    let hour_exp = expand_field(F_HOUR, fields[1], nfields)?;
    let dom_exp = expand_field(F_DAY, fields[2], nfields)?;
    let month_exp = expand_field(F_MONTH, fields[3], nfields)?;
    let dow_exp = expand_field(F_DOW, fields[4], nfields)?;

    let second_exp = if nfields >= 6 {
        expand_field(F_SECOND, fields[5], nfields)?
    } else {
        FieldExpansion {
            values: vec![0],
            last: false,
            star_token: false,
            count: 1,
            nth: Vec::new(),
        }
    };

    let year_exp = if nfields == 7 {
        Some(expand_field(F_YEAR, fields[6], nfields)?)
    } else {
        None
    };

    // croniter rejects mixing literal weekdays with nth-weekday syntax unless
    // the DOW field expanded to the whole week.
    if !dow_exp.nth.is_empty() {
        for &v in &dow_exp.values {
            if dow_exp.nth_set(v).is_none() && dow_exp.values.len() != 7 {
                return None;
            }
        }
    }

    // day_or only combines the day fields when neither expanded to "*".
    let dom_star = dom_exp.star_token
        || (dom_exp.count == LEN_MEANS_ALL[F_DAY] && fields[F_DOW].contains('*'));
    let dow_star = dow_exp.star_token
        || (dow_exp.count == LEN_MEANS_ALL[F_DOW] && fields[F_DAY].contains('*'));

    let mut schedule = CronSchedule {
        seconds: second_exp.bits(0, 59),
        minutes: minute_exp.bits(0, 59),
        hours: hour_exp.bits(0, 23),
        doms: dom_exp.bits(1, 31),
        months: month_exp.bits(1, 12),
        dows: dow_exp.bits(0, 6),
        dom_last: dom_exp.last,
        nth: dow_exp.nth.clone(),
        has_nth: !dow_exp.nth.is_empty(),
        dom_restricted: !dom_star,
        dow_restricted: !dow_star,
        years: [0; 3],
        year_set: false,
    };

    if let Some(year_exp) = year_exp {
        let year_star = year_exp.star_token || year_exp.count == LEN_MEANS_ALL[F_YEAR];
        if !year_star {
            schedule.year_set = true;
            for &v in &year_exp.values {
                let idx = v - YEAR_BASE;
                if !(0..YEAR_SPAN as i32).contains(&idx) {
                    return None;
                }
                let bit = idx as usize;
                schedule.years[bit / 64] |= 1u64 << (bit % 64);
            }
        }
    }
    Some(schedule)
}

/// Whether croniter accepts this expression.
pub fn is_valid_cron(expr: &str) -> bool {
    parse_cron(expr).is_some()
}

/// First schedule match strictly after `after` (croniter `get_next`).
pub fn next_cron_match(expr: &str, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    parse_cron(expr)?.next(after)
}

fn expand_field(idx: usize, field: &str, nfields: usize) -> Option<FieldExpansion> {
    let mut field = field;
    if field.contains('?') {
        if field != "?" || (idx != F_DAY && idx != F_DOW) {
            return None;
        }
        field = "*";
    }

    let mut exp = FieldExpansion {
        values: Vec::new(),
        last: false,
        star_token: false,
        count: 0,
        nth: Vec::new(),
    };

    for element in field.split(',') {
        if element.is_empty() {
            return None;
        }
        let mut base = element;
        let mut nth = 0;
        let mut nth_last = false;
        let mut has_nth = false;
        if idx == F_DOW {
            let (b, n, l, has) = split_dow_nth(element)?;
            base = b;
            nth = n;
            nth_last = l;
            has_nth = has;
        }

        let (values, is_last, is_star) = expand_element(idx, base, nfields)?;
        if is_star {
            exp.star_token = true;
        }
        if is_last && !has_nth {
            exp.last = true;
        }
        if has_nth {
            for &v in &values {
                match exp.nth.iter_mut().find(|(cv, _)| *cv == v) {
                    Some((_, set)) => {
                        if nth_last {
                            set.last = true;
                        } else {
                            set.mask |= 1u8 << (nth as u32);
                        }
                    }
                    None => {
                        let mut set = NthSet::default();
                        if nth_last {
                            set.last = true;
                        } else {
                            set.mask |= 1u8 << (nth as u32);
                        }
                        exp.nth.push((v, set));
                    }
                }
            }
        }
        for v in values {
            if !exp.values.contains(&v) {
                exp.values.push(v);
            }
        }
    }

    exp.values.sort_unstable();
    exp.count = exp.values.len() + usize::from(exp.last);
    Some(exp)
}

/// Recognise croniter's two day-of-week special forms: `<value>#<n>` and
/// `l<value>`. The base returned is what croniter re-parses after stripping
/// the suffix. `Ok` with `has = false` means "pass the token through
/// unchanged so the normal parser rejects it"; `Err` means a syntactically
/// special form with an invalid ordinal.
fn split_dow_nth(element: &str) -> Option<(&str, i32, bool, bool)> {
    if element.len() > 1 && element.starts_with('l') && digits_re().is_match(&element[1..]) {
        return Some((&element[1..], 0, true, true));
    }
    let Some(hash) = element.find('#') else {
        return Some((element, 0, false, false));
    };
    let he = &element[..hash];
    let ordinal = &element[hash + 1..];
    if !digits_re().is_match(ordinal) || !dow_he_valid(he) {
        return Some((element, 0, false, false));
    }
    let n: i32 = ordinal.parse().ok()?;
    if !(1..=5).contains(&n) {
        return None;
    }
    Some((he, n, false, true))
}

/// Mirrors the `he` branch of croniter's `special_dow_re`.
fn dow_he_valid(he: &str) -> bool {
    if he.is_empty() {
        return false;
    }
    let is_word = he
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if is_word {
        return true;
    }
    if he.matches('-').count() != 1 {
        return false;
    }
    let mut parts = he.splitn(2, '-');
    let (Some(left), Some(right)) = (parts.next(), parts.next()) else {
        return false;
    };
    if dow_name(left).is_some() {
        return dow_name(right).is_some();
    }
    if month_name(left).is_some() {
        return month_name(right).is_some();
    }
    false
}

/// Parse one comma-separated element. `(values, is_last, is_star)`.
fn expand_element(idx: usize, element: &str, nfields: usize) -> Option<(Vec<i32>, bool, bool)> {
    let (min, max) = FIELD_RANGES[idx];

    let mut t = element.to_string();
    if let Some(caps) = star_step_re().captures(&t) {
        t = format!("{min}-{max}{}", &caps[1]);
    }
    let mut step_caps = step_re().captures(&t);
    if step_caps.is_none() {
        // croniter rewrites "a/n" to "a-MAX/n" before trying the range regex.
        if let Some(sm) = slash_re().captures(element) {
            t = format!("{}-{max}/{}", &sm[1], &sm[2]);
        }
        step_caps = step_re().captures(&t);
    }

    if let Some(caps) = step_caps {
        let low_str = &caps[1];
        let mut high_str = caps[2].to_string();
        let step_str = caps.get(4).map(|m| m.as_str());
        // croniter special-cases the upper bound "l" of a day-of-month range.
        if idx == F_DAY && high_str == "l" {
            high_str = "31".to_string();
        }
        let low = range_band(idx, low_str)?;
        let high = range_band(idx, &high_str)?;
        let step = match step_str {
            Some(s) => {
                let n: i32 = s.parse().ok()?;
                if n <= 0 {
                    return None;
                }
                n
            }
            None => 1,
        };
        let low = value_alias(low, idx, nfields);
        let high = value_alias(high, idx, nfields);
        if low.max(high) > max {
            return None;
        }

        let mut rng: Vec<i32> = if low > high {
            let mut rng = seq(low, max, step);
            let mut to_skip = 0;
            if let Some(&last_val) = rng.last() {
                let already_skipped = max - last_val;
                let curpos = last_val - min;
                if curpos + step > (max - min + 1) && already_skipped < step {
                    to_skip = step - already_skipped;
                }
            }
            rng.extend(seq(min + to_skip, high, step));
            rng
        } else if low == high {
            // croniter quirk: equal bounds mean the whole field cycle.
            seq(min, max, step)
        } else {
            seq(low, high, step)
        };
        for &v in &rng {
            if v < min || v > max {
                return None;
            }
        }
        rng.sort_unstable();
        rng.dedup();
        return Some((rng, false, false));
    }

    if t.starts_with('-') {
        return None;
    }
    if !star_or_int_re().is_match(&t) {
        let (v, is_last) = alpha_conv(idx, &t)?;
        if is_last {
            return Some((Vec::new(), true, false));
        }
        let v = value_alias(v, idx, nfields);
        if v < min || v > max {
            return None;
        }
        return Some((vec![v], false, false));
    }
    if t == "*" {
        return Some((Vec::new(), false, true));
    }
    let n: i32 = t.parse().ok()?;
    let n = value_alias(n, idx, nfields);
    if n < min || n > max {
        return None;
    }
    Some((vec![n], false, false))
}

/// Resolve one bound of a range. croniter's band check runs before name
/// conversion, so a day-of-month "l" is only valid as a standalone token.
fn range_band(idx: usize, band: &str) -> Option<i32> {
    if digits_re().is_match(band) {
        return band.parse().ok();
    }
    let (v, is_last) = alpha_conv(idx, band)?;
    if is_last { None } else { Some(v) }
}

/// croniter's ALPHACONV table. `is_last` marks day-of-month "l".
fn alpha_conv(idx: usize, token: &str) -> Option<(i32, bool)> {
    match idx {
        F_DAY if token == "l" => Some((0, true)),
        F_MONTH => month_name(token).map(|v| (v, false)),
        F_DOW => dow_name(token).map(|v| (v, false)),
        _ => None,
    }
}

/// croniter's LOWMAP aliases, disabled for some field/field-count pairs.
fn value_alias(v: i32, idx: usize, nfields: usize) -> i32 {
    if idx == F_DAY && v == 0 && nfields == 6 {
        return 1;
    }
    if idx == F_DOW && v == 7 && nfields == 5 {
        return 0;
    }
    v
}

fn seq(lo: i32, hi: i32, step: i32) -> Vec<i32> {
    if lo > hi || step <= 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(((hi - lo) / step + 1) as usize);
    let mut v = lo;
    while v <= hi {
        out.push(v);
        v += step;
    }
    out
}

impl CronSchedule {
    /// First match strictly after `after`, at whole-second resolution.
    pub fn next(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let candidate = floor_second(after)?.checked_add_signed(chrono::Duration::seconds(1))?;
        let start_year = candidate.year();
        let mut last_year = start_year + 400;
        if self.year_set && last_year > FIELD_RANGES[F_YEAR].1 {
            last_year = FIELD_RANGES[F_YEAR].1;
        }

        for year in start_year..=last_year {
            if self.year_set && !self.year_selected(year) {
                continue;
            }
            let first_month: u32 = if year == start_year {
                candidate.month()
            } else {
                1
            };
            for month in first_month..=12 {
                if self.months & (1u64 << month) == 0 {
                    continue;
                }
                let last_day = days_in_month(year, month as i32) as u32;
                let first_day: u32 = if year == start_year && month == candidate.month() {
                    candidate.day()
                } else {
                    1
                };
                for day in first_day..=last_day {
                    let day_start = Utc.with_ymd_and_hms(year, month, day, 0, 0, 0).single()?;
                    if !self.matches_day(day_start) {
                        continue;
                    }
                    let (mut first_hour, mut first_minute, mut first_second) = (0u32, 0u32, 0u32);
                    if year == start_year && month == candidate.month() && day == candidate.day() {
                        first_hour = candidate.hour();
                        first_minute = candidate.minute();
                        first_second = candidate.second();
                    }
                    for hour in first_hour..24 {
                        if self.hours & (1u64 << hour) == 0 {
                            continue;
                        }
                        let minute_start = if hour == first_hour { first_minute } else { 0 };
                        for minute in minute_start..60 {
                            if self.minutes & (1u64 << minute) == 0 {
                                continue;
                            }
                            let second_start = if hour == first_hour && minute == minute_start {
                                first_second
                            } else {
                                0
                            };
                            for second in second_start..60 {
                                if self.seconds & (1u64 << second) == 0 {
                                    continue;
                                }
                                return Utc
                                    .with_ymd_and_hms(year, month, day, hour, minute, second)
                                    .single();
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// Whether `t` is an exact schedule tick (seconds included).
    pub fn matches(&self, t: DateTime<Utc>) -> bool {
        if self.seconds & (1u64 << t.second()) == 0 {
            return false;
        }
        self.matches_minute(t)
    }

    fn matches_minute(&self, t: DateTime<Utc>) -> bool {
        if self.minutes & (1u64 << t.minute()) == 0 {
            return false;
        }
        if self.hours & (1u64 << t.hour()) == 0 {
            return false;
        }
        self.matches_day(t)
    }

    /// Date-level match: year, month, day-of-month and day-of-week with the
    /// croniter `day_or` rule and the `#n`/`l<dow>` branches.
    pub(crate) fn matches_day(&self, t: DateTime<Utc>) -> bool {
        if self.year_set && !self.year_selected(t.year()) {
            return false;
        }
        if self.months & (1u64 << t.month()) == 0 {
            return false;
        }
        if self.has_nth {
            let nth_match = self.matches_nth_weekday(t);
            if self.dow_restricted || !self.dom_restricted {
                return nth_match;
            }
            return self.matches_day_of_month(t) && nth_match;
        }
        let dom_match = self.matches_day_of_month(t);
        let dow_match = self.dows & (1u64 << weekday_index(t)) != 0;
        if self.dom_restricted && self.dow_restricted {
            return dom_match || dow_match;
        }
        dom_match && dow_match
    }

    fn matches_day_of_month(&self, t: DateTime<Utc>) -> bool {
        if self.doms & (1u64 << t.day()) != 0 {
            return true;
        }
        self.dom_last && t.day() == days_in_month(t.year(), t.month() as i32) as u32
    }

    fn matches_nth_weekday(&self, t: DateTime<Utc>) -> bool {
        let Some(set) = self.nth.iter().find(|(d, _)| *d == weekday_index(t) as i32) else {
            return false;
        };
        let set = set.1;
        let day = t.day();
        let occurrence = (day - 1) / 7 + 1;
        if occurrence <= 5 && set.mask & (1u8 << occurrence) != 0 {
            return true;
        }
        if set.last {
            return day + 7 > days_in_month(t.year(), t.month() as i32) as u32;
        }
        false
    }

    fn year_selected(&self, year: i32) -> bool {
        let idx = year - YEAR_BASE;
        if !(0..YEAR_SPAN as i32).contains(&idx) {
            return false;
        }
        let bit = idx as usize;
        self.years[bit / 64] & (1u64 << (bit % 64)) != 0
    }

    /// Count schedule ticks in `[lo, hi]`, both on the same calendar day.
    pub(crate) fn count_between(&self, lo: DateTime<Utc>, hi: DateTime<Utc>) -> usize {
        if hi < lo {
            return 0;
        }
        if lo.hour() == 0
            && lo.minute() == 0
            && lo.second() == 0
            && hi.hour() == 23
            && hi.minute() == 59
            && hi.second() == 59
        {
            return self.hours.count_ones() as usize
                * self.minutes.count_ones() as usize
                * self.seconds.count_ones() as usize;
        }
        let mut count = 0usize;
        for hour in lo.hour()..=hi.hour() {
            if self.hours & (1u64 << hour) == 0 {
                continue;
            }
            let minute_start = if hour == lo.hour() { lo.minute() } else { 0 };
            let minute_end = if hour == hi.hour() { hi.minute() } else { 59 };
            for minute in minute_start..=minute_end {
                if self.minutes & (1u64 << minute) == 0 {
                    continue;
                }
                let second_start = if hour == lo.hour() && minute == lo.minute() {
                    lo.second()
                } else {
                    0
                };
                let second_end = if hour == hi.hour() && minute == hi.minute() {
                    hi.second()
                } else {
                    59
                };
                if second_start > second_end {
                    continue;
                }
                count += (self.seconds & second_range_mask(second_start, second_end)).count_ones()
                    as usize;
            }
        }
        count
    }

    /// Append matching timestamps in `[lo, hi]` until the report cap.
    pub(crate) fn append_ticks(
        &self,
        lo: DateTime<Utc>,
        hi: DateTime<Utc>,
        ticks: &mut Vec<String>,
        max_ticks: usize,
    ) {
        for hour in lo.hour()..=hi.hour() {
            if ticks.len() >= max_ticks {
                return;
            }
            if self.hours & (1u64 << hour) == 0 {
                continue;
            }
            let minute_start = if hour == lo.hour() { lo.minute() } else { 0 };
            let minute_end = if hour == hi.hour() { hi.minute() } else { 59 };
            for minute in minute_start..=minute_end {
                if ticks.len() >= max_ticks {
                    return;
                }
                if self.minutes & (1u64 << minute) == 0 {
                    continue;
                }
                let second_start = if hour == lo.hour() && minute == lo.minute() {
                    lo.second()
                } else {
                    0
                };
                let second_end = if hour == hi.hour() && minute == hi.minute() {
                    hi.second()
                } else {
                    59
                };
                for second in second_start..=second_end {
                    if ticks.len() >= max_ticks {
                        return;
                    }
                    if self.seconds & (1u64 << second) == 0 {
                        continue;
                    }
                    if let Some(tick) = Utc
                        .with_ymd_and_hms(lo.year(), lo.month(), lo.day(), hour, minute, second)
                        .single()
                    {
                        ticks.push(crate::iso::format_iso(tick));
                    }
                }
            }
        }
    }
}

/// Floor to the start of the containing second.
pub(crate) fn floor_second(t: DateTime<Utc>) -> Option<DateTime<Utc>> {
    Utc.timestamp_opt(t.timestamp(), 0).single()
}

fn second_range_mask(lo: u32, hi: u32) -> u64 {
    let low = if lo == 0 { 0 } else { (1u64 << lo) - 1 };
    let high = if hi >= 63 {
        u64::MAX
    } else {
        (1u64 << (hi + 1)) - 1
    };
    high & !low
}

fn weekday_index(t: DateTime<Utc>) -> u32 {
    t.weekday().num_days_from_sunday()
}

pub fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if chrono::NaiveDate::from_ymd_opt(year, 2, 29).is_some() {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}
