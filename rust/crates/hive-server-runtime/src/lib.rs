//! Local live-session runtime for `hive serve`.
//!
//! Trace: SRV-03/SRV-08 (session creation + chat), RT-05 (AgentLoop), RT-03
//! (LLM transport). Upstream: `framework/server/session_manager.py`
//! (`create_session`) and `routes_execution.py::deliver_to_queen`.
//!
//! This is the first real runtime wiring: sessions are created on disk with
//! the authoritative state schema, and chat runs one [`AgentLoop`] turn with
//! the configured provider. Colony orchestration, tool execution and the
//! event-stream emitter remain seams (documented, never faked).

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Local;
use hive_agentloop::{
    AgentContext, AgentLoop, AgentSpec, EventBusEmitter, HiveSessionStore, LoopConfig, ToolExecutor,
};
use hive_eventbus::{
    EventBus, EventBusConfig, EventType, SessionSnapshot, SubscriptionFilters, handler,
};
use hive_home::Home;
use hive_llm::{LlmError, LlmProvider, LlmResponse, StreamEvent};
use hive_llm_transport::transport::{Transport, TransportConfig};
use hive_llm_transport::types::CompletionRequest as WireRequest;
use hive_server::{
    ApiError, EventSubscription, LiveSessionSummary, SessionEventSource, SessionQuery,
};
use hive_server_queens::state::{LiveQueenSession, QueenSessionRuntime};
use hive_server_sessions::state::{CreateSessionRequest, LiveSession, SessionRuntime};
use hive_session::SessionStore;

/// The local runtime.
pub struct LocalSessionRuntime {
    home: Home,
    sessions: Mutex<HashMap<String, LiveSession>>,
    provider: Option<Arc<dyn LlmProvider>>,
    bus: Arc<EventBus>,
    events: tokio::sync::broadcast::Sender<hive_eventbus::AgentEvent>,
}

impl LocalSessionRuntime {
    /// Build from `HIVE_HOME`, using the configured provider and key.
    pub fn new(home: Home) -> Self {
        let provider = resolve_provider(&home);
        Self::build(home, provider)
    }

    fn build(home: Home, provider: Option<Arc<dyn LlmProvider>>) -> Self {
        let bus = Arc::new(EventBus::new(EventBusConfig::default()));
        let (events, _) = tokio::sync::broadcast::channel(512);
        let sender = events.clone();
        bus.subscribe(
            EventType::ALL.iter().copied(),
            handler(move |event| {
                let sender = sender.clone();
                async move {
                    let _ = sender.send(event);
                }
            }),
            SubscriptionFilters::default(),
        );
        Self {
            home,
            sessions: Mutex::new(HashMap::new()),
            provider,
            bus,
            events,
        }
    }

    /// Inject a provider (tests, or a host with its own credential resolution).
    pub fn with_provider(home: Home, provider: Arc<dyn LlmProvider>) -> Self {
        Self::build(home, Some(provider))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LiveSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn session_store(&self, queen_name: &str) -> SessionStore {
        SessionStore::new(self.home.queen_sessions_dir(queen_name))
    }
}

/// Resolve `provider/model`, an API key and base from configuration/env.
fn resolve_provider(home: &Home) -> Option<Arc<dyn LlmProvider>> {
    let model = hive_conf::preferred_model(home);
    let section = hive_conf::llm_section(home).unwrap_or_default();
    let config = hive_loader::provider::LlmConfig::from_section(&section);
    let tokens = hive_loader::provider::SubscriptionTokens {
        claude_code: None,
        codex: None,
        kimi_code: None,
        antigravity: None,
    };
    let key = hive_loader::provider::resolve_api_key(
        &config,
        &hive_loader::provider::ProcessEnv,
        None,
        &tokens,
    )?
    .key;
    if key.is_empty() {
        return None;
    }
    let max_tokens = u32::try_from(hive_conf::max_tokens(home)).unwrap_or(8192);
    let aux = u32::try_from(hive_conf::aux_max_tokens(home)).unwrap_or(8192);
    let wire = TransportConfig {
        model: model.clone(),
        api_key: key,
        api_base: hive_conf::api_base(home),
        default_max_tokens: max_tokens,
        default_aux_max_tokens: aux,
        pricing: hive_llm_transport::PricingTable::from_hive_catalog(),
        ..TransportConfig::default()
    };
    let transport = Transport::new(wire).ok()?;
    Some(Arc::new(TransportProvider { transport, model }))
}

struct TransportProvider {
    transport: Transport,
    model: String,
}

#[async_trait]
impl LlmProvider for TransportProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn complete(&self, _request: hive_llm::CompletionRequest) -> Result<LlmResponse, LlmError> {
        // The agent loop streams; a synchronous completion has no runtime
        // context here. Answer explicitly rather than blocking or faking.
        Err(LlmError::provider(
            "synchronous complete is not available in the server runtime",
        ))
    }

    async fn stream(
        &self,
        request: hive_llm::CompletionRequest,
    ) -> Result<Vec<StreamEvent>, LlmError> {
        let wire = WireRequest::from_llm(&request);
        // `Transport::stream` takes a non-Send callback, so this adapter uses
        // the non-streaming completion and expands it to the same synthetic
        // event sequence. Streaming adapters land with the SSE runtime.
        let completion = self
            .transport
            .complete(&wire)
            .await
            .map_err(|error| LlmError::provider(error.to_string()))?;
        Ok(completion.to_llm_response().into_stream_events())
    }
}

fn api_error(status: axum::http::StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::new(status, message)
}

/// Executes tools through the session's `hive_tools` registry (builtins plus
/// tracker tools bridged from the colony binding, GAP-02).
struct RegistryExecutor {
    registry: Arc<hive_tools::registry::ToolRegistry>,
}

#[async_trait]
impl ToolExecutor for RegistryExecutor {
    async fn execute(
        &self,
        tool_use_id: &str,
        tool_name: &str,
        tool_input: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<hive_llm::ToolResult, hive_agentloop::AgentLoopError> {
        let tool_use = hive_tools::tool::ToolUse::new(tool_use_id, tool_name, tool_input.clone());
        let result = self.registry.execute(&tool_use).await;
        let image_content = result.image_content.map(|images| {
            images
                .into_iter()
                .filter_map(|image| image.as_object().cloned())
                .collect()
        });
        Ok(hive_llm::ToolResult {
            tool_use_id: result.tool_use_id,
            content: result.content,
            is_error: result.is_error,
            image_content,
            is_skill_content: false,
            spillover_path: None,
        })
    }
}

/// Build the per-session tool registry: builtins rooted at the session dir and,
/// when the session belongs to a colony, the tracker tools for that binding.
fn session_tool_registry(
    home: &hive_home::Home,
    session_dir: &std::path::Path,
    colony_id: Option<&str>,
) -> Arc<hive_tools::registry::ToolRegistry> {
    let mut registry = hive_tools::registry::ToolRegistry::new();
    let toolbox = Arc::new(hive_tools::builtin::BuiltinToolbox::new(
        session_dir.to_string_lossy().to_string(),
    ));
    hive_tools::builtin::register_builtin_tools(&mut registry, toolbox, "builtin");
    if let Some(colony_id) = colony_id.filter(|id| !id.is_empty())
        && let Ok(Some(binding)) =
            hive_tracker::binding::binding_from_colony_id(&home.colonies_dir(), colony_id)
    {
        let mut tracker =
            hive_tracker::tools::Registry::new(hive_tracker::tools::static_resolver(Some(binding)));
        if hive_tracker::tools::register_tracker_tools(&mut tracker, "queen").is_ok() {
            hive_tracker::agent_bridge::register_into(&mut registry, Arc::new(tracker));
        }
    }
    Arc::new(registry)
}

#[async_trait]
impl SessionRuntime for LocalSessionRuntime {
    fn list(&self) -> Vec<LiveSession> {
        let mut sessions: Vec<LiveSession> = self.lock().values().cloned().collect();
        sessions.sort_by(|a, b| b.loaded_at.total_cmp(&a.loaded_at));
        sessions
    }

    fn get(&self, session_id: &str) -> Option<LiveSession> {
        self.lock().get(session_id).cloned()
    }

    fn stop(&self, session_id: &str) -> bool {
        self.lock().remove(session_id).is_some()
    }

    fn snapshot(&self, session_id: &str) -> Option<SessionSnapshot> {
        self.lock().get(session_id)?;
        Some(self.bus.compute_session_snapshot())
    }

    async fn create(&self, request: CreateSessionRequest) -> Result<LiveSession, ApiError> {
        let queen_name = request
            .queen_name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "default".to_string());
        let store = self.session_store(&queen_name);
        let now = Local::now();
        let phase = request
            .initial_phase
            .clone()
            .unwrap_or_else(|| "independent".to_string());
        let (state, dir) = store
            .create(
                request
                    .initial_prompt
                    .as_deref()
                    .filter(|prompt| !prompt.is_empty())
                    .unwrap_or("chat"),
                now,
            )
            .map_err(|error| {
                api_error(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    error.to_string(),
                )
            })?;
        // Parity: upstream writes `{session}/meta.json` at creation; cold
        // listings read `created_at` from it (otherwise they fall back to the
        // directory mtime and disagree with Python).
        let meta_path = dir.join("meta.json");
        if !meta_path.exists() {
            let created_at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs_f64())
                .unwrap_or_default();
            let meta = serde_json::json!({
                "queen_id": queen_name,
                "created_at": created_at,
                "phase": phase,
            });
            let text = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".to_string());
            let _ = hive_foundation::atomicfs::write_file(&meta_path, text.as_bytes(), None);
        }
        let id = request
            .session_id
            .filter(|id| !id.is_empty())
            .unwrap_or(state.session_id.clone());
        let live = LiveSession {
            id,
            colony_id: request.colony_id,
            queen_phase: request.initial_phase,
            queen_id: Some(queen_name.clone()),
            queen_name: Some(queen_name),
            queen_resume_from: request.queen_resume_from,
            queen_dir: Some(dir),
            loaded_at: hive_foundation::clock::epoch_seconds(),
            ..LiveSession::default()
        };
        self.lock().insert(live.id.clone(), live.clone());
        Ok(live)
    }

    async fn chat(
        &self,
        session_id: &str,
        message: &str,
        _images: &[serde_json::Value],
    ) -> Result<String, ApiError> {
        let live = self
            .lock()
            .get(session_id)
            .cloned()
            .ok_or_else(|| api_error(axum::http::StatusCode::NOT_FOUND, "session not found"))?;
        let Some(provider) = &self.provider else {
            return Err(api_error(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "No LLM configured for this session",
            ));
        };
        let dir = live.queen_dir.clone().ok_or_else(|| {
            api_error(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "session folder not found",
            )
        })?;
        let conversations = dir.join("conversations");

        let mut config = LoopConfig::default();
        config.max_context_tokens =
            hive_conf::max_context_tokens(&self.home, config.max_context_tokens);
        config.max_tool_result_chars =
            hive_conf::max_tool_result_chars(&self.home, config.max_tool_result_chars);
        let store = Arc::new(HiveSessionStore::new(conversations));
        let emitter = Arc::new(EventBusEmitter::new(
            self.bus.clone(),
            session_id,
            "queen",
            session_id,
        ));
        let tools = session_tool_registry(&self.home, &dir, live.colony_id.as_deref());
        let executor = Arc::new(RegistryExecutor {
            registry: Arc::clone(&tools),
        });
        let runner = AgentLoop::new(config)
            .with_store(store)
            .with_emitter(emitter)
            .with_tool_executor(executor);

        let spec = AgentSpec::new(
            session_id,
            live.queen_name.as_deref().unwrap_or("queen"),
            "Hive queen",
        );
        let mut ctx = AgentContext::new(session_id, spec);
        ctx.input_data
            .insert("message".into(), serde_json::json!(message));
        ctx.session_id = Some(session_id.to_string());
        ctx.colony_id = live.colony_id.clone();
        ctx.llm = Some(provider.clone());
        ctx.max_tokens = hive_conf::max_tokens(&self.home);
        ctx.available_tools = tools
            .get_tools()
            .into_iter()
            .map(|(_, tool)| hive_llm::Tool {
                name: tool.name,
                description: tool.description,
                parameters: tool.parameters.as_object().cloned().unwrap_or_default(),
                produces_image: tool.produces_image,
                concurrency_safe: tool.concurrency_safe,
            })
            .collect();
        let result = runner.execute(&ctx).await;
        if result.success {
            Ok("queued".to_string())
        } else {
            Err(api_error(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                result
                    .error
                    .clone()
                    .unwrap_or_else(|| "the queen turn failed".to_string()),
            ))
        }
    }
}

#[async_trait]
impl QueenSessionRuntime for LocalSessionRuntime {
    fn live_sessions(&self, queen_id: &str) -> Vec<LiveQueenSession> {
        self.list()
            .into_iter()
            .filter(|session| {
                session.queen_id.as_deref() == Some(queen_id) && session.colony_id.is_none()
            })
            .map(|session| LiveQueenSession {
                id: session.id,
                loaded_at: session.loaded_at,
            })
            .collect()
    }

    async fn create_queen_session(
        &self,
        queen_id: &str,
        initial_prompt: Option<String>,
        initial_phase: Option<String>,
        resume_from: Option<String>,
    ) -> Result<LiveQueenSession, (u16, String)> {
        let request = CreateSessionRequest {
            colony_id: None,
            session_id: None,
            model: None,
            initial_prompt,
            queen_resume_from: resume_from,
            queen_name: Some(queen_id.to_string()),
            initial_phase,
            source_session_id: None,
        };
        match self.create(request).await {
            Ok(live) => Ok(LiveQueenSession {
                id: live.id,
                loaded_at: live.loaded_at,
            }),
            Err(error) => Err((error.status.as_u16(), error.message)),
        }
    }
}

impl SessionQuery for LocalSessionRuntime {
    fn list_sessions(&self) -> Vec<LiveSessionSummary> {
        self.list()
            .into_iter()
            .map(|session| LiveSessionSummary {
                id: session.id,
                colony_id: session.colony_id,
            })
            .collect()
    }
}

impl SessionEventSource for LocalSessionRuntime {
    fn subscribe(&self, session_id: &str) -> EventSubscription {
        let receiver = self.events.subscribe();
        let wanted = session_id.to_string();
        let stream = futures::stream::unfold(receiver, move |mut receiver| {
            let wanted = wanted.clone();
            async move {
                loop {
                    match receiver.recv().await {
                        Ok(event) if event.stream_id == wanted || event.stream_id.is_empty() => {
                            return Some((event, receiver));
                        }
                        Ok(_) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        });
        EventSubscription::Stream(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_llm::CompletionRequest;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for FakeProvider {
        fn model_name(&self) -> &str {
            "fake-model"
        }

        fn complete(&self, _request: CompletionRequest) -> Result<LlmResponse, LlmError> {
            Ok(LlmResponse::new("ok", "fake-model"))
        }

        async fn stream(&self, _request: CompletionRequest) -> Result<Vec<StreamEvent>, LlmError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![
                StreamEvent::TextDelta {
                    content: "hello".into(),
                    snapshot: "hello".into(),
                },
                StreamEvent::Finish {
                    stop_reason: "stop".into(),
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    credits: None,
                    model: "fake-model".into(),
                    thinking_blocks: Vec::new(),
                    reasoning_content: String::new(),
                },
            ])
        }
    }

    fn runtime() -> (tempfile::TempDir, LocalSessionRuntime) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        let provider = Arc::new(FakeProvider {
            calls: AtomicUsize::new(0),
        });
        let runtime = LocalSessionRuntime::with_provider(home, provider);
        (dir, runtime)
    }

    fn request() -> CreateSessionRequest {
        CreateSessionRequest {
            colony_id: None,
            session_id: None,
            model: None,
            initial_prompt: Some("hello".into()),
            queen_resume_from: None,
            queen_name: Some("queen_growth".into()),
            initial_phase: Some("independent".into()),
            source_session_id: None,
        }
    }

    #[test]
    fn session_registry_has_builtins_and_colony_tracker_tools() {
        let temp = tempfile::tempdir().expect("temp dir");
        let home = hive_home::Home::new(temp.path().join(".hive"));
        let session_dir = temp.path().join("session");
        std::fs::create_dir_all(&session_dir).expect("session dir");

        let plain = session_tool_registry(&home, &session_dir, None);
        let names: Vec<String> = plain
            .get_tools()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.iter().any(|name| name == "read_file"), "{names:?}");
        assert!(
            names.iter().any(|name| name == "terminal_exec"),
            "{names:?}"
        );
        assert!(!names.iter().any(|name| name == "tracker_sql"), "{names:?}");

        std::fs::create_dir_all(home.colonies_dir().join("colony_1")).expect("colony dir");
        let with_colony = session_tool_registry(&home, &session_dir, Some("colony_1"));
        let names: Vec<String> = with_colony
            .get_tools()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.iter().any(|name| name == "tracker_sql"), "{names:?}");
    }

    #[tokio::test]
    async fn creates_a_session_on_disk_and_lists_it() {
        let (_dir, runtime) = runtime();
        let live = runtime.create(request()).await.unwrap();
        let dir = live.queen_dir.as_ref().unwrap();
        assert!(dir.join("state.json").is_file());
        assert!(dir.join("conversations/parts").is_dir());
        assert_eq!(runtime.list().len(), 1);
        assert_eq!(runtime.get(&live.id).unwrap().id, live.id);
    }

    #[tokio::test]
    async fn chat_runs_one_agent_turn_and_persists_parts() {
        let (_dir, runtime) = runtime();
        let live = runtime.create(request()).await.unwrap();
        let status = runtime.chat(&live.id, "hi", &[]).await.unwrap();
        assert_eq!(status, "queued");
        let parts = std::fs::read_dir(live.queen_dir.unwrap().join("conversations/parts"))
            .unwrap()
            .count();
        assert!(parts > 0, "the conversation was not persisted");
    }

    #[tokio::test]
    async fn chat_without_a_provider_is_503() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        let runtime = LocalSessionRuntime::new(home);
        let live = runtime.create(request()).await.unwrap();
        let error = runtime.chat(&live.id, "hi", &[]).await.unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn stop_removes_the_live_session() {
        let (_dir, runtime) = runtime();
        let live = runtime.create(request()).await.unwrap();
        assert!(runtime.stop(&live.id));
        assert!(runtime.get(&live.id).is_none());
        assert!(!runtime.stop("missing"));
    }
}

#[cfg(test)]
mod wiring_tests {
    use super::*;
    use futures::StreamExt;
    use hive_llm::CompletionRequest;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeProvider(AtomicUsize);

    #[async_trait]
    impl LlmProvider for FakeProvider {
        fn model_name(&self) -> &str {
            "fake"
        }

        fn complete(&self, _request: CompletionRequest) -> Result<LlmResponse, LlmError> {
            Ok(LlmResponse::new("ok", "fake"))
        }

        async fn stream(&self, _request: CompletionRequest) -> Result<Vec<StreamEvent>, LlmError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![
                StreamEvent::TextDelta {
                    content: "hi".into(),
                    snapshot: "hi".into(),
                },
                StreamEvent::Finish {
                    stop_reason: "stop".into(),
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: 0.0,
                    credits: None,
                    model: "fake".into(),
                    thinking_blocks: Vec::new(),
                    reasoning_content: String::new(),
                },
            ])
        }
    }

    fn runtime() -> (tempfile::TempDir, LocalSessionRuntime) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        let runtime =
            LocalSessionRuntime::with_provider(home, Arc::new(FakeProvider(AtomicUsize::new(0))));
        (dir, runtime)
    }

    fn request() -> CreateSessionRequest {
        CreateSessionRequest {
            colony_id: None,
            session_id: None,
            model: None,
            initial_prompt: Some("hello".into()),
            queen_resume_from: None,
            queen_name: Some("default".into()),
            initial_phase: None,
            source_session_id: None,
        }
    }

    #[tokio::test]
    async fn session_query_reports_live_sessions() {
        let (_dir, runtime) = runtime();
        let live = runtime.create(request()).await.unwrap();
        let summaries = runtime.list_sessions();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, live.id);
    }

    #[tokio::test]
    async fn chat_publishes_events_to_the_subscription() {
        let (_dir, runtime) = runtime();
        let live = runtime.create(request()).await.unwrap();
        let EventSubscription::Stream(mut stream) = runtime.subscribe(&live.id) else {
            panic!("expected a stream");
        };
        runtime.chat(&live.id, "hi", &[]).await.unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("an event within 2s");
        assert!(event.is_some());
    }
}

#[cfg(test)]
mod transport_wiring_tests {
    use super::*;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::json;

    async fn fake_completion() -> Json<serde_json::Value> {
        Json(json!({
            "id": "x",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-4o-mini",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hello from fake"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 3, "completion_tokens": 3, "total_tokens": 6}
        }))
    }

    #[tokio::test]
    async fn chat_through_the_real_transport_persists_turns() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = Router::new()
            .route("/chat/completions", post(fake_completion))
            .route("/v1/chat/completions", post(fake_completion));
        let handle = tokio::spawn(async move {
            axum::serve(listener, server).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        std::fs::create_dir_all(&home.root).unwrap();
        let transport = Transport::new(TransportConfig {
            model: "openai/gpt-4o-mini".into(),
            api_key: "test-key".into(),
            api_base: Some(format!("http://{addr}")),
            ..TransportConfig::default()
        })
        .unwrap();
        let provider = Arc::new(TransportProvider {
            transport,
            model: "openai/gpt-4o-mini".into(),
        });
        let runtime = LocalSessionRuntime::build(home, Some(provider));
        let live = runtime
            .create(CreateSessionRequest {
                colony_id: None,
                session_id: None,
                model: None,
                initial_prompt: Some("hello".into()),
                queen_resume_from: None,
                queen_name: Some("default".into()),
                initial_phase: None,
                source_session_id: None,
            })
            .await
            .unwrap();
        let status = runtime.chat(&live.id, "hi", &[]).await.unwrap();
        assert_eq!(status, "queued");
        let parts = std::fs::read_dir(live.queen_dir.unwrap().join("conversations/parts"))
            .unwrap()
            .count();
        assert!(parts >= 2, "expected user+assistant parts, got {parts}");
        handle.abort();
    }
}
