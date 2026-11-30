//! Open-Meteo weather tools.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/openmeteo_tool/openmeteo_tool.py`
//! (`weather_get_current`, `weather_get_forecast`).
//!
//! Parity: no API key, 10 s timeout, `raise_for_status()` semantics
//! (`API request failed: <status>`), `days` clamped by validation to
//! `1..=16`, and the upstream field projections
//! (`current_weather` verbatim; daily arrays with `[]` fallbacks).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, required_f64};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "openmeteo_tool";
/// Open-Meteo forecast endpoint.
pub const URL: &str = "https://api.open-meteo.com/v1/forecast";
/// Upstream request timeout (`httpx.get(..., timeout=10)`).
pub const TIMEOUT: Duration = Duration::from_secs(10);

fn current_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "weather_get_current",
        "Get current weather conditions for any location.",
        vec![
            ParamDef::required("latitude", "number"),
            ParamDef::required("longitude", "number"),
        ],
    )
}

fn forecast_definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "weather_get_forecast",
        "Get a multi-day weather forecast for any location.",
        vec![
            ParamDef::required("latitude", "number"),
            ParamDef::required("longitude", "number"),
            ParamDef::optional("days", "integer", json!(7)),
        ],
    )
}

fn current_handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { current_weather(&args, &ctx).await })
}

fn forecast_handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { forecast(&args, &ctx).await })
}

/// Map a transport failure onto the upstream `except Exception` dictionary.
///
/// Parity: the verifier measured `httpx.TimeoutException` stringifying to
/// `"timed out"` (the read-timeout message), so the dictionary carries that
/// text; request errors stringify to their message.
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("timed out"),
        HttpError::Network(message) | HttpError::Other(message) => error_object(message),
    }
}

/// Python `str(float)` query encoding: integral floats keep a `.0` suffix.
fn python_float_text(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

/// `weather_get_current` implementation (public for the parity tests).
pub async fn current_weather(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let (Ok(latitude), Ok(longitude)) = (
        required_f64(args, "latitude"),
        required_f64(args, "longitude"),
    ) else {
        return error_object("Missing required argument: 'latitude' or 'longitude'");
    };

    let response = match ctx
        .http
        .get(
            URL,
            &[
                ("latitude", python_float_text(latitude)),
                ("longitude", python_float_text(longitude)),
                ("current_weather", "true".to_string()),
            ],
            &[],
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };

    if !(200..300).contains(&response.status) {
        return error_object(format!("API request failed: {}", response.status));
    }

    let data: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => return error_object(error.to_string()),
    };
    data.get("current_weather")
        .cloned()
        .unwrap_or_else(|| error_object("No current weather data returned"))
}

/// `weather_get_forecast` implementation (public for the parity tests).
pub async fn forecast(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let (Ok(latitude), Ok(longitude)) = (
        required_f64(args, "latitude"),
        required_f64(args, "longitude"),
    ) else {
        return error_object("Missing required argument: 'latitude' or 'longitude'");
    };
    let days = crate::catalog::optional_i64(args, "days", 7);
    if !(1..=16).contains(&days) {
        return error_object("days must be between 1 and 16");
    }

    let response = match ctx
        .http
        .get(
            URL,
            &[
                ("latitude", python_float_text(latitude)),
                ("longitude", python_float_text(longitude)),
                (
                    "daily",
                    "temperature_2m_max,temperature_2m_min,precipitation_sum,weathercode"
                        .to_string(),
                ),
                ("forecast_days", days.to_string()),
                ("timezone", "auto".to_string()),
            ],
            &[],
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };

    if !(200..300).contains(&response.status) {
        return error_object(format!("API request failed: {}", response.status));
    }

    let data: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => return error_object(error.to_string()),
    };
    let daily = data.get("daily").cloned().unwrap_or_else(|| json!({}));
    let array = |key: &str| daily.get(key).cloned().unwrap_or_else(|| json!([]));
    json!({
        "dates": array("time"),
        "temperature_max": array("temperature_2m_max"),
        "temperature_min": array("temperature_2m_min"),
        "precipitation": array("precipitation_sum"),
        "weathercode": array("weathercode"),
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(current_definition(), current_handler),
        RegisteredTool::new(forecast_definition(), forecast_handler),
    ]
}
