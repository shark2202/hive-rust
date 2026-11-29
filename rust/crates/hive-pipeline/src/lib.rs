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

use hive_ratelimit::call::{CallLimitError, CallLimitSpec, CallLimiter, CallLimiterOptions};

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

pub type StageFactory =
    Arc<dyn Fn(&Map<String, Value>) -> Result<Arc<dyn PipelineStage>, PipelineError> + Send + Sync>;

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
        factory(&config)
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
    pub async fn run(
        &self,
        mut ctx: PipelineContext,
    ) -> Result<PipelineContext, PipelineRejectedError> {
        for (index, stage) in self.stages.iter().enumerate() {
            match stage.process(&ctx).await {
                Ok(result) => match result.action() {
                    Action::Reject => {
                        return Err(PipelineRejectedError {
                            stage_name: stage_name(index),
                            reason: result
                                .rejection_reason
                                .unwrap_or_else(|| "(no reason given)".into()),
                        });
                    }
                    Action::Transform => {
                        if let Some(input) = result.input_data {
                            ctx.input_data = input;
                        }
                    }
                    Action::Continue => {}
                },
                Err(error) => {
                    return Err(PipelineRejectedError {
                        stage_name: stage_name(index),
                        reason: error.to_string(),
                    });
                }
            }
        }
        Ok(ctx)
    }

    /// Run post-process hooks; a hook failure is logged and skipped.
    pub async fn run_post(&self, ctx: &PipelineContext, result: Value) -> Value {
        let mut current = result;
        for (index, stage) in self.stages.iter().enumerate() {
            match stage.post_process(ctx, current.clone()).await {
                Ok(value) => current = value,
                Err(error) => {
                    tracing::error!(
                        stage = %stage_name(index),
                        %error,
                        "pipeline post_process failed; keeping previous result"
                    );
                }
            }
        }
        current
    }
}

fn stage_name(index: usize) -> String {
    // Trait objects carry no type name; the index is stable and observable.
    format!("stage[{index}]")
}

// ---------------------------------------------------------------------------
// Built-in request-level stages
// ---------------------------------------------------------------------------

/// Reject requests missing required fields or exceeding a byte budget.
pub struct InputValidationStage {
    pub order: i64,
    pub required_fields: Vec<String>,
    pub max_input_bytes: usize,
}

impl InputValidationStage {
    pub fn from_config(config: &Map<String, Value>) -> Result<Self, PipelineError> {
        let required_fields = config
            .get("required_fields")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let max_input_bytes = config
            .get("max_input_bytes")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(1_000_000);
        Ok(Self {
            order: config.get("order").and_then(Value::as_i64).unwrap_or(100),
            required_fields,
            max_input_bytes,
        })
    }
}

#[async_trait]
impl PipelineStage for InputValidationStage {
    fn order(&self) -> i64 {
        self.order
    }

    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        for field in &self.required_fields {
            if !ctx.input_data.contains_key(field) {
                return Ok(PipelineResult::reject(format!(
                    "missing required field: {field}"
                )));
            }
        }
        let size = serde_json::to_vec(&ctx.input_data)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        if size > self.max_input_bytes {
            return Ok(PipelineResult::reject(format!(
                "input exceeds {0} bytes",
                self.max_input_bytes
            )));
        }
        Ok(PipelineResult::pass())
    }
}

/// Reject requests whose estimated cost exceeds the configured cap.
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
                .unwrap_or(0.50),
        })
    }
}

#[async_trait]
impl PipelineStage for CostGuardStage {
    fn order(&self) -> i64 {
        self.order
    }

    async fn process(&self, ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        let estimated = ctx
            .metadata
            .get("estimated_cost")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if estimated > self.max_cost_per_request {
            return Ok(PipelineResult::reject(format!(
                "estimated cost {estimated:.4} exceeds cap {:.4}",
                self.max_cost_per_request
            )));
        }
        Ok(PipelineResult::pass())
    }
}

/// Acquire a per-request slot from the call limiter.
pub struct RateLimitStage {
    pub order: i64,
    pub key: String,
    limiter: Option<CallLimiter>,
}

impl RateLimitStage {
    pub fn from_config(config: &Map<String, Value>) -> Result<Self, PipelineError> {
        let per_minute = config
            .get("max_requests_per_minute")
            .and_then(Value::as_u64)
            .map(|value| value as u32);
        let key = "llm".to_string();
        let limiter = per_minute.filter(|limit| *limit > 0).and_then(|limit| {
            CallLimiter::new(
                vec![CallLimitSpec {
                    key: key.clone(),
                    per_minute: limit,
                    min_interval: std::time::Duration::ZERO,
                }],
                CallLimiterOptions::default(),
            )
        });
        Ok(Self {
            order: config.get("order").and_then(Value::as_i64).unwrap_or(200),
            key,
            limiter,
        })
    }
}

#[async_trait]
impl PipelineStage for RateLimitStage {
    fn order(&self) -> i64 {
        self.order
    }

    async fn process(&self, _ctx: &PipelineContext) -> Result<PipelineResult, PipelineError> {
        if let Some(limiter) = &self.limiter {
            limiter
                .acquire(&self.key)
                .map_err(PipelineError::RateLimit)?;
        }
        Ok(PipelineResult::pass())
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
        assert_eq!(error.stage_name, "stage[0]");
        assert_eq!(error.reason, "nope");
        assert_eq!(error.to_string(), "Pipeline rejected by stage[0]: nope");
    }

    #[tokio::test]
    async fn input_validation_rejects_missing_and_too_large() {
        let config = json!({"required_fields": ["message"], "max_input_bytes": 100})
            .as_object()
            .unwrap()
            .clone();
        let stage = InputValidationStage::from_config(&config).unwrap();
        assert_eq!(
            stage.process(&ctx()).await.unwrap().action(),
            Action::Continue
        );
        let missing = PipelineContext {
            entry_point_id: "start".into(),
            ..PipelineContext::default()
        };
        assert_eq!(
            stage.process(&missing).await.unwrap().action(),
            Action::Reject
        );
        let mut large = ctx();
        large
            .input_data
            .insert("blob".into(), json!("x".repeat(100)));
        assert_eq!(
            stage.process(&large).await.unwrap().action(),
            Action::Reject
        );
    }

    #[tokio::test]
    async fn cost_guard_reads_metadata() {
        let config = json!({"max_cost_per_request": 0.5})
            .as_object()
            .unwrap()
            .clone();
        let stage = CostGuardStage::from_config(&config).unwrap();
        let mut request = ctx();
        request
            .metadata
            .insert("estimated_cost".into(), json!(0.25));
        assert_eq!(
            stage.process(&request).await.unwrap().action(),
            Action::Continue
        );
        request
            .metadata
            .insert("estimated_cost".into(), json!(0.75));
        assert_eq!(
            stage.process(&request).await.unwrap().action(),
            Action::Reject
        );
    }

    #[tokio::test]
    async fn rate_limit_rejects_over_budget() {
        let config = json!({"max_requests_per_minute": 1})
            .as_object()
            .unwrap()
            .clone();
        let stage = RateLimitStage::from_config(&config).unwrap();
        assert_eq!(
            stage.process(&ctx()).await.unwrap().action(),
            Action::Continue
        );
        assert!(stage.process(&ctx()).await.is_err());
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
                json!({"type": "cost_guard", "order": 300}),
                json!({"type": "input_validation", "order": 100}),
            ])
            .unwrap();
        let order: Vec<i64> = runner.stages().iter().map(|stage| stage.order()).collect();
        assert_eq!(order, vec![100, 300]);
    }
}
