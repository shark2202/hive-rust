//! Python-compatible value model used by the sandboxed evaluator.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/safe_eval.py` (it evaluates
//! real Python objects). Rust needs concrete variants for the value domain the
//! whitelist can produce; the semantics of equality, truthiness, ordering,
//! `str`/`repr`, iteration and hashing follow Python 3.11 (R-014, R-015).

use std::cmp::Ordering;
use std::fmt;

use super::error::EvalError;

/// A value produced by [`super::safe_eval`].
///
/// The variants mirror the Python object types the whitelist can reach. Tuples
/// and sets are distinct from lists because Python distinguishes them
/// (`(1,) != [1]`, `str((1,)) == "(1,)"`).
#[derive(Debug, Clone)]
pub enum Value {
    /// Python `None`.
    None,
    /// Python `bool` (a subclass of `int` for arithmetic/comparison).
    Bool(bool),
    /// Python `int` restricted to `i64` (see the crate-level parity notes).
    Int(i64),
    /// Python `float`.
    Float(f64),
    /// Python `str` (a sequence of Unicode scalar values).
    Str(String),
    /// Python `list`.
    List(Vec<Value>),
    /// Python `tuple`.
    Tuple(Vec<Value>),
    /// Python `dict` with insertion order and Python key equality.
    Dict(PyDict),
    /// Python `set` (insertion ordered here; membership follows Python equality).
    Set(PySet),
    /// A whitelisted builtin function referenced by name.
    Builtin(String),
    /// A bound method on a builtin receiver, e.g. `d.get` or `s.lower`.
    BoundMethod(BoundMethod),
}

impl Value {
    /// Python `bool(value)`.
    pub fn is_truthy(&self) -> bool {
        py_truthy(self)
    }

    /// Python `type(value).__name__`.
    pub fn type_name(&self) -> &'static str {
        py_type_name(self)
    }

    /// Python `str(value)`.
    pub fn to_py_string(&self) -> String {
        py_str(self)
    }

    /// Python `repr(value)`.
    pub fn to_py_repr(&self) -> String {
        py_repr(self)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&py_str(self))
    }
}

/// A bound method on a whitelisted receiver.
#[derive(Debug, Clone)]
pub struct BoundMethod {
    /// The receiver the method is bound to.
    pub receiver: Box<Value>,
    /// The method name (already checked against the method allow-list).
    pub name: String,
}

/// A Python `dict` with insertion order and Python key equality.
#[derive(Debug, Clone, Default)]
pub struct PyDict {
    entries: Vec<(Value, Value)>,
}

impl PyDict {
    /// An empty dictionary.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a dictionary from `(key, value)` pairs.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (Value, Value)>) -> Self {
        let mut dict = Self::new();
        for (key, value) in pairs {
            // INFALLIBLE: construction from literals in this crate uses
            // hashable keys; callers that need the error use `insert`.
            let _ = dict.insert(key, value);
        }
        dict
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the dictionary is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Insert or replace `key`, returning the previous value.
    ///
    /// Python raises `TypeError` for unhashable keys; the error text matches.
    pub fn insert(&mut self, key: Value, value: Value) -> Result<Option<Value>, EvalError> {
        ensure_hashable(&key)?;
        for (existing_key, existing_value) in &mut self.entries {
            if py_eq(existing_key, &key) {
                return Ok(Some(std::mem::replace(existing_value, value)));
            }
        }
        self.entries.push((key, value));
        Ok(None)
    }

    /// Look up `key`.
    pub fn get(&self, key: &Value) -> Result<Option<&Value>, EvalError> {
        ensure_hashable(key)?;
        for (existing_key, value) in &self.entries {
            if py_eq(existing_key, key) {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &Value) -> Result<bool, EvalError> {
        self.get(key).map(|value| value.is_some())
    }

    /// Keys in insertion order.
    pub fn keys(&self) -> Vec<Value> {
        self.entries.iter().map(|(key, _)| key.clone()).collect()
    }

    /// Values in insertion order.
    pub fn values(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|(_, value)| value.clone())
            .collect()
    }

    /// `(key, value)` pairs in insertion order.
    pub fn items(&self) -> Vec<(Value, Value)> {
        self.entries.clone()
    }

    /// Entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    /// Convenience lookup by string key.
    pub fn get_str(&self, key: &str) -> Result<Option<&Value>, EvalError> {
        self.get(&Value::Str(key.to_owned()))
    }
}

/// A Python `set` with Python equality semantics.
#[derive(Debug, Clone, Default)]
pub struct PySet {
    items: Vec<Value>,
}

impl PySet {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Add `value`; Python raises `TypeError` for unhashable values.
    pub fn insert(&mut self, value: Value) -> Result<(), EvalError> {
        ensure_hashable(&value)?;
        if !self.items.iter().any(|existing| py_eq(existing, &value)) {
            self.items.push(value);
        }
        Ok(())
    }

    /// Membership test.
    pub fn contains(&self, value: &Value) -> Result<bool, EvalError> {
        ensure_hashable(value)?;
        Ok(self.items.iter().any(|existing| py_eq(existing, value)))
    }

    /// Elements in insertion order.
    pub fn items(&self) -> Vec<Value> {
        self.items.clone()
    }

    /// Iterate elements.
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.items.iter()
    }
}

/// Python hashability: lists, dicts, sets and tuples containing them are not
/// hashable and therefore cannot be dict keys / set members.
pub fn ensure_hashable(value: &Value) -> Result<(), EvalError> {
    match value {
        Value::List(_) => Err(EvalError::TypeError("unhashable type: 'list'".to_owned())),
        Value::Dict(_) => Err(EvalError::TypeError("unhashable type: 'dict'".to_owned())),
        Value::Set(_) => Err(EvalError::TypeError("unhashable type: 'set'".to_owned())),
        Value::Tuple(items) => {
            for item in items {
                ensure_hashable(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Python `type(value).__name__`.
pub fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::None => "NoneType",
        Value::Bool(_) => "bool",
        Value::Int(_) => "int",
        Value::Float(_) => "float",
        Value::Str(_) => "str",
        Value::List(_) => "list",
        Value::Tuple(_) => "tuple",
        Value::Dict(_) => "dict",
        Value::Set(_) => "set",
        Value::Builtin(_) | Value::BoundMethod(_) => "builtin_function_or_method",
    }
}

/// Python truthiness.
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::None => false,
        Value::Bool(value) => *value,
        Value::Int(value) => *value != 0,
        // INFALLIBLE: every float is truthy except (positive/negative) zero;
        // NaN is truthy in Python and `NaN != 0.0` is true.
        Value::Float(value) => *value != 0.0,
        Value::Str(value) => !value.is_empty(),
        Value::List(items) | Value::Tuple(items) => !items.is_empty(),
        Value::Dict(dict) => !dict.is_empty(),
        Value::Set(set) => !set.is_empty(),
        Value::Builtin(_) | Value::BoundMethod(_) => true,
    }
}

/// A Python number, preserving int-ness for arithmetic.
#[derive(Debug, Clone, Copy)]
pub struct PyNumber {
    /// Whether the value was an `int` (or `bool`).
    pub is_int: bool,
    /// Integer value when `is_int`.
    pub int: i64,
    /// Floating value when `!is_int`.
    pub float: f64,
}

/// Convert `bool`/`int`/`float` to a [`PyNumber`].
pub fn as_number(value: &Value) -> Option<PyNumber> {
    match value {
        Value::Bool(value) => {
            let int = i64::from(*value);
            Some(PyNumber {
                is_int: true,
                int,
                float: int as f64,
            })
        }
        Value::Int(int) => Some(PyNumber {
            is_int: true,
            int: *int,
            float: *int as f64,
        }),
        Value::Float(float) => Some(PyNumber {
            is_int: false,
            int: 0,
            float: *float,
        }),
        _ => None,
    }
}

/// Convert `bool`/`int` to `i64` (Python treats `bool` as an integer).
pub fn as_integer(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(value) => Some(i64::from(*value)),
        Value::Int(value) => Some(*value),
        _ => None,
    }
}

const I64_MIN_AS_F64: f64 = -9_223_372_036_854_775_808.0;
const I64_UPPER_AS_F64: f64 = 9_223_372_036_854_775_808.0;

fn int_float_eq(int: i64, float: f64) -> bool {
    if float.is_nan() || !(I64_MIN_AS_F64..I64_UPPER_AS_F64).contains(&float) {
        return false;
    }
    // INFALLIBLE: range checked above; `fract` excludes non-integral floats.
    float.fract() == 0.0 && float as i64 == int
}

fn int_float_cmp(int: i64, float: f64) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    if float >= I64_UPPER_AS_F64 {
        return Some(Ordering::Less);
    }
    if float < I64_MIN_AS_F64 {
        return Some(Ordering::Greater);
    }
    if float.fract() == 0.0 {
        return Some(int.cmp(&(float as i64)));
    }
    // Non-integral floats are exactly representable relative to `int` only
    // below 2^53, where the `as f64` conversion is lossless.
    let left = int as f64;
    left.partial_cmp(&float)
        .filter(|_| int.unsigned_abs() <= (1u64 << 53))
}

/// Python `==` over the evaluator's value domain.
pub fn py_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::None, Value::None) => true,
        (Value::Str(left), Value::Str(right)) => left == right,
        (Value::List(left), Value::List(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| py_eq(left, right))
        }
        (Value::Tuple(left), Value::Tuple(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| py_eq(left, right))
        }
        (Value::Dict(left), Value::Dict(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    // INFALLIBLE: keys already stored in `left` are hashable.
                    right
                        .get(key)
                        .ok()
                        .flatten()
                        .is_some_and(|other| py_eq(value, other))
                })
        }
        (Value::Set(left), Value::Set(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|item| right.contains(item).unwrap_or(false))
        }
        (Value::Builtin(left), Value::Builtin(right)) => left == right,
        (Value::BoundMethod(left), Value::BoundMethod(right)) => {
            left.name == right.name && py_eq(&left.receiver, &right.receiver)
        }
        _ => {
            let (Some(left), Some(right)) = (as_number(left), as_number(right)) else {
                return false;
            };
            match (left.is_int, right.is_int) {
                (true, true) => left.int == right.int,
                (false, false) => left.float.partial_cmp(&right.float) == Some(Ordering::Equal),
                (true, false) => int_float_eq(left.int, right.float),
                (false, true) => int_float_eq(right.int, left.float),
            }
        }
    }
}

/// Python ordering (`<`, `<=`, `>`, `>=`). `None` for unordered values such as
/// NaN comparisons, which Python evaluates as false rather than raising.
pub fn py_cmp(left: &Value, right: &Value) -> Result<Option<Ordering>, EvalError> {
    if let (Some(left), Some(right)) = (as_number(left), as_number(right)) {
        return Ok(match (left.is_int, right.is_int) {
            (true, true) => Some(left.int.cmp(&right.int)),
            (false, false) => left.float.partial_cmp(&right.float),
            (true, false) => int_float_cmp(left.int, right.float),
            (false, true) => int_float_cmp(right.int, left.float).map(Ordering::reverse),
        });
    }
    match (left, right) {
        (Value::Str(left), Value::Str(right)) => {
            // UTF-8 byte order is code-point order, matching Python.
            Ok(Some(left.cmp(right)))
        }
        (Value::List(left), Value::List(right)) | (Value::Tuple(left), Value::Tuple(right)) => {
            compare_sequences(left, right)
        }
        _ => Err(unorderable_type_error(left, right)),
    }
}

fn compare_sequences(left: &[Value], right: &[Value]) -> Result<Option<Ordering>, EvalError> {
    let common = left.len().min(right.len());
    for index in 0..common {
        if py_eq(&left[index], &right[index]) {
            continue;
        }
        return py_cmp(&left[index], &right[index]);
    }
    Ok(Some(left.len().cmp(&right.len())))
}

fn unorderable_type_error(left: &Value, right: &Value) -> EvalError {
    EvalError::TypeError(format!(
        "'<' not supported between instances of '{}' and '{}'",
        py_type_name(left),
        py_type_name(right)
    ))
}

/// Python identity (`is`). Scalars compare by type and value; container values
/// are distinct objects in this model, so two independently built containers
/// are never identical (`Parity-exempt`: Rust values are owned, not references).
pub fn py_identity(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::None, Value::None) => true,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::Int(left), Value::Int(right)) => left == right,
        (Value::Float(left), Value::Float(right)) => left.to_bits() == right.to_bits(),
        (Value::Str(left), Value::Str(right)) => left == right,
        (Value::Builtin(left), Value::Builtin(right)) => left == right,
        _ => false,
    }
}

/// Python `in` operator: `container.contains(item)`.
pub fn py_contains(container: &Value, item: &Value) -> Result<bool, EvalError> {
    match container {
        Value::List(items) | Value::Tuple(items) => {
            Ok(items.iter().any(|value| py_eq(value, item)))
        }
        Value::Set(set) => set.contains(item),
        Value::Dict(dict) => dict.contains_key(item),
        Value::Str(haystack) => match item {
            Value::Str(needle) => Ok(haystack.contains(needle.as_str())),
            other => Err(EvalError::TypeError(format!(
                "'in <string>' requires string as left operand, not {}",
                py_type_name(other)
            ))),
        },
        other => Err(EvalError::TypeError(format!(
            "argument of type '{}' is not iterable",
            py_type_name(other)
        ))),
    }
}

/// Iterate a Python iterable into a materialized vector.
pub fn iterable_values(value: &Value) -> Result<Vec<Value>, EvalError> {
    match value {
        Value::List(items) | Value::Tuple(items) => Ok(items.clone()),
        Value::Set(set) => Ok(set.items()),
        Value::Dict(dict) => Ok(dict.keys()),
        Value::Str(text) => Ok(text.chars().map(|c| Value::Str(c.to_string())).collect()),
        other => Err(EvalError::TypeError(format!(
            "'{}' object is not iterable",
            py_type_name(other)
        ))),
    }
}

/// Python `len` for the supported types.
pub fn py_len(value: &Value) -> Option<usize> {
    match value {
        Value::Str(text) => Some(text.chars().count()),
        Value::List(items) | Value::Tuple(items) => Some(items.len()),
        Value::Dict(dict) => Some(dict.len()),
        Value::Set(set) => Some(set.len()),
        _ => None,
    }
}

/// Python `str(value)`.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::None => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Int(value) => value.to_string(),
        Value::Float(value) => format_float(*value),
        Value::Str(value) => value.clone(),
        Value::List(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Tuple(items) => match items.as_slice() {
            [] => "()".to_owned(),
            [single] => format!("({},)", py_repr(single)),
            _ => format!(
                "({})",
                items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
            ),
        },
        Value::Dict(dict) => format!(
            "{{{}}}",
            dict.iter()
                .map(|(key, value)| format!("{}: {}", py_repr(key), py_repr(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Set(set) => {
            if set.is_empty() {
                "set()".to_owned()
            } else {
                format!(
                    "{{{}}}",
                    set.iter().map(py_repr).collect::<Vec<_>>().join(", ")
                )
            }
        }
        Value::Builtin(name) => format!("<built-in function {name}>"),
        Value::BoundMethod(method) => format!("<built-in method {}>", method.name),
    }
}

/// Python `repr(value)`.
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Str(text) => repr_str(text),
        _ => py_str(value),
    }
}

fn repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python `str(float)`: shortest round-trip form with Python's exponent style.
fn format_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".to_owned()
        } else {
            "inf".to_owned()
        };
    }
    let debug = format!("{value:?}");
    if let Some(index) = debug.find(['e', 'E']) {
        let (mantissa, exponent) = debug.split_at(index);
        // INFALLIBLE: Rust's float Debug always emits a valid decimal exponent.
        let exponent: i32 = exponent[1..].parse().unwrap_or(0);
        format!("{mantissa}e{exponent:+03}")
    } else if debug.contains('.') {
        debug
    } else {
        format!("{debug}.0")
    }
}
