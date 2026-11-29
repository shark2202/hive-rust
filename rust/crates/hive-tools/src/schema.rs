//! JSON-Schema helpers: argument validation and small schema builders.
//!
//! Trace: RT-07. Parity: the harness layer in
//! `framework/tools/harness_tools.py` validates arguments with pydantic and
//! answers `{"error": "Invalid arguments for <name>: <exc>"}`. The wrapper
//! prefix is contract; the inner pydantic text is not reproducible without
//! pydantic, so the detail is rendered as a compact, stable message
//! (`// Parity-exempt:` inner detail text).

use serde_json::{Value, json};

use crate::tool::Tool;

/// One argument validation failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgumentError {
    /// Argument name.
    pub field: String,
    /// What went wrong.
    pub message: String,
}

impl std::fmt::Display for ArgumentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// Validate `input` against the tool's object schema.
///
/// Rules mirror pydantic's `extra="ignore"` model: unknown keys are ignored,
/// missing required keys fail, and a present value must match the declared
/// type (or one branch of an `anyOf`, including `null`).
///
/// Parity-exempt: the exact pydantic message text; the list of failing fields
/// and the accept/reject decision are the contract.
pub fn validate_arguments(
    tool: &Tool,
    input: &serde_json::Map<String, Value>,
) -> Result<(), Vec<ArgumentError>> {
    let schema = tool.input_schema();
    let Some(object) = schema.as_object() else {
        return Ok(());
    };
    let properties = object.get("properties").and_then(Value::as_object);
    let mut errors = Vec::new();

    if let Some(required) = object.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            match input.get(name) {
                None | Some(Value::Null) => errors.push(ArgumentError {
                    field: name.to_string(),
                    message: "field required".to_string(),
                }),
                Some(_) => {}
            }
        }
    }

    let Some(properties) = properties else {
        return finish(errors);
    };
    for (name, value) in input {
        if value.is_null() {
            // A required-null is caught above; an optional null passes (the
            // Python schemas declare nullable properties as anyOf [T, null]).
            continue;
        }
        let Some(property_schema) = properties.get(name) else {
            continue;
        };
        if !matches_schema(value, property_schema) {
            errors.push(ArgumentError {
                field: name.clone(),
                message: format!(
                    "expected {}, got {}",
                    describe_schema_type(property_schema),
                    describe_value_type(value)
                ),
            });
        }
    }
    finish(errors)
}

fn finish(errors: Vec<ArgumentError>) -> Result<(), Vec<ArgumentError>> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Render the harness-style error content: `Invalid arguments for <name>: ...`.
///
/// Parity: `harness_tools.build_harness_tool` returns
/// `{"error": f"Invalid arguments for {name}: {exc}"}` (a normal result, not
/// an error-marked one).
pub fn invalid_arguments_content(tool_name: &str, errors: &[ArgumentError]) -> String {
    let detail = errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    let qualified = format!("Invalid arguments for {tool_name}: {detail}");
    let quoted = serde_json::to_string(&qualified).unwrap_or_else(|_| "\"\"".to_string());
    format!("{{\"error\": {quoted}}}")
}

fn matches_schema(value: &Value, schema: &Value) -> bool {
    let Some(object) = schema.as_object() else {
        return true;
    };
    if let Some(any_of) = object.get("anyOf").and_then(Value::as_array)
        && any_of.iter().any(|branch| matches_schema(value, branch))
    {
        return true;
    }
    match object.get("type") {
        None => true,
        Some(Value::Array(types)) => types.iter().any(|kind| matches_type(value, kind)),
        Some(kind) => matches_type(value, kind),
    }
}

fn matches_type(value: &Value, kind: &Value) -> bool {
    match kind.as_str() {
        Some("integer") => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value.as_f64().is_some_and(|number| number.fract() == 0.0)
        }
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("string") => value.is_string(),
        Some("array") => value.is_array(),
        Some("object") => value.is_object(),
        Some("null") => value.is_null(),
        _ => true,
    }
}

fn describe_schema_type(schema: &Value) -> String {
    if let Some(any_of) = schema.get("anyOf").and_then(Value::as_array) {
        let kinds: Vec<String> = any_of
            .iter()
            .map(|branch| {
                branch
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("any")
                    .to_string()
            })
            .collect();
        return kinds.join(" | ");
    }
    match schema.get("type") {
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" | "),
        Some(Value::String(kind)) => kind.clone(),
        _ => "any".to_string(),
    }
}

fn describe_value_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A JSON-Schema string property.
pub fn string_schema() -> Value {
    json!({"type": "string"})
}

#[cfg(test)]
mod tests {
    // Parity: framework/tools/harness_tools.py (pydantic wrapper);
    // Parity-exempt: the inner validation message text.
    use super::*;

    fn tool(schema: Value) -> Tool {
        Tool::new("t", "test", schema)
    }

    #[test]
    fn missing_required_field_is_reported() {
        let tool = tool(json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
        }));
        let errors = validate_arguments(&tool, &serde_json::Map::new()).expect_err("missing");
        assert_eq!(errors[0].field, "path");
        assert_eq!(
            invalid_arguments_content("t", &errors),
            "{\"error\": \"Invalid arguments for t: path: field required\"}"
        );
    }

    #[test]
    fn unknown_properties_are_ignored() {
        let tool = tool(json!({"type": "object", "properties": {}}));
        let mut input = serde_json::Map::new();
        input.insert("extra".into(), json!(1));
        assert!(validate_arguments(&tool, &input).is_ok());
    }

    #[test]
    fn type_mismatch_is_reported() {
        let tool = tool(json!({
            "type": "object",
            "properties": {"n": {"type": "integer"}},
        }));
        let mut input = serde_json::Map::new();
        input.insert("n".into(), json!("3.14"));
        let errors = validate_arguments(&tool, &input).expect_err("type");
        assert_eq!(errors[0].message, "expected integer, got string");
    }

    #[test]
    fn any_of_accepts_nullable_and_union_types() {
        let tool = tool(json!({
            "type": "object",
            "properties": {
                "cwd": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                "n": {"type": ["integer", "string"]},
            },
        }));
        let mut input = serde_json::Map::new();
        input.insert("cwd".into(), Value::Null);
        input.insert("n".into(), json!("42"));
        assert!(validate_arguments(&tool, &input).is_ok());
    }

    #[test]
    fn optional_null_passes_even_with_scalar_schema() {
        let tool = tool(json!({"type": "object", "properties": {"x": {"type": "string"}}}));
        let mut input = serde_json::Map::new();
        input.insert("x".into(), Value::Null);
        assert!(validate_arguments(&tool, &input).is_ok());
    }
}
