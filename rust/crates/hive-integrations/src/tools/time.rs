//! Current time tool.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/time_tool/time_tool.py::get_current_time`.
//! Reference: `go_hive/go-hive/internal/tools/integrations/time.go`.
//!
//! Parity: `zoneinfo.ZoneInfo(name)` → [`chrono_tz::Tz`]; an unknown zone
//! returns `{"error": "Invalid timezone: <name>"}` (Python catches
//! `KeyError` and returns the same dictionary). `datetime.isoformat()` maps to
//! RFC 3339 with the offset spelled `+00:00` and fractional seconds only when
//! non-zero, matching `SecondsFormat::AutoSi`.

use std::collections::HashMap;

use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "time_tool";

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "get_current_time",
        "Get the current date and time.",
        vec![ParamDef::optional("timezone", "string", json!("UTC"))],
    )
}

fn handler(_args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move {
        let timezone = optional_str(&_args, "timezone", "UTC");
        current_time_at(&timezone, Utc::now())
    })
}

/// Render the time dictionary for `now` in `timezone`.
///
/// Returns the upstream error object for unknown zones. Kept public so tests
/// pin exact formatting with a fixed instant.
pub fn current_time_at(timezone: &str, now: DateTime<Utc>) -> Value {
    let Ok(tz) = timezone.parse::<Tz>() else {
        // Parity: ZoneInfo raises KeyError for unknown names; the upstream
        // handler returns this dictionary instead of failing the call.
        return error_object(format!("Invalid timezone: {timezone}"));
    };
    let local = now.with_timezone(&tz);
    json!({
        "datetime": local.to_rfc3339_opts(SecondsFormat::AutoSi, false),
        "date": local.format("%Y-%m-%d").to_string(),
        "time": local.format("%H:%M:%S").to_string(),
        "timezone": timezone,
        "day_of_week": local.format("%A").to_string(),
        "unix_timestamp": now.timestamp(),
    })
}

/// Zone-name → canonical name cache used by the parity tests.
pub fn known_timezones() -> HashMap<&'static str, &'static str> {
    let mut map = HashMap::new();
    map.insert("UTC", "UTC");
    map.insert("America/New_York", "America/New_York");
    map.insert("Asia/Kolkata", "Asia/Kolkata");
    map.insert("Europe/London", "Europe/London");
    map
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-30T12:34:56Z")
            .expect("constant timestamp")
            .with_timezone(&Utc)
    }

    #[test]
    fn utc_renders_iso_offset_and_fields() {
        let value = current_time_at("UTC", fixed());
        assert_eq!(value["datetime"], "2026-11-30T12:34:56+00:00");
        assert_eq!(value["date"], "2026-11-30");
        assert_eq!(value["time"], "12:34:56");
        assert_eq!(value["timezone"], "UTC");
        assert_eq!(value["day_of_week"], "Monday");
        assert_eq!(value["unix_timestamp"], 1_796_042_096i64);
    }

    #[test]
    fn fractional_seconds_are_preserved() {
        let instant = DateTime::parse_from_rfc3339("2026-11-30T12:34:56.123456Z")
            .expect("constant timestamp")
            .with_timezone(&Utc);
        let value = current_time_at("UTC", instant);
        assert_eq!(value["datetime"], "2026-11-30T12:34:56.123456+00:00");
        // Python int() truncates: unix_timestamp ignores sub-second precision.
        assert_eq!(value["unix_timestamp"], 1_796_042_096i64);
    }

    #[test]
    fn new_york_offsets_and_weekday_shift() {
        let value = current_time_at("America/New_York", fixed());
        assert_eq!(value["datetime"], "2026-11-30T07:34:56-05:00");
        assert_eq!(value["time"], "07:34:56");
        assert_eq!(value["day_of_week"], "Monday");
    }

    #[test]
    fn kolkata_half_hour_offset() {
        let value = current_time_at("Asia/Kolkata", fixed());
        assert_eq!(value["datetime"], "2026-11-30T18:04:56+05:30");
    }

    #[test]
    fn invalid_timezone_returns_upstream_error() {
        let value = current_time_at("Mars/Olympus_Mons", fixed());
        assert_eq!(
            value,
            json!({"error": "Invalid timezone: Mars/Olympus_Mons"})
        );
    }
}
