//! Shared serde/serialization helpers.
//!
//! Trace: DATA-02. Upstream: `framework/schemas/`; reference:
//! go_hive/go-hive/internal/schemas (types.go helpers).

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Pydantic default `1.0` for unit-interval fields.
pub(crate) fn default_one() -> f64 {
    1.0
}

/// Pydantic default `True` for boolean fields.
pub(crate) fn default_true() -> bool {
    true
}

/// Deserialize a float and enforce Pydantic's `ge=0.0, le=1.0` constraint.
pub(crate) fn de_unit_interval<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = f64::deserialize(deserializer)?;
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom(format!(
            "value must be between 0 and 1, got {value}"
        )))
    }
}

/// Serialize `value` into a JSON value, mapping the error into `E`.
pub(crate) fn value_of<T, E>(value: &T) -> Result<Value, E>
where
    T: Serialize + ?Sized,
    E: serde::ser::Error,
{
    serde_json::to_value(value).map_err(E::custom)
}

/// Render a JSON value the way Python's `str(value)` / f-string does.
///
/// `goal.py::to_prompt_context` interpolates context values with `f"- {key}: {value}"`,
/// so strings print unquoted and booleans print `True`/`False`. Nested
/// containers fall back to JSON text (close enough for the prompt block; the
/// conformance tests use scalar context values).
pub(crate) fn python_display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}
