//! Pipeline middleware: ordered stages that pass, transform or reject a trigger.
//!
//! Trace: RT-16. Parity: `framework/pipeline/` (stage, runner, registry and the
//! built-in rate-limit/validation/cost-guard stages); reference
//! `go_hive/go-hive/internal/pipeline/` and `internal/playbook/`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use hive_ratelimit::call::CallLimitError;

/// Pipeline rejection, mirroring `PipelineRejectedError`.
#[derive(Debug, Error)]
#[error("Pipeline rejected by {stage_name}: {reason}")]
pub struct PipelineRejectedError {
    pub stage_name: String,
    pub reason: String,
}

/// What a stage decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Continue,
    Reject,
    Transform,
}

/// A stage's outcome.
#[derive(Clone, Debug, Default)]
pub struct PipelineResult {
    pub action: Option<Action>,
    pub input_data: Option<Map<String, Value>>,
    pub rejection_reason: Option<String>,
}

impl PipelineResult {
    pub fn action(&self) -> Action {
        self.action.unwrap_or(Action::Continue)
    }

    pub fn pass() -> Self {
        Self::default()
    }

    pub fn reject(reason: impl Into<String>) -> Self {
        Self {
            action: Some(Action::Reject),
            rejection_reason: Some(reason.into()),
            ..Self::default()
        }
    }

    pub fn transform(input: Map<String, Value>) -> Self {
        Self {
            action: Some(Action::Transform),
            input_data: Some(input),
            ..Self::default()
        }
    }
}

/// Request data carried through the pipeline.
#[derive(Clone, Debug, Default)]
pub struct PipelineContext {
    pub entry_point_id: String,
    pub input_data: Map<String, Value>,
    pub correlation_id: Option<String>,
    pub session_state: Option<Map<String, Value>>,
    pub metadata: Map<String, Value>,
}

/// One middleware stage.
#[async_trait]
pub trait PipelineStage: Send + Sync {
    /// Stage ordering key (ascending; ties keep registration order).
    fn order(&self) -> i64 {
        100
    }

    /// Observable stage name used in rejection/error reports.
    fn name(&self) -> &'static str {
        "PipelineStage"
    }

    /// Called once when the runtime starts.
    async fn initialize(&self) -> Result<(), PipelineError> {
        Ok(())
    }

    /// Process one request.
    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError>;

    /// Optional post-execution hook; the default passes through.
    async fn post_process(
        &self,
        _ctx: &PipelineContext,
        result: Value,
    ) -> Result<Value, PipelineError> {
        Ok(result)
    }
}

/// Pipeline failures other than a deliberate rejection.
#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    RateLimit(#[from] CallLimitError),
}

/// A pipeline run failure: a deliberate rejection or a stage error.
#[derive(Debug, Error)]
pub enum PipelineRunError {
    #[error(transparent)]
    Rejected(#[from] PipelineRejectedError),
    #[error("{stage}: {source}")]
    Stage {
        stage: &'static str,
        #[source]
        source: PipelineError,
    },
}

pub type StageFactory =
    Arc<dyn Fn(&Map<String, Value>) -> Result<Arc<dyn PipelineStage>, PipelineError> + Send + Sync>;

/// Wraps a stage whose own `order` is overridden by the config spec.
struct OrderedStage {
    inner: Arc<dyn PipelineStage>,
    order: i64,
}

#[async_trait]
impl PipelineStage for OrderedStage {
    fn order(&self) -> i64 {
        self.order
    }

    fn name(&self) -> &'static str {
        self.inner.name()
    }

    async fn initialize(&self) -> Result<(), PipelineError> {
        self.inner.initialize().await
    }

    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        self.inner.process(ctx).await
    }

    async fn post_process(
        &self,
        ctx: &PipelineContext,
        result: Value,
    ) -> Result<Value, PipelineError> {
        self.inner.post_process(ctx, result).await
    }
}

/// Explicit stage registry (ADR-006: no dynamic imports).
#[derive(Default, Clone)]
pub struct StageRegistry {
    factories: HashMap<String, StageFactory>,
}

impl StageRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, name: &str, factory: StageFactory) {
        self.factories.insert(name.to_string(), factory);
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.factories.keys().cloned().collect();
        names.sort();
        names
    }

    /// Build one stage from `{"type", "order", "config"}`.
    pub fn build_stage(&self, spec: &Value) -> Result<Arc<dyn PipelineStage>, PipelineError> {
        let kind = spec
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| PipelineError::Message("pipeline stage requires a type".into()))?;
        let factory = self.factories.get(kind).ok_or_else(|| {
            PipelineError::Message(format!(
                "Unknown pipeline stage type '{kind}'. Available: {}",
                if self.factories.is_empty() {
                    "(none)".to_string()
                } else {
                    self.names().join(", ")
                }
            ))
        })?;
        let config = spec
            .get("config")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let stage = factory(&config)?;
        match spec.get("order").and_then(Value::as_i64) {
            Some(order) if order != stage.order() => Ok(Arc::new(OrderedStage {
                inner: stage,
                order,
            })),
            _ => Ok(stage),
        }
    }

    /// Build a runner from a declarative stage list.
    pub fn build_pipeline(&self, specs: &[Value]) -> Result<PipelineRunner, PipelineError> {
        let mut stages = Vec::with_capacity(specs.len());
        for spec in specs {
            stages.push(self.build_stage(spec)?);
        }
        Ok(PipelineRunner::new(stages))
    }

    /// Registry with the stages this crate implements.
    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        registry.register(
            "input_validation",
            Arc::new(|config| {
                Ok(Arc::new(InputValidationStage::from_config(config)?) as Arc<dyn PipelineStage>)
            }),
        );
        registry.register(
            "cost_guard",
            Arc::new(|config| {
                Ok(Arc::new(CostGuardStage::from_config(config)?) as Arc<dyn PipelineStage>)
            }),
        );
        registry.register(
            "rate_limit",
            Arc::new(|config| {
                Ok(Arc::new(RateLimitStage::from_config(config)?) as Arc<dyn PipelineStage>)
            }),
        );
        registry
    }
}

/// Executes stages in `order`, then post-processes in order.
pub struct PipelineRunner {
    stages: Vec<Arc<dyn PipelineStage>>,
}

impl PipelineRunner {
    pub fn new(mut stages: Vec<Arc<dyn PipelineStage>>) -> Self {
        // Stable sort keeps registration order for equal `order` values.
        stages.sort_by_key(|stage| stage.order());
        Self { stages }
    }

    pub fn stages(&self) -> &[Arc<dyn PipelineStage>] {
        &self.stages
    }

    pub fn add_stage(&mut self, stage: Arc<dyn PipelineStage>) {
        self.stages.push(stage);
        self.stages.sort_by_key(|stage| stage.order());
    }

    pub async fn initialize_all(&self) -> Result<(), PipelineError> {
        for stage in &self.stages {
            stage.initialize().await?;
        }
        Ok(())
    }

    /// Run every stage; a rejection short-circuits with [`PipelineRejectedError`].
    pub async fn run(&self, mut ctx: PipelineContext) -> Result<PipelineContext, PipelineRunError> {
        for stage in &self.stages {
            match stage.process(&ctx).await {
                Ok(result) => match result.action() {
                    Action::Reject => {
                        return Err(PipelineRejectedError {
                            stage_name: stage.name().to_string(),
                            reason: result
                                .rejection_reason
                                .unwrap_or_else(|| "(no reason given)".into()),
                        }
                        .into());
                    }
                    Action::Transform => {
                        if let Some(input) = result.input_data {
                            ctx.input_data = input;
                        }
                    }
                    Action::Continue => {}
                },
                Err(error) => {
                    let stage_name = stage.name();
                    return Err(PipelineRunError::Stage {
                        stage: stage_name,
                        source: error,
                    });
                }
            }
        }
        Ok(ctx)
    }

    /// Run post-process hooks; a hook failure is logged and skipped.
    pub async fn run_post(&self, ctx: &PipelineContext, result: Value) -> Value {
        let mut current = result;
        for stage in &self.stages {
            match stage.post_process(ctx, current.clone()).await {
                Ok(value) => current = value,
                Err(error) => {
                    tracing::error!(
                        stage = stage.name(),
                        %error,
                        "pipeline post_process failed; keeping previous result"
                    );
                }
            }
        }
        current
    }
}

// ---------------------------------------------------------------------------
// Built-in request-level stages
// ---------------------------------------------------------------------------

/// Validate `input_data` against per-entry-point schemas
/// (`{entry_point_id: {key: type_name}}`), matching upstream.
pub struct InputValidationStage {
    pub order: i64,
    schemas: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

impl InputValidationStage {
    pub fn from_config(config: &Map<String, Value>) -> Result<Self, PipelineError> {
        let mut schemas = std::collections::BTreeMap::new();
        if let Some(object) = config.get("schemas").and_then(Value::as_object) {
            for (entry, schema) in object {
                let fields = schema.as_object().ok_or_else(|| {
                    PipelineError::Message(format!(
                        "input_validation schemas[{entry:?}] must be an object"
                    ))
                })?;
                let mut parsed = std::collections::BTreeMap::new();
                for (key, expected) in fields {
                    let name = expected.as_str().ok_or_else(|| {
                        PipelineError::Message(format!(
                            "input_validation schemas[{entry:?}][{key:?}] must be a type name"
                        ))
                    })?;
                    parsed.insert(key.clone(), name.to_string());
                }
                schemas.insert(entry.clone(), parsed);
            }
        }
        Ok(Self {
            order: config.get("order").and_then(Value::as_i64).unwrap_or(100),
            schemas,
        })
    }
}

fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.as_i64().is_some() || number.as_u64().is_some() {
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

fn matches_python_type(value: &Value, expected: &str) -> Result<bool, String> {
    Ok(match expected.trim().to_ascii_lowercase().as_str() {
        "str" | "string" => value.is_string(),
        // bool is an int subclass upstream; `isinstance(True, int)` is True.
        "int" | "integer" => value.is_i64() || value.is_u64() || value.is_boolean(),
        // `isinstance(1, float)` is False upstream; JSON 1.0 is an f64.
        "float" => value
            .as_number()
            .is_some_and(|number| number.is_f64() && !value.is_boolean()),
        "bool" | "boolean" => value.is_boolean(),
        "list" | "array" => value.is_array(),
        "dict" | "object" => value.is_object(),
        "none" | "nonetype" | "null" => value.is_null(),
        other => return Err(format!("unsupported input schema type: {other}")),
    })
}

#[async_trait]
impl PipelineStage for InputValidationStage {
    fn order(&self) -> i64 {
        self.order
    }

    fn name(&self) -> &'static str {
        "InputValidationStage"
    }

    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        let Some(schema) = self.schemas.get(&ctx.entry_point_id) else {
            return Ok(PipelineResult::pass());
        };
        if schema.is_empty() {
            return Ok(PipelineResult::pass());
        }
        for (key, expected) in schema {
            let Some(value) = ctx.input_data.get(key) else {
                return Ok(PipelineResult::reject(format!(
                    "Missing required input key: '{key}'"
                )));
            };
            let matches = matches_python_type(value, expected).map_err(PipelineError::Message)?;
            if !matches {
                return Ok(PipelineResult::reject(format!(
                    "Input key '{key}' has type {}, expected {expected}",
                    python_type_name(value)
                )));
            }
        }
        Ok(PipelineResult::pass())
    }
}

/// Reject requests whose `metadata.estimated_cost` exceeds the budget.
pub struct CostGuardStage {
    pub order: i64,
    pub max_cost_per_request: f64,
}

impl CostGuardStage {
    pub fn from_config(config: &Map<String, Value>) -> Result<Self, PipelineError> {
        Ok(Self {
            order: config.get("order").and_then(Value::as_i64).unwrap_or(300),
            max_cost_per_request: config
                .get("max_cost_per_request")
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
        })
    }
}

#[async_trait]
impl PipelineStage for CostGuardStage {
    fn order(&self) -> i64 {
        self.order
    }

    fn name(&self) -> &'static str {
        "CostGuardStage"
    }

    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        let Some(estimated) = ctx.metadata.get("estimated_cost") else {
            return Ok(PipelineResult::pass());
        };
        if estimated.is_null() {
            return Ok(PipelineResult::pass());
        }
        let estimated = match estimated {
            Value::Bool(flag) => f64::from(u8::from(*flag)),
            Value::Number(number) => number.as_f64().unwrap_or(0.0),
            other => {
                return Err(PipelineError::Message(format!(
                    "'>' not supported between instances of '{}' and 'float'",
                    python_type_name(other)
                )));
            }
        };
        if estimated > self.max_cost_per_request {
            return Ok(PipelineResult::reject(format!(
                "Estimated cost ${estimated:.4} exceeds budget ${:.4}",
                self.max_cost_per_request
            )));
        }
        Ok(PipelineResult::pass())
    }
}

/// Reject requests over `max_requests_per_minute`, keyed by
/// `<entry_point_id>:<session_id>` like upstream.
pub struct RateLimitStage {
    pub order: i64,
    pub max_requests_per_minute: usize,
    hits: std::sync::Mutex<std::collections::HashMap<String, Vec<std::time::Instant>>>,
}

impl RateLimitStage {
    pub fn from_config(config: &Map<String, Value>) -> Result<Self, PipelineError> {
        Ok(Self {
            order: config.get("order").and_then(Value::as_i64).unwrap_or(200),
            max_requests_per_minute: config
                .get("max_requests_per_minute")
                .and_then(Value::as_u64)
                .map(|value| value as usize)
                .unwrap_or(60),
            hits: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }
}

#[async_trait]
impl PipelineStage for RateLimitStage {
    fn order(&self) -> i64 {
        self.order
    }

    fn name(&self) -> &'static str {
        "RateLimitStage"
    }

    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        let session_id = ctx
            .session_state
            .as_ref()
            .and_then(|state| state.get("session_id"))
            .map(python_str)
            .unwrap_or_else(|| "default".to_string());
        let key = format!("{}:{session_id}", ctx.entry_point_id);
        let now = std::time::Instant::now();
        let mut hits = self
            .hits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let bucket = hits.entry(key).or_default();
        bucket.retain(|at| now.duration_since(*at) < std::time::Duration::from_secs(60));
        if bucket.len() >= self.max_requests_per_minute {
            return Ok(PipelineResult::reject(format!(
                "Rate limit exceeded: {} req/min for session '{session_id}'",
                self.max_requests_per_minute
            )));
        }
        bucket.push(now);
        Ok(PipelineResult::pass())
    }
}

fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct FixedStage {
        order: i64,
        result: PipelineResult,
    }

    #[async_trait]
    impl PipelineStage for FixedStage {
        fn order(&self) -> i64 {
            self.order
        }

        fn name(&self) -> &'static str {
            "FixedStage"
        }

        async fn process(&self, _ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
            Ok(self.result.clone())
        }
    }

    fn ctx() -> PipelineContext {
        PipelineContext {
            entry_point_id: "start".into(),
            input_data: json!({"message": "hi"}).as_object().unwrap().clone(),
            ..PipelineContext::default()
        }
    }

    #[tokio::test]
    async fn runs_in_order_and_transforms() {
        let stages: Vec<Arc<dyn PipelineStage>> = vec![
            Arc::new(FixedStage {
                order: 20,
                result: PipelineResult::transform(
                    json!({"message": "rewritten"}).as_object().unwrap().clone(),
                ),
            }),
            Arc::new(FixedStage {
                order: 10,
                result: PipelineResult::pass(),
            }),
        ];
        let runner = PipelineRunner::new(stages);
        let order: Vec<i64> = runner.stages().iter().map(|stage| stage.order()).collect();
        assert_eq!(order, vec![10, 20]);
        let out = runner.run(ctx()).await.unwrap();
        assert_eq!(out.input_data["message"], "rewritten");
    }

    #[tokio::test]
    async fn rejection_short_circuits_with_stage_and_reason() {
        let stages: Vec<Arc<dyn PipelineStage>> = vec![
            Arc::new(FixedStage {
                order: 10,
                result: PipelineResult::reject("nope"),
            }),
            Arc::new(FixedStage {
                order: 20,
                result: PipelineResult::transform(
                    json!({"message": "unreachable"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            }),
        ];
        let runner = PipelineRunner::new(stages);
        let error = runner.run(ctx()).await.unwrap_err();
        let PipelineRunError::Rejected(rejection) = error else {
            panic!("expected a rejection");
        };
        assert_eq!(rejection.stage_name, "FixedStage");
        assert_eq!(rejection.reason, "nope");
        assert_eq!(
            rejection.to_string(),
            "Pipeline rejected by FixedStage: nope"
        );
    }

    fn schema_config(schemas: serde_json::Value) -> Map<String, Value> {
        json!({"schemas": schemas}).as_object().unwrap().clone()
    }

    #[tokio::test]
    async fn input_validation_uses_per_entry_point_schemas() {
        let config = schema_config(json!({
            "start": {"message": "str", "count": "int"},
            "other": {"flag": "bool"}
        }));
        let stage = InputValidationStage::from_config(&config).unwrap();
        let mut request = ctx();
        request.input_data.insert("count".into(), json!(2));
        assert_eq!(
            stage.process(&request).await.unwrap().action(),
            Action::Continue
        );

        let missing = PipelineContext {
            entry_point_id: "start".into(),
            input_data: json!({"message": "hi"}).as_object().unwrap().clone(),
            ..PipelineContext::default()
        };
        let result = stage.process(&missing).await.unwrap();
        assert_eq!(result.action(), Action::Reject);
        assert_eq!(
            result.rejection_reason.as_deref(),
            Some("Missing required input key: 'count'")
        );

        let mut wrong = ctx();
        wrong.input_data.insert("count".into(), json!("two"));
        let result = stage.process(&wrong).await.unwrap();
        assert_eq!(result.action(), Action::Reject);
        assert_eq!(
            result.rejection_reason.as_deref(),
            Some("Input key 'count' has type str, expected int")
        );

        // No schema for this entry point: pass.
        let unknown = PipelineContext {
            entry_point_id: "unknown".into(),
            ..PipelineContext::default()
        };
        assert_eq!(
            stage.process(&unknown).await.unwrap().action(),
            Action::Continue
        );
    }

    #[tokio::test]
    async fn input_validation_rejects_int_for_float_and_unknown_type() {
        let config = schema_config(json!({"start": {"weight": "float"}}));
        let stage = InputValidationStage::from_config(&config).unwrap();
        let mut request = ctx();
        request.input_data.insert("weight".into(), json!(1));
        assert_eq!(
            stage.process(&request).await.unwrap().action(),
            Action::Reject
        );
        request.input_data.insert("weight".into(), json!(1.0));
        assert_eq!(
            stage.process(&request).await.unwrap().action(),
            Action::Continue
        );

        let config = schema_config(json!({"start": {"x": "widget"}}));
        let stage = InputValidationStage::from_config(&config).unwrap();
        let mut request = ctx();
        request.input_data.insert("x".into(), json!(1));
        assert!(stage.process(&request).await.is_err());
    }

    #[test]
    fn malformed_input_schemas_are_rejected_at_construction() {
        for schemas in [
            json!({"start": "not-a-schema-object"}),
            json!({"start": {"value": 5}}),
        ] {
            let config = schema_config(schemas);
            assert!(
                InputValidationStage::from_config(&config).is_err(),
                "malformed schema must error"
            );
        }
        let config = schema_config(json!({"start": {"value": " float "}}));
        assert!(InputValidationStage::from_config(&config).is_ok());
    }

    #[tokio::test]
    async fn cost_guard_uses_upstream_budget_and_text() {
        let stage = CostGuardStage::from_config(&Map::new()).unwrap();
        let mut request = ctx();
        request
            .metadata
            .insert("estimated_cost".into(), json!(0.75));
        assert_eq!(
            stage.process(&request).await.unwrap().action(),
            Action::Continue,
            "0.75 is under the default $1 budget"
        );
        request.metadata.insert("estimated_cost".into(), json!(1.5));
        let result = stage.process(&request).await.unwrap();
        assert_eq!(result.action(), Action::Reject);
        assert_eq!(
            result.rejection_reason.as_deref(),
            Some("Estimated cost $1.5000 exceeds budget $1.0000")
        );

        request
            .metadata
            .insert("estimated_cost".into(), json!("expensive"));
        let error = match stage.process(&request).await {
            Ok(_) => panic!("non-numeric cost must error"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("not supported"));
    }

    #[tokio::test]
    async fn rate_limit_keys_by_entry_point_and_session() {
        let config = json!({"max_requests_per_minute": 1})
            .as_object()
            .unwrap()
            .clone();
        let stage = RateLimitStage::from_config(&config).unwrap();
        assert_eq!(
            stage.process(&ctx()).await.unwrap().action(),
            Action::Continue
        );
        let result = stage.process(&ctx()).await.unwrap();
        assert_eq!(result.action(), Action::Reject);
        assert_eq!(
            result.rejection_reason.as_deref(),
            Some("Rate limit exceeded: 1 req/min for session 'default'")
        );

        // A different entry point has its own bucket.
        let mut other = ctx();
        other.entry_point_id = "other".into();
        assert_eq!(
            stage.process(&other).await.unwrap().action(),
            Action::Continue
        );
    }

    #[tokio::test]
    async fn rate_limit_zero_rejects_every_request() {
        let config = json!({"max_requests_per_minute": 0})
            .as_object()
            .unwrap()
            .clone();
        let stage = RateLimitStage::from_config(&config).unwrap();
        assert_eq!(
            stage.process(&ctx()).await.unwrap().action(),
            Action::Reject
        );
    }

    struct FailingStage;

    #[async_trait]
    impl PipelineStage for FailingStage {
        fn name(&self) -> &'static str {
            "FailingStage"
        }

        async fn process(&self, _ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
            Err(PipelineError::Message("boom".into()))
        }
    }

    #[tokio::test]
    async fn stage_errors_are_not_disguised_as_rejections() {
        let runner = PipelineRunner::new(vec![Arc::new(FailingStage)]);
        let error = runner.run(ctx()).await.unwrap_err();
        let PipelineRunError::Stage { stage, source } = error else {
            panic!("expected a stage error");
        };
        assert_eq!(stage, "FailingStage");
        assert_eq!(source.to_string(), "boom");
    }

    #[test]
    fn registry_is_explicit_and_reports_available_names() {
        let registry = StageRegistry::with_builtins();
        assert_eq!(
            registry.names(),
            vec!["cost_guard", "input_validation", "rate_limit"]
        );
        let error = match registry.build_stage(&json!({"type": "nope"})) {
            Ok(_) => panic!("unknown stage type must fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("cost_guard"));
    }

    #[test]
    fn build_pipeline_from_config_sorts_stages() {
        let registry = StageRegistry::with_builtins();
        let runner = registry
            .build_pipeline(&[
                json!({"type": "cost_guard", "order": 50}),
                json!({"type": "input_validation", "order": 250}),
            ])
            .unwrap();
        let order: Vec<i64> = runner.stages().iter().map(|stage| stage.order()).collect();
        assert_eq!(order, vec![50, 250]);
    }
}
