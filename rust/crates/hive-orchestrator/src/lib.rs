#![forbid(unsafe_code)]
//! Orchestrator primitives: shared data buffer, output validation, sandboxed
//! expression evaluation and execution-result aggregation.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/node.py` (`DataBuffer`),
//! `framework/orchestrator/validator.py` (`OutputValidator`),
//! `framework/orchestrator/safe_eval.py` (`safe_eval`) and
//! `framework/orchestrator/orchestrator.py` (`ExecutionResult`).
//! Go reference: the prior `internal/orchestrator` port preserved in the
//! session backup (`untracked_*_repo_internal_orchestrator_{buffer,validator,safe_eval}.go`)
//! plus `go_hive/go-hive/internal/pipeline/stage_input_validation.go`
//! (structure and parity oracle only; Python remains the semantic source).
//! Contracts: `EdgeSpec.condition_expr` evaluation, `DataBuffer` read/write
//! permissions and hallucination screening, `ExecutionResult` quality metrics.
//!
//! Deliberate deviations, all documented at the call site:
//! * [`safe_eval`] is a purpose-built recursive-descent evaluator over an
//!   allow-list; it never calls Python `eval` or a general interpreter
//!   (ADR-006, R-019).
//! * Expression length, nesting depth and evaluation steps are bounded so an
//!   untrusted edge condition cannot exhaust the process (R-013/R-030); the
//!   deliberate numeric/resource limits are accepted in ADR-015.
//! * Logging performed by upstream validators is not part of the observable
//!   boundary (ADR-003) and is omitted.

pub mod buffer;
pub mod result;
pub mod safe_eval;
pub mod validator;

mod code;

pub use buffer::{DataBuffer, DataBufferError};
pub use result::{
    ExecutionQuality, ExecutionResult, RunAggregate, aggregate_execution, assemble_terminal_output,
};
pub use safe_eval::{
    DEFAULT_TIMEOUT_MS, EvalError, EvalOptions, PyDict, PySet, Value, safe_eval,
    safe_eval_with_options,
};
pub use validator::{OutputValidator, ValidationResult};
