//! Sandboxed evaluator for edge-condition expressions.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/safe_eval.py`. The
//! evaluator interprets only the whitelisted node types produced by
//! [`super::parser`]; there is no host-language `eval`, no import mechanism and
//! no attribute access outside the allow-list (ADR-006, R-019).
//!
//! `Parity-exempt` hardening beyond upstream, accepted in **ADR-015**:
//! expression length, nesting depth and evaluation steps are bounded, integer
//! results outside `i64` are reported as `ValueError` instead of arbitrary
//! precision integers, and sequence repetition/shift counts are capped.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::error::EvalError;
use super::parser::{BinOp, BoolOp, CmpOp, Node, UnaryOp, parse};
use super::value::{
    BoundMethod, PyDict, PySet, Value, as_integer, as_number, iterable_values, py_cmp, py_contains,
    py_eq, py_identity, py_len, py_repr, py_str, py_truthy, py_type_name,
};

/// Default evaluation timeout, mirroring upstream's signal-based default.
pub const DEFAULT_TIMEOUT_MS: u64 = 100;

/// Maximum number of evaluation steps (`Parity-exempt` hardening).
pub const MAX_EVAL_STEPS: u64 = 1_000_000;

const MAX_POWER_ABS_EXPONENT: f64 = 1_000.0;
const MAX_POWER_RESULT_BITS: u128 = 4_096;
const MAX_REPETITION_COUNT: i64 = 1 << 20;
const MAX_SHIFT_COUNT: i64 = 4_096;

/// Options for [`safe_eval_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvalOptions {
    /// Maximum evaluation time in milliseconds. `None` disables the timeout.
    /// `Some(0)` is rejected with `ValueError`, as upstream does.
    pub timeout_ms: Option<u64>,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            timeout_ms: Some(DEFAULT_TIMEOUT_MS),
        }
    }
}

impl EvalOptions {
    /// Use a custom timeout.
    pub const fn with_timeout(timeout_ms: u64) -> Self {
        Self {
            timeout_ms: Some(timeout_ms),
        }
    }

    /// Disable the execution timeout.
    pub const fn without_timeout() -> Self {
        Self { timeout_ms: None }
    }
}

/// Evaluate `expression` with the default timeout.
///
/// `context` provides the names the expression may read. The builtin functions
/// in the allow-list always take precedence over context entries, matching
/// upstream's `full_context.update(SAFE_FUNCTIONS)`.
pub fn safe_eval(expression: &str, context: &HashMap<String, Value>) -> Result<Value, EvalError> {
    safe_eval_with_options(expression, context, EvalOptions::default())
}

/// Evaluate `expression` with explicit options.
pub fn safe_eval_with_options(
    expression: &str,
    context: &HashMap<String, Value>,
    options: EvalOptions,
) -> Result<Value, EvalError> {
    let mut clock = Instant::now;
    safe_eval_with_clock(expression, context, options, &mut clock)
}

pub(super) fn safe_eval_with_clock(
    expression: &str,
    context: &HashMap<String, Value>,
    options: EvalOptions,
    clock: &mut dyn FnMut() -> Instant,
) -> Result<Value, EvalError> {
    let deadline = match options.timeout_ms {
        None => None,
        Some(0) => {
            return Err(EvalError::ValueError(
                "timeout_ms must be greater than 0".to_owned(),
            ));
        }
        Some(timeout_ms) => Some(clock() + Duration::from_millis(timeout_ms)),
    };

    let tree = parse(expression)?;
    let mut evaluator = Evaluator {
        context,
        deadline,
        timeout_ms: options.timeout_ms.unwrap_or(0),
        clock,
        steps: 0,
    };
    evaluator.evaluate(&tree)
}

struct Evaluator<'a> {
    context: &'a HashMap<String, Value>,
    deadline: Option<Instant>,
    timeout_ms: u64,
    clock: &'a mut dyn FnMut() -> Instant,
    steps: u64,
}

impl Evaluator<'_> {
    fn tick(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        if self.steps > MAX_EVAL_STEPS {
            return Err(EvalError::ValueError(format!(
                "safe_eval exceeded {MAX_EVAL_STEPS} evaluation steps"
            )));
        }
        if let Some(deadline) = self.deadline
            && (self.clock)() >= deadline
        {
            return Err(EvalError::TimeoutError(format!(
                "safe_eval exceeded {}ms execution timeout",
                self.timeout_ms
            )));
        }
        Ok(())
    }

    fn evaluate(&mut self, node: &Node) -> Result<Value, EvalError> {
        self.tick()?;
        match node {
            Node::Constant(value) => Ok(value.clone()),
            Node::Name(name) => self.evaluate_name(name),
            Node::List(elements) => elements
                .iter()
                .map(|element| self.evaluate(element))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::List),
            Node::Tuple(elements) => elements
                .iter()
                .map(|element| self.evaluate(element))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Tuple),
            Node::Dict(entries) => {
                let mut dict = PyDict::new();
                for (key_node, value_node) in entries {
                    let key = self.evaluate(key_node)?;
                    let value = self.evaluate(value_node)?;
                    dict.insert(key, value)?;
                }
                Ok(Value::Dict(dict))
            }
            Node::Binary { op, left, right } => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                apply_binary(*op, &left, &right)
            }
            Node::Unary { op, operand } => {
                let operand = self.evaluate(operand)?;
                apply_unary(*op, &operand)
            }
            Node::Bool { op, values } => self.evaluate_bool(*op, values),
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                let mut left = self.evaluate(left)?;
                for (op, comparator) in ops.iter().zip(comparators) {
                    let right = self.evaluate(comparator)?;
                    if !apply_comparison(*op, &left, &right)? {
                        return Ok(Value::Bool(false));
                    }
                    left = right;
                }
                Ok(Value::Bool(true))
            }
            Node::Conditional {
                test,
                body,
                alternate,
            } => {
                if py_truthy(&self.evaluate(test)?) {
                    self.evaluate(body)
                } else {
                    self.evaluate(alternate)
                }
            }
            Node::Subscript { value, index } => {
                let container = self.evaluate(value)?;
                let index = self.evaluate(index)?;
                subscript_value(&container, &index)
            }
            Node::Attribute { value, attr } => {
                if attr.starts_with('_') {
                    return Err(EvalError::ValueError(format!(
                        "Access to private attribute '{attr}' is not allowed"
                    )));
                }
                let value = self.evaluate(value)?;
                attribute_value(&value, attr)
            }
            Node::Call {
                function,
                arguments,
                keywords,
            } => self.evaluate_call(function, arguments, keywords),
        }
    }

    fn evaluate_name(&self, name: &str) -> Result<Value, EvalError> {
        if is_safe_function(name) {
            return Ok(Value::Builtin(name.to_owned()));
        }
        self.context
            .get(name)
            .cloned()
            .ok_or_else(|| EvalError::NameError(format!("Name '{name}' is not defined")))
    }

    fn evaluate_bool(&mut self, op: BoolOp, values: &[Node]) -> Result<Value, EvalError> {
        match op {
            BoolOp::And => {
                let mut result = Value::Bool(true);
                for value in values {
                    result = self.evaluate(value)?;
                    if !py_truthy(&result) {
                        return Ok(result);
                    }
                }
                Ok(result)
            }
            BoolOp::Or => {
                let mut result = Value::Bool(false);
                for value in values {
                    result = self.evaluate(value)?;
                    if py_truthy(&result) {
                        return Ok(result);
                    }
                }
                Ok(result)
            }
        }
    }

    fn evaluate_call(
        &mut self,
        function: &Node,
        arguments: &[Node],
        keywords: &[(String, Node)],
    ) -> Result<Value, EvalError> {
        let function = self.evaluate(function)?;
        let mut args = Vec::with_capacity(arguments.len());
        for argument in arguments {
            args.push(self.evaluate(argument)?);
        }
        let mut kwargs = Vec::with_capacity(keywords.len());
        for (name, value) in keywords {
            kwargs.push((name.clone(), self.evaluate(value)?));
        }
        self.tick()?;

        match function {
            Value::Builtin(name) => call_builtin(&name, &args, &kwargs),
            Value::BoundMethod(method) => {
                if !is_safe_method(&method.name) {
                    return Err(EvalError::ValueError(
                        "Call to function/method is not allowed".to_owned(),
                    ));
                }
                call_method(&method.receiver, &method.name, &args, &kwargs)
            }
            _ => Err(EvalError::ValueError(
                "Call to function/method is not allowed".to_owned(),
            )),
        }
    }
}

const SAFE_FUNCTIONS: &[&str] = &[
    "len", "int", "float", "str", "bool", "list", "dict", "tuple", "set", "min", "max", "sum",
    "abs", "round", "all", "any",
];

const SAFE_METHODS: &[&str] = &[
    "get", "keys", "values", "items", "lower", "upper", "strip", "split",
];

fn is_safe_function(name: &str) -> bool {
    SAFE_FUNCTIONS.contains(&name)
}

fn is_safe_method(name: &str) -> bool {
    SAFE_METHODS.contains(&name)
}

fn apply_binary(op: BinOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    match op {
        BinOp::Add => add_values(left, right),
        BinOp::Sub | BinOp::Mult | BinOp::Div | BinOp::FloorDiv | BinOp::Mod => {
            arithmetic_values(op, left, right)
        }
        BinOp::Pow => power_values(left, right),
        BinOp::LShift | BinOp::RShift => shift_values(op, left, right),
        BinOp::BitOr | BinOp::BitXor | BinOp::BitAnd => bitwise_values(op, left, right),
    }
}

fn add_values(left: &Value, right: &Value) -> Result<Value, EvalError> {
    match (left, right) {
        (Value::Str(left), Value::Str(right)) => Ok(Value::Str(format!("{left}{right}"))),
        (Value::List(left), Value::List(right)) => {
            let mut values = left.clone();
            values.extend(right.iter().cloned());
            Ok(Value::List(values))
        }
        (Value::Tuple(left), Value::Tuple(right)) => {
            let mut values = left.clone();
            values.extend(right.iter().cloned());
            Ok(Value::Tuple(values))
        }
        _ => arithmetic_values(BinOp::Add, left, right),
    }
}

fn integer_result(value: i128) -> Result<Value, EvalError> {
    i64::try_from(value)
        .map(Value::Int)
        .map_err(|_| EvalError::ValueError("integer operation exceeds safe size limit".to_owned()))
}

fn arithmetic_values(op: BinOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    if op == BinOp::Mult
        && let Some(repeated) = repeat_sequence(left, right)?
    {
        return Ok(repeated);
    }
    let (Some(left_number), Some(right_number)) = (as_number(left), as_number(right)) else {
        return Err(EvalError::TypeError(format!(
            "unsupported operand type(s) for {}: '{}' and '{}'",
            op.symbol(),
            py_type_name(left),
            py_type_name(right)
        )));
    };
    match op {
        BinOp::Add => {
            if left_number.is_int && right_number.is_int {
                integer_result(i128::from(left_number.int) + i128::from(right_number.int))
            } else {
                Ok(Value::Float(left_number.float + right_number.float))
            }
        }
        BinOp::Sub => {
            if left_number.is_int && right_number.is_int {
                integer_result(i128::from(left_number.int) - i128::from(right_number.int))
            } else {
                Ok(Value::Float(left_number.float - right_number.float))
            }
        }
        BinOp::Mult => {
            if left_number.is_int && right_number.is_int {
                integer_result(i128::from(left_number.int) * i128::from(right_number.int))
            } else {
                Ok(Value::Float(left_number.float * right_number.float))
            }
        }
        BinOp::Div => {
            if right_number.float == 0.0 {
                return Err(EvalError::ZeroDivisionError("division by zero".to_owned()));
            }
            Ok(Value::Float(left_number.float / right_number.float))
        }
        BinOp::FloorDiv => {
            if left_number.is_int && right_number.is_int {
                if right_number.int == 0 {
                    return Err(EvalError::ZeroDivisionError(
                        "integer division or modulo by zero".to_owned(),
                    ));
                }
                let left = i128::from(left_number.int);
                let right = i128::from(right_number.int);
                let mut quotient = left / right;
                if left % right != 0 && (left < 0) != (right < 0) {
                    quotient -= 1;
                }
                integer_result(quotient)
            } else {
                if right_number.float == 0.0 {
                    return Err(EvalError::ZeroDivisionError(
                        "float floor division by zero".to_owned(),
                    ));
                }
                Ok(Value::Float(
                    (left_number.float / right_number.float).floor(),
                ))
            }
        }
        BinOp::Mod => {
            if left_number.is_int && right_number.is_int {
                if right_number.int == 0 {
                    return Err(EvalError::ZeroDivisionError(
                        "integer division or modulo by zero".to_owned(),
                    ));
                }
                let left = i128::from(left_number.int);
                let right = i128::from(right_number.int);
                let mut remainder = left % right;
                if remainder != 0 && (remainder < 0) != (right < 0) {
                    remainder += right;
                }
                integer_result(remainder)
            } else {
                if right_number.float == 0.0 {
                    return Err(EvalError::ZeroDivisionError("float modulo".to_owned()));
                }
                let mut remainder = left_number.float % right_number.float;
                if remainder != 0.0 && (remainder < 0.0) != (right_number.float < 0.0) {
                    remainder += right_number.float;
                }
                Ok(Value::Float(remainder))
            }
        }
        BinOp::Pow
        | BinOp::LShift
        | BinOp::RShift
        | BinOp::BitOr
        | BinOp::BitXor
        | BinOp::BitAnd => Err(EvalError::ValueError(format!(
            "Operator {} is not allowed",
            op.python_name()
        ))),
    }
}

fn repeat_sequence(left: &Value, right: &Value) -> Result<Option<Value>, EvalError> {
    if let Some(count) = as_integer(right) {
        return repeat_with_count(left, count);
    }
    if let Some(count) = as_integer(left) {
        return repeat_with_count(right, count);
    }
    Ok(None)
}

fn repeat_with_count(value: &Value, count: i64) -> Result<Option<Value>, EvalError> {
    if count > MAX_REPETITION_COUNT {
        return Err(EvalError::ValueError(
            "Repetition count exceeds safe size limit".to_owned(),
        ));
    }
    let repetitions = usize::try_from(count.max(0)).unwrap_or(0);
    match value {
        Value::Str(text) => Ok(Some(Value::Str(text.repeat(repetitions)))),
        Value::List(items) => {
            let mut out = Vec::with_capacity(items.len().saturating_mul(repetitions));
            for _ in 0..repetitions {
                out.extend(items.iter().cloned());
            }
            Ok(Some(Value::List(out)))
        }
        Value::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len().saturating_mul(repetitions));
            for _ in 0..repetitions {
                out.extend(items.iter().cloned());
            }
            Ok(Some(Value::Tuple(out)))
        }
        _ => Ok(None),
    }
}

fn bit_length(value: u128) -> u128 {
    u128::from(128 - value.leading_zeros())
}

fn power_values(base: &Value, exponent: &Value) -> Result<Value, EvalError> {
    if let Some(number) = as_number(exponent) {
        let magnitude = if number.is_int {
            (number.int as f64).abs()
        } else {
            number.float.abs()
        };
        if magnitude > MAX_POWER_ABS_EXPONENT {
            return Err(EvalError::ValueError(format!(
                "Power exponent exceeds safe limit ({})",
                MAX_POWER_ABS_EXPONENT as i64
            )));
        }
    }

    let (Some(base_number), Some(exponent_number)) = (as_number(base), as_number(exponent)) else {
        return Err(EvalError::TypeError(format!(
            "unsupported operand type(s) for ** or pow(): '{}' and '{}'",
            py_type_name(base),
            py_type_name(exponent)
        )));
    };

    if base_number.is_int && exponent_number.is_int && exponent_number.int > 0 {
        let absolute_base = base_number.int.unsigned_abs();
        if absolute_base > 1 {
            let estimated_bits = u128::from(exponent_number.int.unsigned_abs())
                * bit_length(u128::from(absolute_base));
            if estimated_bits > MAX_POWER_RESULT_BITS {
                return Err(EvalError::ValueError(
                    "Power operation exceeds safe size limit".to_owned(),
                ));
            }
        }
        let mut result: i64 = 1;
        for _ in 0..exponent_number.int {
            result = result.checked_mul(base_number.int).ok_or_else(|| {
                EvalError::ValueError("Power operation exceeds safe size limit".to_owned())
            })?;
        }
        return Ok(Value::Int(result));
    }

    if base_number.float == 0.0 && exponent_number.float < 0.0 {
        return Err(EvalError::ZeroDivisionError(
            "0.0 cannot be raised to a negative power".to_owned(),
        ));
    }
    let result = base_number.float.powf(exponent_number.float);
    if result.is_nan() {
        return Err(EvalError::ValueError("math domain error".to_owned()));
    }
    Ok(Value::Float(result))
}

fn shift_values(op: BinOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    let (Some(value), Some(count)) = (as_integer(left), as_integer(right)) else {
        return Err(EvalError::TypeError(format!(
            "unsupported operand type(s) for {}: '{}' and '{}'",
            op.symbol(),
            py_type_name(left),
            py_type_name(right)
        )));
    };
    if count < 0 {
        return Err(EvalError::ValueError("negative shift count".to_owned()));
    }
    if count > MAX_SHIFT_COUNT {
        return Err(EvalError::ValueError(
            "Shift operation exceeds safe size limit".to_owned(),
        ));
    }
    let shifted = match op {
        BinOp::LShift => {
            if count >= 128 {
                return Err(EvalError::ValueError(
                    "Shift operation exceeds safe size limit".to_owned(),
                ));
            }
            i128::from(value) << u32::try_from(count).unwrap_or(0)
        }
        BinOp::RShift => {
            if count >= 128 {
                if value < 0 { -1 } else { 0 }
            } else {
                i128::from(value) >> u32::try_from(count).unwrap_or(0)
            }
        }
        _ => {
            return Err(EvalError::ValueError(format!(
                "Operator {} is not allowed",
                op.python_name()
            )));
        }
    };
    integer_result(shifted)
}

fn bitwise_values(op: BinOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    let (Some(value), Some(other)) = (as_integer(left), as_integer(right)) else {
        return Err(EvalError::TypeError(format!(
            "unsupported operand type(s) for {}: '{}' and '{}'",
            op.symbol(),
            py_type_name(left),
            py_type_name(right)
        )));
    };
    Ok(Value::Int(match op {
        BinOp::BitOr => value | other,
        BinOp::BitXor => value ^ other,
        BinOp::BitAnd => value & other,
        _ => {
            return Err(EvalError::ValueError(format!(
                "Operator {} is not allowed",
                op.python_name()
            )));
        }
    }))
}

fn apply_unary(op: UnaryOp, operand: &Value) -> Result<Value, EvalError> {
    match op {
        UnaryOp::Not => Ok(Value::Bool(!py_truthy(operand))),
        UnaryOp::Neg | UnaryOp::Pos => {
            let Some(number) = as_number(operand) else {
                return Err(EvalError::TypeError(format!(
                    "bad operand type for unary {}: '{}'",
                    if op == UnaryOp::Neg { "-" } else { "+" },
                    py_type_name(operand)
                )));
            };
            if number.is_int {
                let value = if op == UnaryOp::Neg {
                    number.int.checked_neg().ok_or_else(|| {
                        EvalError::ValueError("integer negation exceeds safe size limit".to_owned())
                    })?
                } else {
                    number.int
                };
                Ok(Value::Int(value))
            } else if op == UnaryOp::Neg {
                Ok(Value::Float(-number.float))
            } else {
                Ok(Value::Float(number.float))
            }
        }
        UnaryOp::Invert => {
            let Some(value) = as_integer(operand) else {
                return Err(EvalError::TypeError(format!(
                    "bad operand type for unary ~: '{}'",
                    py_type_name(operand)
                )));
            };
            Ok(Value::Int(!value))
        }
    }
}

fn apply_comparison(op: CmpOp, left: &Value, right: &Value) -> Result<bool, EvalError> {
    use std::cmp::Ordering;
    match op {
        CmpOp::Eq => Ok(py_eq(left, right)),
        CmpOp::NotEq => Ok(!py_eq(left, right)),
        CmpOp::Lt => Ok(matches!(py_cmp(left, right)?, Some(Ordering::Less))),
        CmpOp::LtE => Ok(matches!(
            py_cmp(left, right)?,
            Some(Ordering::Less | Ordering::Equal)
        )),
        CmpOp::Gt => Ok(matches!(py_cmp(left, right)?, Some(Ordering::Greater))),
        CmpOp::GtE => Ok(matches!(
            py_cmp(left, right)?,
            Some(Ordering::Greater | Ordering::Equal)
        )),
        CmpOp::Is => Ok(py_identity(left, right)),
        CmpOp::IsNot => Ok(!py_identity(left, right)),
        CmpOp::In => py_contains(right, left),
        CmpOp::NotIn => py_contains(right, left).map(|contained| !contained),
    }
}

fn subscript_value(container: &Value, index: &Value) -> Result<Value, EvalError> {
    match container {
        Value::List(items) => {
            let position = as_integer(index).ok_or_else(|| {
                EvalError::TypeError(format!(
                    "list indices must be integers or slices, not {}",
                    py_type_name(index)
                ))
            })?;
            sequence_item(items, position, "list")
        }
        Value::Tuple(items) => {
            let position = as_integer(index).ok_or_else(|| {
                EvalError::TypeError(format!(
                    "tuple indices must be integers or slices, not {}",
                    py_type_name(index)
                ))
            })?;
            sequence_item(items, position, "tuple")
        }
        Value::Str(text) => {
            let position = as_integer(index).ok_or_else(|| {
                EvalError::TypeError(format!(
                    "string indices must be integers or slices, not {}",
                    py_type_name(index)
                ))
            })?;
            let chars: Vec<Value> = text.chars().map(|c| Value::Str(c.to_string())).collect();
            sequence_item(&chars, position, "string")
        }
        Value::Dict(dict) => dict
            .get(index)?
            .cloned()
            .ok_or_else(|| EvalError::KeyError(py_repr(index))),
        other => Err(EvalError::TypeError(format!(
            "'{}' object is not subscriptable",
            py_type_name(other)
        ))),
    }
}

fn sequence_item(items: &[Value], position: i64, kind: &str) -> Result<Value, EvalError> {
    let length = i64::try_from(items.len()).unwrap_or(i64::MAX);
    let index = if position < 0 {
        position.saturating_add(length)
    } else {
        position
    };
    let Ok(index) = usize::try_from(index) else {
        return Err(EvalError::IndexError(format!("{kind} index out of range")));
    };
    items
        .get(index)
        .cloned()
        .ok_or_else(|| EvalError::IndexError(format!("{kind} index out of range")))
}

fn attribute_value(value: &Value, attr: &str) -> Result<Value, EvalError> {
    let known = match value {
        Value::Dict(_) => matches!(attr, "get" | "keys" | "values" | "items"),
        Value::Str(_) => matches!(attr, "lower" | "upper" | "strip" | "split"),
        _ => false,
    };
    if known {
        return Ok(Value::BoundMethod(BoundMethod {
            receiver: Box::new(value.clone()),
            name: attr.to_owned(),
        }));
    }
    Err(EvalError::AttributeError(format!(
        "Object has no attribute '{attr}'"
    )))
}

fn arity_error(name: &str, given: usize, minimum: usize, maximum: usize) -> EvalError {
    let expected = if minimum == maximum {
        minimum.to_string()
    } else {
        format!("{minimum} to {maximum}")
    };
    EvalError::TypeError(format!(
        "{name}() takes {expected} positional arguments ({given} given)"
    ))
}

fn call_builtin(
    name: &str,
    arguments: &[Value],
    keywords: &[(String, Value)],
) -> Result<Value, EvalError> {
    if !keywords.is_empty() && name != "dict" {
        return Err(EvalError::TypeError(format!(
            "{name}() takes no keyword arguments"
        )));
    }
    match name {
        "len" => builtin_len(arguments),
        "int" => builtin_int(arguments),
        "float" => builtin_float(arguments),
        "str" => builtin_str(arguments),
        "bool" => builtin_bool(arguments),
        "list" => builtin_sequence(arguments, "list"),
        "tuple" => builtin_sequence(arguments, "tuple"),
        "set" => builtin_sequence(arguments, "set"),
        "dict" => builtin_dict(arguments, keywords),
        "min" => builtin_min_max("min", arguments),
        "max" => builtin_min_max("max", arguments),
        "sum" => builtin_sum(arguments),
        "abs" => builtin_abs(arguments),
        "round" => builtin_round(arguments),
        "all" => builtin_all_any("all", arguments),
        "any" => builtin_all_any("any", arguments),
        _ => Err(EvalError::ValueError(
            "Call to function/method is not allowed".to_owned(),
        )),
    }
}

fn builtin_len(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.len() != 1 {
        return Err(arity_error("len", arguments.len(), 1, 1));
    }
    py_len(&arguments[0])
        .map(|length| Value::Int(length as i64))
        .ok_or_else(|| {
            EvalError::TypeError(format!(
                "object of type '{}' has no len()",
                py_type_name(&arguments[0])
            ))
        })
}

fn builtin_int(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() {
        return Ok(Value::Int(0));
    }
    if arguments.len() > 2 {
        return Err(arity_error("int", arguments.len(), 0, 2));
    }
    if arguments.len() == 2 {
        let Value::Str(text) = &arguments[0] else {
            return Err(EvalError::TypeError(
                "int() can't convert non-string with explicit base".to_owned(),
            ));
        };
        let Some(base) = as_integer(&arguments[1]) else {
            return Err(EvalError::TypeError(format!(
                "'{}' object cannot be interpreted as an integer",
                py_type_name(&arguments[1])
            )));
        };
        return parse_int_with_base(text, base).map(Value::Int);
    }
    match &arguments[0] {
        Value::Int(value) => Ok(Value::Int(*value)),
        Value::Bool(value) => Ok(Value::Int(i64::from(*value))),
        Value::Float(value) => {
            if value.is_nan() || value.is_infinite() {
                return Err(EvalError::ValueError(
                    "cannot convert float to integer".to_owned(),
                ));
            }
            Ok(Value::Int(value.trunc() as i64))
        }
        Value::Str(text) => text.trim().parse::<i64>().map(Value::Int).map_err(|_| {
            EvalError::ValueError(format!("invalid literal for int() with base 10: '{text}'"))
        }),
        other => Err(EvalError::TypeError(format!(
            "int() argument must be a string or a number, not '{}'",
            py_type_name(other)
        ))),
    }
}

/// Python `int(text, base)` for base 0 or 2..=36 (R-019: no host parser).
fn parse_int_with_base(text: &str, base: i64) -> Result<i64, EvalError> {
    if base != 0 && !(2..=36).contains(&base) {
        return Err(EvalError::ValueError(
            "int() base must be >= 2 and <= 36, or 0".to_owned(),
        ));
    }
    let trimmed = text.trim();
    let (sign, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let mut digits: String = rest.chars().filter(|c| *c != '_').collect();
    let lower = digits.to_ascii_lowercase();
    let radix = if base == 0 {
        if lower.starts_with("0x") {
            digits = digits[2..].to_owned();
            16
        } else if lower.starts_with("0o") {
            digits = digits[2..].to_owned();
            8
        } else if lower.starts_with("0b") {
            digits = digits[2..].to_owned();
            2
        } else {
            if digits.len() > 1 && digits.starts_with('0') {
                return Err(invalid_int_literal(text, base));
            }
            10
        }
    } else {
        let prefixed = match base {
            16 => lower.starts_with("0x"),
            8 => lower.starts_with("0o"),
            2 => lower.starts_with("0b"),
            _ => false,
        };
        if prefixed {
            digits = digits[2..].to_owned();
        }
        base
    };
    if digits.is_empty() {
        return Err(invalid_int_literal(text, base));
    }
    let signed = format!("{sign}{digits}");
    // INFALLIBLE: `radix` is 2..=16 here (base 0 resolves to 2/8/10/16).
    let radix = u32::try_from(radix).unwrap_or(10);
    i64::from_str_radix(&signed, radix).map_err(|_| invalid_int_literal(text, base))
}

fn invalid_int_literal(text: &str, base: i64) -> EvalError {
    EvalError::ValueError(format!(
        "invalid literal for int() with base {base}: '{text}'"
    ))
}

fn builtin_float(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() {
        return Ok(Value::Float(0.0));
    }
    if arguments.len() != 1 {
        return Err(arity_error("float", arguments.len(), 0, 1));
    }
    match &arguments[0] {
        Value::Int(value) => Ok(Value::Float(*value as f64)),
        Value::Bool(value) => Ok(Value::Float(i64::from(*value) as f64)),
        Value::Float(value) => Ok(Value::Float(*value)),
        Value::Str(text) => text.trim().parse::<f64>().map(Value::Float).map_err(|_| {
            EvalError::ValueError(format!("could not convert string to float: '{text}'"))
        }),
        other => Err(EvalError::TypeError(format!(
            "float() argument must be a string or a number, not '{}'",
            py_type_name(other)
        ))),
    }
}

fn builtin_str(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() {
        return Ok(Value::Str(String::new()));
    }
    if arguments.len() != 1 {
        return Err(arity_error("str", arguments.len(), 0, 1));
    }
    Ok(Value::Str(py_str(&arguments[0])))
}

fn builtin_bool(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() {
        return Ok(Value::Bool(false));
    }
    if arguments.len() != 1 {
        return Err(arity_error("bool", arguments.len(), 0, 1));
    }
    Ok(Value::Bool(py_truthy(&arguments[0])))
}

fn builtin_sequence(arguments: &[Value], name: &str) -> Result<Value, EvalError> {
    if arguments.is_empty() {
        return Ok(match name {
            "list" => Value::List(Vec::new()),
            "tuple" => Value::Tuple(Vec::new()),
            _ => Value::Set(PySet::new()),
        });
    }
    if arguments.len() != 1 {
        return Err(arity_error(name, arguments.len(), 0, 1));
    }
    let items = iterable_values(&arguments[0])?;
    Ok(match name {
        "list" => Value::List(items),
        "tuple" => Value::Tuple(items),
        _ => {
            let mut set = PySet::new();
            for item in items {
                set.insert(item)?;
            }
            Value::Set(set)
        }
    })
}

fn builtin_dict(arguments: &[Value], keywords: &[(String, Value)]) -> Result<Value, EvalError> {
    if arguments.len() > 1 {
        return Err(arity_error("dict", arguments.len(), 0, 1));
    }
    let mut result = PyDict::new();
    if let Some(source) = arguments.first() {
        if let Value::Dict(dict) = source {
            for (key, value) in dict.items() {
                result.insert(key, value)?;
            }
        } else {
            for item in iterable_values(source)? {
                let Value::Tuple(pair) = item else {
                    return Err(EvalError::TypeError(
                        "cannot convert dictionary update sequence element to a key/value pair"
                            .to_owned(),
                    ));
                };
                if pair.len() != 2 {
                    return Err(EvalError::TypeError(
                        "cannot convert dictionary update sequence element to a key/value pair"
                            .to_owned(),
                    ));
                }
                result.insert(pair[0].clone(), pair[1].clone())?;
            }
        }
    }
    for (name, value) in keywords {
        result.insert(Value::Str(name.clone()), value.clone())?;
    }
    Ok(Value::Dict(result))
}

fn builtin_min_max(name: &str, arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() {
        return Err(arity_error(name, 0, 1, 1));
    }
    let items = if arguments.len() == 1 {
        iterable_values(&arguments[0])?
    } else {
        arguments.to_vec()
    };
    if items.is_empty() {
        return Err(EvalError::ValueError(format!(
            "{name}() arg is an empty sequence"
        )));
    }
    let mut best = items[0].clone();
    for item in &items[1..] {
        if let Some(ordering) = py_cmp(item, &best)? {
            let better = if name == "min" {
                ordering == std::cmp::Ordering::Less
            } else {
                ordering == std::cmp::Ordering::Greater
            };
            if better {
                best = item.clone();
            }
        }
    }
    Ok(best)
}

fn builtin_sum(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() || arguments.len() > 2 {
        return Err(arity_error("sum", arguments.len(), 1, 2));
    }
    let items = iterable_values(&arguments[0])?;
    let mut total = arguments.get(1).cloned().unwrap_or(Value::Int(0));
    // CPython rejects a string *start* up front; string items fail naturally in
    // `add_values` with the same `unsupported operand` message.
    if matches!(total, Value::Str(_)) {
        return Err(EvalError::TypeError(
            "sum() can't sum strings [use ''.join(seq) instead]".to_owned(),
        ));
    }
    for item in &items {
        total = add_values(&total, item)?;
    }
    Ok(total)
}

fn builtin_abs(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.len() != 1 {
        return Err(arity_error("abs", arguments.len(), 1, 1));
    }
    let Some(number) = as_number(&arguments[0]) else {
        return Err(EvalError::TypeError(format!(
            "bad operand type for abs(): '{}'",
            py_type_name(&arguments[0])
        )));
    };
    if number.is_int {
        Ok(Value::Int(number.int.saturating_abs()))
    } else {
        Ok(Value::Float(number.float.abs()))
    }
}

fn builtin_round(arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.is_empty() || arguments.len() > 2 {
        return Err(arity_error("round", arguments.len(), 1, 2));
    }
    let Some(number) = as_number(&arguments[0]) else {
        return Err(EvalError::TypeError(format!(
            "type {} doesn't define __round__ method",
            py_type_name(&arguments[0])
        )));
    };
    if arguments.len() == 1 || matches!(arguments.get(1), Some(Value::None)) {
        return if number.is_int {
            Ok(Value::Int(number.int))
        } else {
            Ok(Value::Int(number.float.round_ties_even() as i64))
        };
    }
    let Some(digits) = as_integer(&arguments[1]) else {
        return Err(EvalError::TypeError(
            "integer argument expected for round() ndigits".to_owned(),
        ));
    };
    if number.is_int {
        if digits >= 0 {
            Ok(Value::Int(number.int))
        } else {
            Ok(Value::Int(round_int_digits(number.int, digits)))
        }
    } else {
        let factor = 10f64.powi(i32::try_from(digits).unwrap_or(i32::MAX));
        Ok(Value::Float(
            (number.float * factor).round_ties_even() / factor,
        ))
    }
}

fn round_int_digits(value: i64, digits: i64) -> i64 {
    let shift = digits.saturating_neg();
    if shift > 18 {
        return 0;
    }
    let mut factor: i64 = 1;
    for _ in 0..shift {
        factor *= 10;
    }
    let quotient = value / factor;
    let remainder = value % factor;
    let double_remainder = 2 * remainder.abs();
    if double_remainder > factor || (double_remainder == factor && quotient % 2 != 0) {
        if value >= 0 {
            quotient + 1
        } else {
            quotient - 1
        }
    } else {
        quotient
    }
    .saturating_mul(factor)
}

fn builtin_all_any(name: &str, arguments: &[Value]) -> Result<Value, EvalError> {
    if arguments.len() != 1 {
        return Err(arity_error(name, arguments.len(), 1, 1));
    }
    let items = iterable_values(&arguments[0])?;
    if name == "all" {
        Ok(Value::Bool(items.iter().all(py_truthy)))
    } else {
        Ok(Value::Bool(items.iter().any(py_truthy)))
    }
}

fn call_method(
    receiver: &Value,
    name: &str,
    arguments: &[Value],
    keywords: &[(String, Value)],
) -> Result<Value, EvalError> {
    if !keywords.is_empty() {
        return Err(EvalError::TypeError(format!(
            "{name}() takes no keyword arguments"
        )));
    }
    match receiver {
        Value::Dict(dict) => match name {
            "get" => {
                if arguments.is_empty() || arguments.len() > 2 {
                    return Err(arity_error("get", arguments.len(), 1, 2));
                }
                if let Some(value) = dict.get(&arguments[0])? {
                    return Ok(value.clone());
                }
                Ok(arguments.get(1).cloned().unwrap_or(Value::None))
            }
            "keys" => {
                if !arguments.is_empty() {
                    return Err(arity_error("keys", arguments.len(), 0, 0));
                }
                Ok(Value::List(dict.keys()))
            }
            "values" => {
                if !arguments.is_empty() {
                    return Err(arity_error("values", arguments.len(), 0, 0));
                }
                Ok(Value::List(dict.values()))
            }
            "items" => {
                if !arguments.is_empty() {
                    return Err(arity_error("items", arguments.len(), 0, 0));
                }
                Ok(Value::List(
                    dict.items()
                        .into_iter()
                        .map(|(key, value)| Value::Tuple(vec![key, value]))
                        .collect(),
                ))
            }
            _ => Err(EvalError::ValueError(
                "Call to function/method is not allowed".to_owned(),
            )),
        },
        Value::Str(text) => match name {
            "lower" => {
                if !arguments.is_empty() {
                    return Err(arity_error("lower", arguments.len(), 0, 0));
                }
                Ok(Value::Str(text.to_lowercase()))
            }
            "upper" => {
                if !arguments.is_empty() {
                    return Err(arity_error("upper", arguments.len(), 0, 0));
                }
                Ok(Value::Str(text.to_uppercase()))
            }
            "strip" => {
                if arguments.len() > 1 {
                    return Err(arity_error("strip", arguments.len(), 0, 1));
                }
                match arguments.first() {
                    None | Some(Value::None) => Ok(Value::Str(text.trim().to_owned())),
                    Some(Value::Str(cutset)) => Ok(Value::Str(
                        text.trim_matches(|c: char| cutset.contains(c)).to_owned(),
                    )),
                    Some(_) => Err(EvalError::TypeError(
                        "strip arg must be None or str".to_owned(),
                    )),
                }
            }
            "split" => {
                if arguments.len() > 2 {
                    return Err(arity_error("split", arguments.len(), 0, 2));
                }
                split_string(text, arguments)
            }
            _ => Err(EvalError::ValueError(
                "Call to function/method is not allowed".to_owned(),
            )),
        },
        _ => Err(EvalError::ValueError(
            "Call to function/method is not allowed".to_owned(),
        )),
    }
}

fn split_string(text: &str, arguments: &[Value]) -> Result<Value, EvalError> {
    let max_split = match arguments.get(1) {
        Some(value) => as_integer(value)
            .ok_or_else(|| EvalError::TypeError("split() limit must be an integer".to_owned()))?,
        None => -1,
    };
    let parts: Vec<String> = match arguments.first() {
        None | Some(Value::None) => {
            if max_split < 0 {
                text.split_whitespace().map(str::to_owned).collect()
            } else {
                text.split_whitespace()
                    .take(usize::try_from(max_split).unwrap_or(0).saturating_add(1))
                    .map(str::to_owned)
                    .collect()
            }
        }
        Some(Value::Str(separator)) => {
            if separator.is_empty() {
                return Err(EvalError::ValueError("empty separator".to_owned()));
            }
            if max_split < 0 {
                text.split(separator.as_str()).map(str::to_owned).collect()
            } else {
                text.splitn(
                    usize::try_from(max_split).unwrap_or(0).saturating_add(1),
                    separator.as_str(),
                )
                .map(str::to_owned)
                .collect()
            }
        }
        Some(_) => {
            return Err(EvalError::TypeError(
                "split separator must be a string".to_owned(),
            ));
        }
    };
    Ok(Value::List(parts.into_iter().map(Value::Str).collect()))
}
