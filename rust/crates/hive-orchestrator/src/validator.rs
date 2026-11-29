//! Output validation for agent nodes.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/validator.py`
//! (`OutputValidator`, `ValidationResult`). Go reference: the session backup
//! `untracked_*_repo_internal_orchestrator_validator.go`.
//!
//! Supported JSON Schema subset (deliberately explicit; upstream delegates to
//! the optional `jsonschema` package):
//!
//! * `type` (string or list of strings) for object/array/string/boolean/null/
//!   number/integer;
//! * `enum`, `const`;
//! * string `minLength`, `maxLength`, `pattern` (Python-compatible regex via
//!   `fancy-regex`, so lookaround/backreferences follow Python `re`);
//! * numeric `minimum`, `maximum`;
//! * object `properties`, `required`, `additionalProperties: false`;
//! * array `items` with a single schema.
//!
//! Any other keyword is ignored, matching the Go reference's subset. Error
//! text follows `jsonschema`'s Draft 7 messages where the Go port already
//! pinned them.
//!
//! `Parity-exempt`: upstream logs a warning when an output value contains code
//! indicators. Logging is not part of the observable boundary (ADR-003), so
//! [`OutputValidator::contains_code_indicators`] exposes the predicate instead.

use fancy_regex::Regex;
use serde_json::{Map, Number, Value};

use crate::code::{char_length, contains_code_indicator};

/// Default maximum length for hallucination screening.
const DEFAULT_MAX_LENGTH: usize = 50_000;

/// Code indicators used by `OutputValidator.validate_no_hallucination`.
const VALIDATOR_CODE_INDICATORS: &[&str] = &[
    "def ",
    "class ",
    "import ",
    "from ",
    "if __name__",
    "async def ",
    "await ",
    "try:",
    "except:",
    "function ",
    "const ",
    "let ",
    "=> {",
    "require(",
    "export ",
    "SELECT ",
    "INSERT ",
    "UPDATE ",
    "DELETE ",
    "DROP ",
    "<script",
    "<?php",
    "<%",
];

/// Result of validating an output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ValidationResult {
    /// Whether validation passed.
    pub success: bool,
    /// Individual validation errors (joined with `"; "` by [`Self::error`]).
    pub errors: Vec<String>,
}

impl ValidationResult {
    /// A successful result with no errors.
    pub fn ok() -> Self {
        Self {
            success: true,
            errors: Vec::new(),
        }
    }

    /// Upstream `ValidationResult.error` property.
    pub fn error(&self) -> String {
        self.errors.join("; ")
    }

    fn from_errors(errors: Vec<String>) -> Self {
        Self {
            success: errors.is_empty(),
            errors,
        }
    }
}

/// Validates node outputs against expected keys, schemas and hallucination
/// heuristics.
#[derive(Debug, Clone, Copy, Default)]
pub struct OutputValidator;

impl OutputValidator {
    /// Create a validator (upstream has no state).
    pub const fn new() -> Self {
        Self
    }

    /// Whether `value` contains any code indicator anywhere in the string.
    pub fn contains_code_indicators(&self, value: &str) -> bool {
        contains_code_indicator(value, VALIDATOR_CODE_INDICATORS)
    }

    /// Validate that all expected keys are present and non-empty.
    ///
    /// Upstream checks `isinstance(output, dict)`; a non-object value produces
    /// `"Output is not a dict, got <type>"`.
    pub fn validate_output_keys(
        &self,
        output: &Value,
        expected_keys: &[&str],
        allow_empty: bool,
        nullable_keys: &[&str],
    ) -> ValidationResult {
        let Value::Object(output) = output else {
            return ValidationResult::from_errors(vec![format!(
                "Output is not a dict, got {}",
                json_type_name(output)
            )]);
        };

        let mut errors = Vec::new();
        for key in expected_keys {
            let nullable = nullable_keys.contains(key);
            let Some(value) = output.get(*key) else {
                if !nullable {
                    errors.push(format!("Missing required output key: '{key}'"));
                }
                continue;
            };
            if allow_empty || nullable {
                continue;
            }
            match value {
                Value::Null => errors.push(format!("Output key '{key}' is None")),
                Value::String(text) if text.trim().is_empty() => {
                    errors.push(format!("Output key '{key}' is empty string"));
                }
                _ => {}
            }
        }
        ValidationResult::from_errors(errors)
    }

    /// Check output values for hallucination signals using the default maximum
    /// length.
    pub fn validate_no_hallucination(&self, output: &Value) -> ValidationResult {
        self.validate_no_hallucination_with_max(output, DEFAULT_MAX_LENGTH)
    }

    /// Check output values for hallucination signals with a custom maximum
    /// string length.
    pub fn validate_no_hallucination_with_max(
        &self,
        output: &Value,
        max_length: usize,
    ) -> ValidationResult {
        let Value::Object(output) = output else {
            return ValidationResult::ok();
        };
        let mut errors = Vec::new();
        for (key, value) in output {
            let Value::String(text) = value else {
                continue;
            };
            // Upstream logs a warning when code indicators are present. Logging
            // is not a boundary contract (ADR-003); the predicate is public as
            // `contains_code_indicators` for callers that want it.
            let length = char_length(text);
            if length > max_length {
                errors.push(format!(
                    "Output key '{key}' exceeds max length ({length} > {max_length})"
                ));
            }
        }
        ValidationResult::from_errors(errors)
    }

    /// Validate `output` against the supported JSON Schema subset.
    pub fn validate_schema(&self, output: &Value, schema: &Value) -> ValidationResult {
        let mut validator = SchemaValidator::default();
        validator.validate(output, schema, "");
        ValidationResult::from_errors(validator.errors)
    }

    /// Run every requested validation in upstream order: expected keys, schema,
    /// then hallucination screening.
    pub fn validate_all(
        &self,
        output: &Value,
        expected_keys: &[&str],
        schema: Option<&Value>,
        check_hallucination: bool,
        nullable_keys: &[&str],
    ) -> ValidationResult {
        let mut errors = Vec::new();
        if !expected_keys.is_empty() {
            errors.extend(
                self.validate_output_keys(output, expected_keys, false, nullable_keys)
                    .errors,
            );
        }
        if let Some(schema) = schema {
            errors.extend(self.validate_schema(output, schema).errors);
        }
        if check_hallucination {
            errors.extend(self.validate_no_hallucination(output).errors);
        }
        ValidationResult::from_errors(errors)
    }
}

#[derive(Default)]
struct SchemaValidator {
    errors: Vec<String>,
}

impl SchemaValidator {
    fn validate(&mut self, value: &Value, schema: &Value, path: &str) {
        let Value::Object(schema) = schema else {
            return;
        };

        if let Some(raw_types) = schema.get("type") {
            let types = schema_types(raw_types);
            if !types.is_empty() && !types.iter().any(|name| matches_type(value, name)) {
                self.errors.push(format!(
                    "{}: {} is not of type {}",
                    schema_path(path),
                    value_repr(value),
                    quoted_list(&types)
                ));
            }
        }

        if let Some(Value::Array(candidates)) = schema.get("enum")
            && !candidates
                .iter()
                .any(|candidate| json_values_equal(value, candidate))
        {
            self.errors.push(format!(
                "{}: {} is not one of {}",
                schema_path(path),
                value_repr(value),
                repr_list(candidates)
            ));
        }

        if let Some(constant) = schema.get("const")
            && !json_values_equal(value, constant)
        {
            self.errors.push(format!(
                "{}: {} is not const {}",
                schema_path(path),
                value_repr(value),
                value_repr(constant)
            ));
        }

        if let Value::String(text) = value {
            let length = char_length(text);
            if let Some(minimum) = integer_keyword(schema, "minLength")
                && length < minimum
            {
                self.errors.push(format!(
                    "{}: {} is too short",
                    schema_path(path),
                    value_repr(value)
                ));
            }
            if let Some(maximum) = integer_keyword(schema, "maxLength")
                && length > maximum
            {
                self.errors.push(format!(
                    "{}: {} is too long",
                    schema_path(path),
                    value_repr(value)
                ));
            }
            if let Some(Value::String(pattern)) = schema.get("pattern") {
                match Regex::new(pattern) {
                    Err(_) => self.errors.push(format!(
                        "{}: invalid schema pattern {}",
                        schema_path(path),
                        value_repr(&Value::String(pattern.clone()))
                    )),
                    Ok(regex) => match regex.is_match(text) {
                        Ok(true) => {}
                        _ => self.errors.push(format!(
                            "{}: {} does not match {}",
                            schema_path(path),
                            value_repr(value),
                            value_repr(&Value::String(pattern.clone()))
                        )),
                    },
                }
            }
        }

        if let Some(number) = value.as_f64() {
            if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
                && number < minimum
            {
                self.errors.push(format!(
                    "{}: {} is less than the minimum of {}",
                    schema_path(path),
                    value_repr(value),
                    minimum
                ));
            }
            if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64)
                && number > maximum
            {
                self.errors.push(format!(
                    "{}: {} is greater than the maximum of {}",
                    schema_path(path),
                    value_repr(value),
                    maximum
                ));
            }
        }

        if let Value::Object(object) = value {
            let properties = schema.get("properties").and_then(Value::as_object);
            if let Some(Value::Array(required)) = schema.get("required") {
                for name in required.iter().filter_map(Value::as_str) {
                    if !object.contains_key(name) {
                        self.errors.push(format!(
                            "{}: '{name}' is a required property",
                            schema_path(path)
                        ));
                    }
                }
            }
            let additional_allowed = match schema.get("additionalProperties") {
                Some(Value::Bool(allowed)) => *allowed,
                _ => true,
            };
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            for key in keys {
                if let Some(child) = properties.and_then(|properties| properties.get(key))
                    && child.is_object()
                {
                    self.validate(&object[key], child, &child_path(path, key));
                    continue;
                }
                if !additional_allowed {
                    self.errors.push(format!(
                        "{}: Additional properties are not allowed ('{key}' was unexpected)",
                        schema_path(path)
                    ));
                }
            }
        }

        if let Value::Array(items) = value
            && let Some(item_schema) = schema.get("items")
            && item_schema.is_object()
        {
            for (index, item) in items.iter().enumerate() {
                self.validate(item, item_schema, &child_path(path, &index.to_string()));
            }
        }
    }
}

fn schema_types(raw: &Value) -> Vec<String> {
    match raw {
        Value::String(name) => vec![name.clone()],
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn matches_type(value: &Value, name: &str) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => match value {
            Value::Number(number) => number_is_integral(number),
            _ => false,
        },
        // Unknown type names are the schema author's error; upstream's optional
        // validator would reject the schema, the Go reference treats them as
        // matching, and this subset follows the Go reference.
        _ => true,
    }
}

fn number_is_integral(number: &Number) -> bool {
    if number.is_i64() || number.is_u64() {
        return true;
    }
    number.as_f64().is_some_and(|value| value.fract() == 0.0)
}

fn integer_keyword(schema: &Map<String, Value>, key: &str) -> Option<usize> {
    let number = schema.get(key)?.as_f64()?;
    if number < 0.0 {
        return None;
    }
    // INFALLIBLE: bounded non-negative schema keyword.
    Some(number as usize)
}

fn schema_path(path: &str) -> &str {
    if path.is_empty() { "root" } else { path }
}

fn child_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number_is_integral(number) {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn json_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => numbers_equal(left, right),
        _ => left == right,
    }
}

fn numbers_equal(left: &Number, right: &Number) -> bool {
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_u64()) {
        return left == right;
    }
    left.as_f64()
        .zip(right.as_f64())
        .is_some_and(|(left, right)| left.partial_cmp(&right) == Some(std::cmp::Ordering::Equal))
}

fn value_repr(value: &Value) -> String {
    // INFALLIBLE: `serde_json::Value` serialization cannot fail.
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
}

fn quoted_list(values: &[String]) -> String {
    values
        .iter()
        .map(|value| format!("'{value}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn repr_list(values: &[Value]) -> String {
    format!(
        "[{}]",
        values.iter().map(value_repr).collect::<Vec<_>>().join(", ")
    )
}
