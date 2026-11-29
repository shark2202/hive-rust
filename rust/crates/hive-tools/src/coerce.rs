//! Lenient tool-argument coercion.
//!
//! Trace: RT-07. Parity: `internal/tools/coerce.go` (`CoerceToolInput`),
//! which mirrors the upstream Python tool-input coercer tests
//! (`core/tests/test_tool_input_coercer.py`). LLMs routinely send `"42"` for
//! an integer or `{"label": "A"}` where a string is expected; the host
//! normalizes those before executing the tool so the executor sees the shape
//! its schema promised.

use serde_json::{Map, Value};

/// Keys a label/option object may use to carry its string value, in order.
const STRING_EXTRACT_KEYS: &[&str] = &["label", "value", "text", "name", "title", "display"];

/// Coerce `input` in place against the tool's declared property schemas.
///
/// Unknown properties and values that do not resolve to the expected type are
/// left untouched.
pub fn coerce_tool_input(tool: &crate::tool::Tool, input: &mut Map<String, Value>) {
    let schema = tool.input_schema();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (key, value) in input.iter_mut() {
        let Some(property_schema) = properties.get(key).and_then(Value::as_object) else {
            continue;
        };
        if let Some(coerced) = coerce_value(value, property_schema) {
            *value = coerced;
        }
    }
}

/// Return the coerced value when one of the expected types can be produced.
fn coerce_value(value: &Value, schema: &Map<String, Value>) -> Option<Value> {
    let expected = schema.get("type")?;
    if let Value::Array(types) = expected {
        for kind in types {
            let mut branch = schema.clone();
            branch.insert("type".to_string(), kind.clone());
            if let Some(coerced) = coerce_value(value, &branch) {
                return Some(coerced);
            }
        }
        return None;
    }
    match expected.as_str()? {
        "integer" => coerce_integer(value),
        "number" => coerce_number(value),
        "boolean" => coerce_boolean(value),
        "string" => coerce_string(value),
        "array" => coerce_array(value, schema),
        "object" => coerce_object(value, schema),
        _ => None,
    }
}

fn coerce_integer(value: &Value) -> Option<Value> {
    if value.is_boolean() || value_is_integer(value) {
        return None;
    }
    let text = value.as_str()?;
    let number = parse_number(text)?;
    if number.fract() != 0.0 {
        return None;
    }
    Some(Value::from(number as i64))
}

fn coerce_number(value: &Value) -> Option<Value> {
    if value.is_boolean() || value.is_number() {
        return None;
    }
    let text = value.as_str()?;
    let number = parse_number(text)?;
    if number.fract() == 0.0 && number.is_finite() {
        Some(Value::from(number as i64))
    } else {
        serde_json::Number::from_f64(number).map(Value::Number)
    }
}

fn coerce_boolean(value: &Value) -> Option<Value> {
    if value.is_boolean() {
        return None;
    }
    let text = value.as_str()?.trim().to_ascii_lowercase();
    match text.as_str() {
        "true" => Some(Value::Bool(true)),
        "false" => Some(Value::Bool(false)),
        _ => None,
    }
}

fn coerce_string(value: &Value) -> Option<Value> {
    if value.is_string() {
        return None;
    }
    let object = value.as_object()?;
    extract_string_from_object(object).map(Value::String)
}

fn coerce_array(value: &Value, schema: &Map<String, Value>) -> Option<Value> {
    let mut changed = false;
    let mut list: Vec<Value> = match value {
        Value::String(text) => match parse_json(text) {
            Some(Value::Array(items)) => {
                changed = true;
                items
            }
            _ => return Some(Value::Array(vec![value.clone()])),
        },
        Value::Array(items) => items.clone(),
        _ => return Some(Value::Array(vec![value.clone()])),
    };

    if let Some(items_schema) = schema.get("items").and_then(Value::as_object) {
        let mut item_changed = false;
        for item in &mut list {
            if let Some(coerced) = coerce_value(item, items_schema) {
                *item = coerced;
                item_changed = true;
            }
        }
        changed |= item_changed;
    }
    if changed {
        Some(Value::Array(list))
    } else {
        None
    }
}

fn coerce_object(value: &Value, schema: &Map<String, Value>) -> Option<Value> {
    let mut changed = false;
    let mut object = match value {
        Value::String(text) => match parse_json(text) {
            Some(Value::Object(map)) => {
                changed = true;
                map
            }
            _ => return None,
        },
        Value::Object(map) => map.clone(),
        _ => return None,
    };
    if let Some(sub_properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, item) in &mut object {
            let Some(sub_schema) = sub_properties.get(key).and_then(Value::as_object) else {
                continue;
            };
            if let Some(coerced) = coerce_value(item, sub_schema) {
                *item = coerced;
                changed = true;
            }
        }
    }
    if changed {
        Some(Value::Object(object))
    } else {
        None
    }
}

fn extract_string_from_object(object: &Map<String, Value>) -> Option<String> {
    for key in STRING_EXTRACT_KEYS {
        if let Some(Value::String(text)) = object.get(*key)
            && !text.is_empty()
        {
            return Some(text.clone());
        }
    }
    if object.len() == 1
        && let Some(Value::String(text)) = object.values().next()
        && !text.is_empty()
    {
        return Some(text.clone());
    }
    None
}

fn parse_json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

fn parse_number(text: &str) -> Option<f64> {
    let parsed: f64 = text.trim().parse().ok()?;
    if parsed.is_nan() || parsed.is_infinite() {
        return None;
    }
    Some(parsed)
}

fn value_is_integer(value: &Value) -> bool {
    value.as_i64().is_some() || value.as_u64().is_some()
}

#[cfg(test)]
mod tests {
    // Parity: internal/tools/coerce.go and
    // core/tests/test_tool_input_coercer.py.
    use super::*;
    use crate::tool::Tool;
    use serde_json::json;

    fn coerce(schema: Value, input: Value) -> Value {
        let tool = Tool::new("t", "test", schema);
        let mut map = input.as_object().cloned().expect("object");
        coerce_tool_input(&tool, &mut map);
        Value::Object(map)
    }

    fn props(kind: &str) -> Value {
        json!({"type": "object", "properties": {"n": {"type": kind}}})
    }

    #[test]
    fn string_to_integer() {
        assert_eq!(
            coerce(props("integer"), json!({"n": "42"})),
            json!({"n": 42})
        );
    }

    #[test]
    fn fractional_string_is_not_an_integer() {
        assert_eq!(
            coerce(props("integer"), json!({"n": "3.14"})),
            json!({"n": "3.14"})
        );
    }

    #[test]
    fn string_to_number_keeps_whole_numbers_integral() {
        assert_eq!(
            coerce(props("number"), json!({"n": "42"})),
            json!({"n": 42})
        );
        assert_eq!(
            coerce(props("number"), json!({"n": "3.5"})),
            json!({"n": 3.5})
        );
    }

    #[test]
    fn nan_and_inf_are_rejected() {
        assert_eq!(
            coerce(props("number"), json!({"n": "inf"})),
            json!({"n": "inf"})
        );
        assert_eq!(
            coerce(props("number"), json!({"n": "NaN"})),
            json!({"n": "NaN"})
        );
    }

    #[test]
    fn string_to_boolean() {
        assert_eq!(
            coerce(
                json!({"type": "object", "properties": {
                    "a": {"type": "boolean"},
                    "b": {"type": "boolean"},
                    "c": {"type": "boolean"}
                }}),
                json!({"a": "true", "b": "False", "c": "nope"})
            ),
            json!({"a": true, "b": false, "c": "nope"})
        );
    }

    #[test]
    fn union_type_first_match_wins() {
        assert_eq!(
            coerce(
                json!({"type": "object", "properties": {"x": {"type": ["integer", "string"]}}}),
                json!({"x": "42"})
            ),
            json!({"x": 42})
        );
    }

    #[test]
    fn string_array_unwraps_label_objects() {
        assert_eq!(
            coerce(
                json!({"type": "object", "properties": {"xs": {"type": "array", "items": {"type": "string"}}}}),
                json!({"xs": [{"label": "A"}, {"value": "B"}, {"text": "C"}]})
            ),
            json!({"xs": ["A", "B", "C"]})
        );
    }

    #[test]
    fn single_key_object_falls_back_to_sole_value() {
        assert_eq!(
            coerce(
                json!({"type": "object", "properties": {"xs": {"type": "array", "items": {"type": "string"}}}}),
                json!({"xs": [{"weird": "A"}]})
            ),
            json!({"xs": ["A"]})
        );
    }

    #[test]
    fn json_string_array_is_parsed_and_bad_json_wraps() {
        let schema = json!({"type": "object", "properties": {"xs": {"type": "array", "items": {"type": "string"}}}});
        assert_eq!(
            coerce(schema.clone(), json!({"xs": "[\"A\",\"B\"]"})),
            json!({"xs": ["A", "B"]})
        );
        assert_eq!(
            coerce(schema, json!({"xs": "not json [["})),
            json!({"xs": ["not json [["]})
        );
    }

    #[test]
    fn nested_object_properties_are_coerced() {
        assert_eq!(
            coerce(
                json!({"type": "object", "properties": {
                    "q": {"type": "object", "properties": {"limit": {"type": "integer"}}}
                }}),
                json!({"q": {"limit": "5"}})
            ),
            json!({"q": {"limit": 5}})
        );
    }

    #[test]
    fn unknown_properties_are_untouched() {
        assert_eq!(
            coerce(props("integer"), json!({"unknown": "42"})),
            json!({"unknown": "42"})
        );
    }
}
