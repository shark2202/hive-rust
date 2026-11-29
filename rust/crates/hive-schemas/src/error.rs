//! Schema validation errors.
//!
//! Trace: DATA-02. Upstream: Pydantic `ValidationError` / `ValueError` raised by
//! `framework/schemas/`; reference: go_hive/go-hive/internal/schemas.

use thiserror::Error;

/// A schema validation failure.
///
/// Upstream raises Pydantic `ValidationError` (missing/typed fields, enum
/// values, range constraints) or `ValueError` (custom validators). The variants
/// keep the same information so callers can branch on it (R-011).
#[derive(Debug, Error)]
pub enum SchemaError {
    /// A Pydantic field without a default was missing from the input.
    #[error("{kind}: missing required field \"{field}\"")]
    MissingField {
        /// The model name, e.g. `"goal"`.
        kind: &'static str,
        /// The field name, e.g. `"id"`.
        field: &'static str,
    },
    /// An enum field carried a value outside its declared variants.
    #[error("{kind}: invalid value \"{value}\"")]
    InvalidEnum {
        /// The model name.
        kind: &'static str,
        /// The rejected value.
        value: String,
    },
    /// A `ge`/`le` constrained number fell outside its range.
    #[error("{field} must be between {min} and {max}")]
    OutOfRange {
        /// The field name.
        field: &'static str,
        /// Inclusive lower bound.
        min: f64,
        /// Inclusive upper bound.
        max: f64,
    },
    /// `ToolAccessConfig.policy == "all"` — rejected by the model validator.
    #[error("{0}")]
    PolicyAll(String),
    /// A timestamp string could not be parsed.
    #[error("{0}")]
    Timestamp(String),
    /// JSON (de)serialization failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
