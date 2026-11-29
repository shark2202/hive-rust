//! Agent/worker loading, validation and tool/skill assembly.
//!
//! Trace: RT-23. Parity: `framework/loader/agent_loader.py::AgentLoader`
//! (`load`, `info`, `validate`, `_resolve_default_model`,
//! `_get_api_key_env_var`, `_is_local_model`) and
//! `framework/loader/preload_validation.py`.
//! Reference: `go_hive/go-hive/internal/agents/agent_spec.go`.
//!
//! # Loading model
//!
//! `AgentLoader::load` implements the colony-worker path upstream: discover the
//! sorted worker JSON files, skip the `agent`/`flowchart`/`triggers`/
//! `configuration`/`metadata` sidecars, read the first, and build the single
//! node graph and goal with the upstream defaults. `load_definition_file`
//! implements the declarative/export auto-detection described in the upstream
//! docstring.
//!
//! ADR-006: the agent package import (`importlib`/`sys.path` reload) is
//! replaced by explicit [`hive_tools::ToolModule`] registration. A directory
//! with `tools.py` still reports `has_tools_module=true` and its tools must be
//! registered by the host; nothing is imported or executed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hive_conf::DEFAULT_MAX_TOKENS;
use hive_credentials::CredentialStore;
use hive_home::Home;
use hive_skills::SkillsConfig;
use hive_tools::{Tool, ToolExecutor, ToolModule, ToolRegistry};
use serde_json::{Map, Value};

use crate::agent_config::{is_declarative, load_agent_config, load_agent_export_with_max_tokens};
use crate::error::{LoaderError, LoaderResult};
use crate::model::{
    AgentInfo, AgentInfoConstraint, AgentInfoCriterion, AgentInfoEdge, AgentInfoNode, Constraint,
    EdgeCondition, Goal, GraphSpec, GraphValidation, NodeSpec, SuccessCriterion, ValidationResult,
};
use crate::paths::{find_worker_config_files, path_name, resolve_path};
use crate::provider::{
    ApiKeyResolution, EnvSource, LlmConfig, MapEnv, ProcessEnv, SubscriptionTokens,
    api_key_env_var, is_local_model, model_env_key_present, model_store_key_present,
    preferred_model, resolve_api_key,
};
use crate::skills::SkillRuntime;
use crate::tools::{ToolAssembly, ToolSelection};

/// Options shared by the loading entry points.
#[derive(Clone)]
pub struct LoadOptions {
    /// Mock LLM responses (upstream `mock_mode`; no runtime is started here).
    pub mock_mode: bool,
    /// Runtime storage directory; defaults to
    /// `$HIVE_HOME/agents/<agent dir>/<worker>` and is created.
    pub storage_path: Option<PathBuf>,
    /// Model override; defaults to `get_preferred_model()`.
    pub model: Option<String>,
    /// Greeting shown on load.
    pub intro_message: String,
    /// Interactive credential setup allowed (upstream default true).
    pub interactive: bool,
    /// Skip credential validation at load time.
    pub skip_credential_validation: bool,
    /// `HIVE_HOME` override (tests/hosts); `None` resolves the environment.
    pub home: Option<Home>,
    /// `Path.home()` override for subscription token files and skills.
    pub home_dir: Option<PathBuf>,
    /// `HIVE_HOME` root override for token files and skills.
    pub hive_home: Option<PathBuf>,
    /// Environment override; `None` reads the process environment.
    pub env: Option<BTreeMap<String, String>>,
    /// Credential store used for pre-load checks and key resolution.
    pub credential_store: Option<Arc<CredentialStore>>,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            mock_mode: false,
            storage_path: None,
            model: None,
            intro_message: String::new(),
            interactive: true,
            skip_credential_validation: false,
            home: None,
            home_dir: None,
            hive_home: None,
            env: None,
            credential_store: None,
        }
    }
}

/// Result of pre-load validation (warnings only; errors become `Err`).
///
/// Parity: `preload_validation.py::PreloadResult`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreloadResult {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// The parsed worker definition behind one colony directory.
#[derive(Clone, Debug)]
pub struct WorkerDefinition {
    pub agent_path: PathBuf,
    pub config_path: PathBuf,
    pub worker_name: String,
    pub description: String,
    pub system_prompt: Option<String>,
    pub tools: Vec<String>,
    pub graph: GraphSpec,
    pub goal: Goal,
}

#[derive(Debug, serde::Deserialize)]
struct WorkerGoalConfig {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    success_criteria: Option<Vec<String>>,
    #[serde(default)]
    constraints: Option<Vec<String>>,
}

#[derive(Debug, serde::Deserialize)]
struct WorkerConfig {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    system_prompt: Option<Value>,
    #[serde(default)]
    identity_prompt: Option<Value>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    goal: Option<WorkerGoalConfig>,
    #[serde(default)]
    loop_config: Option<Map<String, Value>>,
}

/// Python `str.title()` word-casing (non-alphabetic characters separate words).
fn python_title(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut previous_is_cased = false;
    for character in text.chars() {
        if character.is_alphabetic() {
            if previous_is_cased {
                output.extend(character.to_lowercase());
            } else {
                output.extend(character.to_uppercase());
            }
            previous_is_cased = true;
        } else {
            output.push(character);
            previous_is_cased = false;
        }
    }
    output
}

fn prompt_value(
    value: Option<Value>,
    when_missing: &str,
    field: &str,
) -> LoaderResult<Option<String>> {
    match value {
        None => Ok(Some(when_missing.to_string())),
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(LoaderError::Validation(format!("{field} must be a string"))),
    }
}

fn loop_config_max_tokens(loop_config: &Map<String, Value>) -> LoaderResult<i64> {
    match loop_config.get("max_tokens") {
        None | Some(Value::Null) => Ok(4096),
        Some(value) => value.as_i64().ok_or_else(|| {
            LoaderError::Validation("loop_config.max_tokens must be an integer".into())
        }),
    }
}

/// Load the worker definition from a colony directory.
///
/// Parity: the first half of `AgentLoader.load` (file discovery, defaults, goal
/// and single-node graph construction).
pub fn load_worker_definition(agent_path: impl AsRef<Path>) -> LoaderResult<WorkerDefinition> {
    let agent_path = resolve_path(agent_path)?;
    let configs = find_worker_config_files(&agent_path)?;
    let Some(config_path) = configs.first().cloned() else {
        return Err(LoaderError::NoWorkerConfig(agent_path));
    };

    let bytes = std::fs::read(&config_path)?;
    let config: WorkerConfig = serde_json::from_slice(&bytes)?;

    let directory_name = path_name(&agent_path);
    let stem = config_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let worker_name = config
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| stem.clone());
    let tools = config.tools.clone().unwrap_or_default();
    let system_prompt = prompt_value(config.system_prompt.clone(), "", "system_prompt")?;
    let identity_prompt = prompt_value(config.identity_prompt.clone(), "", "identity_prompt")?;

    let goal_data = config.goal.as_ref();
    let goal_description = goal_data
        .and_then(|goal| goal.description.clone())
        .unwrap_or_default();
    let goal_name = goal_data
        .and_then(|goal| goal.description.clone())
        .unwrap_or_else(|| worker_name.clone());
    let success_criteria: Vec<SuccessCriterion> = goal_data
        .and_then(|goal| goal.success_criteria.clone())
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(index, description)| SuccessCriterion {
            id: format!("sc-{index}"),
            description,
            metric: "llm_judge".into(),
            evaluation_type: "success_rate".into(),
            target: Value::String(String::new()),
            weight: 1.0,
            met: false,
        })
        .collect();
    let constraints: Vec<Constraint> = goal_data
        .and_then(|goal| goal.constraints.clone())
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(index, description)| Constraint::hard(format!("c-{index}"), description))
        .collect();

    let goal = Goal {
        id: format!("{directory_name}-goal"),
        name: goal_name,
        description: goal_description.clone(),
        success_criteria,
        constraints,
        ..Goal::new(
            format!("{directory_name}-goal"),
            worker_name.clone(),
            goal_description,
        )
    };

    let node = NodeSpec {
        id: worker_name.clone(),
        name: python_title(&worker_name.replace('_', " ")),
        description: config.description.clone().unwrap_or_default(),
        node_type: "event_loop".into(),
        tools: tools.clone(),
        system_prompt: system_prompt.clone(),
        ..NodeSpec::default()
    };

    let loop_config = config.loop_config.clone().unwrap_or_default();
    let max_tokens = loop_config_max_tokens(&loop_config)?;
    let graph = GraphSpec {
        id: format!("{directory_name}-graph"),
        goal_id: goal.id.clone(),
        entry_node: worker_name.clone(),
        nodes: vec![node],
        edges: Vec::new(),
        max_tokens,
        loop_config,
        identity_prompt,
        conversation_mode: "continuous".into(),
        ..GraphSpec::new(
            format!("{directory_name}-graph"),
            goal.id.clone(),
            worker_name.clone(),
        )
    };

    Ok(WorkerDefinition {
        agent_path,
        config_path,
        worker_name,
        description: config.description.unwrap_or_default(),
        system_prompt,
        tools,
        graph,
        goal,
    })
}

fn options_env(options: &LoadOptions) -> Box<dyn EnvSource> {
    match &options.env {
        Some(values) => Box::new(MapEnv::from_pairs(values.clone())),
        None => Box::new(ProcessEnv),
    }
}

/// Resolve `HIVE_HOME` from options or the environment.
fn options_home(options: &LoadOptions) -> LoaderResult<Home> {
    match &options.home {
        Some(home) => Ok(home.clone()),
        None => Ok(hive_home::resolve()?),
    }
}

fn options_home_dir(options: &LoadOptions) -> PathBuf {
    options.home_dir.clone().unwrap_or_else(|| {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default()
    })
}

fn options_hive_home(options: &LoadOptions, home: &Home) -> PathBuf {
    options
        .hive_home
        .clone()
        .unwrap_or_else(|| home.root.clone())
}

/// Credential presence check for an agent whose credentials the callers cannot
/// introspect (no Aden catalog in the Rust port).
///
/// Parity: `validate_agent_credentials` for LLM nodes; the message is the
/// `format_error_message` shape when the model's key is absent.
fn check_llm_credentials(
    graph: &GraphSpec,
    model: &str,
    home: &Home,
    home_dir: &Path,
    hive_home: &Path,
    env: &dyn EnvSource,
    store: Option<&CredentialStore>,
) -> LoaderResult<()> {
    let has_llm_nodes = graph
        .nodes
        .iter()
        .any(|node| node.node_type == "event_loop");
    if !has_llm_nodes || is_local_model(model) {
        return Ok(());
    }
    let llm = LlmConfig::from_home(home);
    let tokens = SubscriptionTokens::from_home(home_dir, hive_home);
    if resolve_api_key(&llm, env, store, &tokens).is_some()
        || model_store_key_present(model, env, store)
        || model_env_key_present(model, env)
    {
        return Ok(());
    }
    let env_var = api_key_env_var(model).unwrap_or("OPENAI_API_KEY");
    Err(LoaderError::missing_credential(env_var, "event_loop nodes"))
}

/// Run the structural then credential pre-load validations.
///
/// Parity: `run_preload_validation`: structural errors raise
/// `PreloadValidationError`; missing LLM credentials raise `CredentialError`.
pub fn run_preload_validation(
    graph: &GraphSpec,
    model: &str,
    options: &LoadOptions,
) -> LoaderResult<PreloadResult> {
    let GraphValidation { errors, .. } = graph.validate();
    if !errors.is_empty() {
        return Err(LoaderError::preload(&errors));
    }
    if !options.skip_credential_validation {
        let home = options_home(options)?;
        let home_dir = options_home_dir(options);
        let hive_home = options_hive_home(options, &home);
        let env = options_env(options);
        check_llm_credentials(
            graph,
            model,
            &home,
            &home_dir,
            &hive_home,
            env.as_ref(),
            options.credential_store.as_deref(),
        )?;
    }
    Ok(PreloadResult {
        valid: true,
        errors: Vec::new(),
        warnings: Vec::new(),
    })
}

/// A loaded agent: graph, goal, model, tool registry and skill seams.
///
/// Parity: `framework/loader/agent_loader.py::AgentLoader` (the parts that do
/// not require the `AgentHost` runtime).
pub struct AgentLoader {
    pub agent_path: PathBuf,
    pub graph: GraphSpec,
    pub goal: Goal,
    pub model: String,
    pub mock_mode: bool,
    pub storage_path: PathBuf,
    pub intro_message: String,
    pub skip_credential_validation: bool,
    pub tool_registry: ToolRegistry,
    /// Module-level `default_skills` (upstream reads it from `agent.py`).
    pub agent_default_skills: Option<Map<String, Value>>,
    pub home: Home,
    pub home_dir: PathBuf,
    pub hive_home: PathBuf,
    pub env: Option<BTreeMap<String, String>>,
    pub credential_store: Option<Arc<CredentialStore>>,
}

impl std::fmt::Debug for AgentLoader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AgentLoader")
            .field("agent_path", &self.agent_path)
            .field("model", &self.model)
            .field("storage_path", &self.storage_path)
            .field("graph", &self.graph)
            .field("goal", &self.goal)
            .finish_non_exhaustive()
    }
}

impl AgentLoader {
    /// Load a colony worker from its config directory.
    ///
    /// Parity: `AgentLoader.load`. The first sorted, non-sidecar JSON file wins;
    /// a directory without one raises `No worker config found in <dir>`.
    pub fn load(agent_path: impl AsRef<Path>, options: LoadOptions) -> LoaderResult<Self> {
        let definition = load_worker_definition(agent_path)?;
        Self::from_worker_definition(definition, options)
    }

    /// Build a loader from an already parsed worker definition.
    ///
    /// Parity: `AgentLoader.load`'s storage default
    /// (`$HIVE_HOME/agents/<agent dir>/<worker>`), which differs from the
    /// generic constructor's `$HIVE_HOME/agents/<agent dir>`.
    pub fn from_worker_definition(
        definition: WorkerDefinition,
        mut options: LoadOptions,
    ) -> LoaderResult<Self> {
        if options.storage_path.is_none() {
            let home = options_home(&options)?;
            let path = home
                .root
                .join("agents")
                .join(path_name(&definition.agent_path))
                .join(&definition.worker_name);
            std::fs::create_dir_all(&path)?;
            options.storage_path = Some(path);
        }
        Self::from_graph(
            definition.agent_path,
            definition.graph,
            definition.goal,
            options,
        )
    }

    /// Build a loader from a graph/goal pair (declarative or export shape).
    ///
    /// Pre-load validation runs here, exactly like the upstream constructor.
    pub fn from_graph(
        agent_path: impl Into<PathBuf>,
        graph: GraphSpec,
        goal: Goal,
        options: LoadOptions,
    ) -> LoaderResult<Self> {
        let agent_path = agent_path.into();
        let home = options_home(&options)?;
        let home_dir = options_home_dir(&options);
        let hive_home = options_hive_home(&options, &home);
        let model = options
            .model
            .clone()
            .unwrap_or_else(|| preferred_model(&home));
        run_preload_validation(&graph, &model, &options)?;

        let storage_path = match &options.storage_path {
            Some(path) => path.clone(),
            None => {
                let path = home.root.join("agents").join(path_name(&agent_path));
                std::fs::create_dir_all(&path)?;
                path
            }
        };

        Ok(Self {
            agent_path,
            graph,
            goal,
            model,
            mock_mode: options.mock_mode,
            storage_path,
            intro_message: options.intro_message,
            skip_credential_validation: options.skip_credential_validation,
            tool_registry: ToolRegistry::new(),
            agent_default_skills: None,
            home,
            home_dir,
            hive_home,
            env: options.env,
            credential_store: options.credential_store,
        })
    }

    /// The model resolved at load time.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The graph's `loop_config` merged over the agent-loop defaults.
    ///
    /// The graph keeps the raw block (pass-through parity); this projects it
    /// onto `hive_agentloop::LoopConfig` for the runtime (RT-24). Unknown or
    /// ill-typed keys are ignored, and `None` means the block could not be
    /// projected at all.
    pub fn loop_config(&self) -> Option<hive_agentloop::LoopConfig> {
        let mut value = serde_json::to_value(hive_agentloop::LoopConfig::default()).ok()?;
        let object = value.as_object_mut()?;
        for (key, entry) in &self.graph.loop_config {
            if object.contains_key(key) {
                object.insert(key.clone(), entry.clone());
            }
        }
        serde_json::from_value(value).ok()
    }

    /// The `default_skills` config parsed into the skills manager shape.
    pub fn skills_config(&self) -> SkillsConfig {
        SkillsConfig::from_agent_vars(self.agent_default_skills.as_ref())
    }

    /// Register an explicit tool module (ADR-006 replacement for `tools.py`
    /// import). Returns the number of tools registered.
    pub fn register_tool_module(&mut self, module: &ToolModule) -> usize {
        self.tool_registry.discover_from_module(module)
    }

    /// Register one tool definition and executor.
    pub fn register_tool(&mut self, name: &str, tool: Tool, executor: ToolExecutor) {
        self.tool_registry.register(name, tool, executor);
    }

    /// Build the tool assembly over the current registry.
    pub fn tool_assembly(&self) -> ToolAssembly {
        ToolAssembly::from_registry(&self.tool_registry)
    }

    /// Effective tool selection for one node.
    pub fn tools_for_node(&self, node_id: &str) -> Option<ToolSelection> {
        self.graph
            .get_node(node_id)
            .map(|node| self.tool_assembly().select(node))
    }

    /// Build the skill runtime for this agent directory.
    pub fn skill_runtime(&self, interactive: bool) -> SkillRuntime {
        SkillRuntime::for_agent(
            &self.agent_path,
            self.skills_config(),
            interactive,
            Some(self.home_dir.clone()),
            Some(self.hive_home.clone()),
        )
    }

    /// Agent metadata.
    ///
    /// Parity: `AgentLoader.info` (required tools sorted; `tools` only present
    /// when the node declares some).
    pub fn info(&self) -> AgentInfo {
        let mut required_tools: BTreeSet<String> = BTreeSet::new();
        let mut nodes = Vec::with_capacity(self.graph.nodes.len());
        for node in &self.graph.nodes {
            if !node.tools.is_empty() {
                required_tools.extend(node.tools.iter().cloned());
            }
            nodes.push(AgentInfoNode {
                id: node.id.clone(),
                name: node.name.clone(),
                description: node.description.clone(),
                node_type: node.node_type.clone(),
                input_keys: node.input_keys.clone(),
                output_keys: node.output_keys.clone(),
                tools: if node.tools.is_empty() {
                    None
                } else {
                    Some(node.tools.clone())
                },
            });
        }
        let edges = self
            .graph
            .edges
            .iter()
            .map(|edge| AgentInfoEdge {
                id: edge.id.clone(),
                source: edge.source.clone(),
                target: edge.target.clone(),
                condition: edge.condition.as_str().to_string(),
            })
            .collect();
        AgentInfo {
            name: self.graph.id.clone(),
            description: self.graph.description.clone(),
            goal_name: self.goal.name.clone(),
            goal_description: self.goal.description.clone(),
            node_count: self.graph.nodes.len(),
            edge_count: self.graph.edges.len(),
            nodes,
            edges,
            entry_node: self.graph.entry_node.clone(),
            terminal_nodes: self.graph.terminal_nodes.clone(),
            success_criteria: self
                .goal
                .success_criteria
                .iter()
                .map(|criterion| AgentInfoCriterion {
                    id: criterion.id.clone(),
                    description: criterion.description.clone(),
                    metric: criterion.metric.clone(),
                    target: criterion.target.clone(),
                })
                .collect(),
            constraints: self
                .goal
                .constraints
                .iter()
                .map(|constraint| AgentInfoConstraint {
                    id: constraint.id.clone(),
                    description: constraint.description.clone(),
                    constraint_type: constraint.constraint_type.clone(),
                })
                .collect(),
            required_tools: required_tools.into_iter().collect(),
            has_tools_module: self.agent_path.join("tools.py").is_file(),
        }
    }

    /// Validate structure, goal criteria, tool registration and the LLM
    /// credential fallback.
    ///
    /// Parity: `AgentLoader.validate` (the `aden_tools`-absent branch).
    pub fn validate(&self) -> ValidationResult {
        let GraphValidation { errors, warnings } = self.graph.validate();
        let mut warnings = warnings;
        let mut missing_tools = Vec::new();
        let mut missing_credentials = Vec::new();

        if self.goal.success_criteria.is_empty() {
            warnings.push("Goal has no success criteria defined".into());
        }

        let info = self.info();
        for tool_name in &info.required_tools {
            if !self.tool_registry.has_tool(tool_name) {
                missing_tools.push(tool_name.clone());
            }
        }
        if !missing_tools.is_empty() {
            warnings.push(format!(
                "Missing tool implementations: {}",
                missing_tools.join(", ")
            ));
        }

        let has_llm_nodes = self
            .graph
            .nodes
            .iter()
            .any(|node| node.node_type == "event_loop");
        if has_llm_nodes {
            let env = match &self.env {
                Some(values) => Box::new(MapEnv::from_pairs(values.clone())) as Box<dyn EnvSource>,
                None => Box::new(ProcessEnv) as Box<dyn EnvSource>,
            };
            if let Some(env_var) = api_key_env_var(&self.model) {
                // Beyond upstream's `aden_tools`-absent fallback, an available
                // encrypted-store key also satisfies the node requirement.
                let store_key = model_store_key_present(
                    &self.model,
                    env.as_ref(),
                    self.credential_store.as_deref(),
                );
                if !env.non_empty(env_var) && !store_key {
                    if !missing_credentials
                        .iter()
                        .any(|existing| existing == env_var)
                    {
                        missing_credentials.push(env_var.to_string());
                    }
                    warnings.push(format!(
                        "Agent has LLM nodes but {env_var} not set (model: {})",
                        self.model
                    ));
                }
            }
        }

        ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings,
            missing_tools,
            missing_credentials,
        }
    }
}

/// Load a declarative (`name` key) or export (`graph`/`goal`) definition file.
///
/// Parity: the auto-detection described in `AgentLoader.load`'s docstring.
/// Only JSON is accepted, like upstream's `agent.json`.
pub fn load_definition_file(
    path: impl AsRef<Path>,
    options: LoadOptions,
) -> LoaderResult<AgentLoader> {
    let path = resolve_path(path)?;
    let text = std::fs::read_to_string(&path)?;
    let value: Value = serde_json::from_str(&text)?;
    let (graph, goal) = if is_declarative(&value) {
        load_agent_config(&value)?
    } else {
        let home = options_home(&options)?;
        load_agent_export_with_max_tokens(&value, hive_conf::max_tokens(&home))?
    };
    let agent_path = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    AgentLoader::from_graph(agent_path, graph, goal, options)
}

/// The shared CLI/server loading entry point.
///
/// A directory is loaded as a colony worker directory
/// ([`AgentLoader::load`]); a file is loaded as a declarative/export definition
/// ([`load_definition_file`]). This is the single entry the CLI and server
/// bootstrap should call.
pub fn load_agent(path: impl AsRef<Path>, options: LoadOptions) -> LoaderResult<AgentLoader> {
    let resolved = resolve_path(path)?;
    if resolved.is_dir() {
        AgentLoader::load(&resolved, options)
    } else if resolved.is_file() {
        load_definition_file(&resolved, options)
    } else {
        Err(LoaderError::Message(format!(
            "agent path not found: {}",
            resolved.display()
        )))
    }
}

/// Parse an export edge condition string (helper kept public for hosts).
pub fn edge_condition(value: &str) -> EdgeCondition {
    EdgeCondition::from_wire(value)
}

/// A default `max_tokens` value used when no configuration is readable.
pub const FALLBACK_MAX_TOKENS: i64 = DEFAULT_MAX_TOKENS;

/// Resolved API key for an agent model (host seam).
pub fn agent_api_key(
    loader: &AgentLoader,
    store: Option<&hive_credentials::CredentialStore>,
) -> Option<ApiKeyResolution> {
    let env: Box<dyn EnvSource> = match &loader.env {
        Some(values) => Box::new(MapEnv::from_pairs(values.clone())),
        None => Box::new(ProcessEnv),
    };
    let tokens = SubscriptionTokens::from_home(&loader.home_dir, &loader.hive_home);
    let store = store.or(loader.credential_store.as_deref());
    resolve_api_key(
        &LlmConfig::from_home(&loader.home),
        env.as_ref(),
        store,
        &tokens,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_tools::ToolResult;
    use serde_json::json;
    use std::fs;

    fn write(path: &Path, value: Value) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    fn options(temp: &tempfile::TempDir) -> LoadOptions {
        LoadOptions {
            storage_path: Some(temp.path().join("storage")),
            model: Some("ollama/llama3".into()),
            skip_credential_validation: true,
            home: Some(Home::new(temp.path().join("hive"))),
            home_dir: Some(temp.path().join("home")),
            hive_home: Some(temp.path().join("hive")),
            env: Some(BTreeMap::new()),
            ..LoadOptions::default()
        }
    }

    fn worker_config() -> Value {
        json!({
            "name": "research_worker",
            "description": "researches things",
            "system_prompt": "You research.",
            "identity_prompt": "identity",
            "tools": ["read_file", "web_scrape"],
            "goal": {
                "description": "Find facts",
                "success_criteria": ["facts found", "sources cited"],
                "constraints": ["no fabrication"]
            },
            "loop_config": {"max_tokens": 1234, "max_iterations": 9}
        })
    }

    #[test]
    fn loads_a_worker_definition_with_upstream_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("deep_colony");
        write(&colony.join("researcher.json"), worker_config());

        let definition = load_worker_definition(&colony).unwrap();
        assert_eq!(definition.worker_name, "research_worker");
        assert_eq!(definition.graph.id, "deep_colony-graph");
        assert_eq!(definition.graph.goal_id, "deep_colony-goal");
        assert_eq!(definition.graph.entry_node, "research_worker");
        assert_eq!(definition.graph.max_tokens, 1234);
        assert_eq!(definition.graph.conversation_mode, "continuous");
        assert_eq!(
            definition.graph.identity_prompt.as_deref(),
            Some("identity")
        );
        assert_eq!(definition.graph.nodes.len(), 1);
        let node = &definition.graph.nodes[0];
        assert_eq!(node.name, "Research Worker");
        assert_eq!(node.node_type, "event_loop");
        assert_eq!(node.tools, vec!["read_file", "web_scrape"]);
        assert_eq!(node.system_prompt.as_deref(), Some("You research."));
        assert_eq!(definition.goal.name, "Find facts");
        assert_eq!(definition.goal.success_criteria[0].id, "sc-0");
        assert_eq!(definition.goal.success_criteria[0].metric, "llm_judge");
        assert_eq!(definition.goal.constraints[0].id, "c-0");
    }

    #[test]
    fn worker_name_and_goal_name_fall_back_like_python() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker_a.json"), json!({"tools": []}));
        let definition = load_worker_definition(&colony).unwrap();
        assert_eq!(definition.worker_name, "worker_a");
        assert_eq!(definition.graph.nodes[0].name, "Worker A");
        assert_eq!(definition.goal.name, "worker_a");
        assert_eq!(definition.goal.description, "");
        assert_eq!(definition.graph.max_tokens, 4096);
        assert_eq!(definition.graph.identity_prompt.as_deref(), Some(""));
    }

    #[test]
    fn explicit_empty_goal_description_stays_empty() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(
            &colony.join("worker.json"),
            json!({"name": "w", "goal": {"description": ""}}),
        );
        let definition = load_worker_definition(&colony).unwrap();
        assert_eq!(definition.goal.name, "");
        assert_eq!(definition.goal.description, "");
    }

    #[test]
    fn no_worker_config_reports_upstream_message() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("empty_colony");
        fs::create_dir_all(&colony).unwrap();
        write(&colony.join("metadata.json"), json!({"created_at": "x"}));
        let error = load_worker_definition(&colony).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "No worker config found in {}",
                resolve_path(&colony).unwrap().display()
            )
        );
    }

    #[test]
    fn missing_directory_is_an_io_error() {
        let temp = tempfile::tempdir().unwrap();
        assert!(matches!(
            load_worker_definition(temp.path().join("missing")),
            Err(LoaderError::Io(_))
        ));
    }

    #[test]
    fn malformed_worker_json_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        fs::create_dir_all(&colony).unwrap();
        fs::write(colony.join("worker.json"), b"{not json").unwrap();
        assert!(matches!(
            load_worker_definition(&colony),
            Err(LoaderError::Json(_))
        ));
    }

    #[test]
    fn bad_loop_config_max_tokens_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(
            &colony.join("worker.json"),
            json!({"loop_config": {"max_tokens": "lots"}}),
        );
        assert!(matches!(
            load_worker_definition(&colony),
            Err(LoaderError::Validation(_))
        ));
    }

    #[test]
    fn loader_load_uses_options_storage_model_and_env() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), worker_config());
        let loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        assert_eq!(loader.model(), "ollama/llama3");
        assert_eq!(loader.storage_path, temp.path().join("storage"));
        assert_eq!(loader.graph.id, "colony-graph");
        assert!(loader.agent_default_skills.is_none());
        assert!(loader.skills_config().is_default_enabled("whatever"));
    }

    #[test]
    fn default_storage_path_is_created_under_hive_home_agents() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let expected = temp
            .path()
            .join("hive")
            .join("agents")
            .join("colony")
            .join("w");
        let mut opts = options(&temp);
        opts.storage_path = None;
        let loader = AgentLoader::load(&colony, opts).unwrap();
        assert_eq!(loader.storage_path, expected);
        assert!(expected.is_dir());
    }

    #[test]
    fn info_reports_nodes_edges_required_tools_and_tools_module() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), worker_config());
        fs::write(colony.join("tools.py"), "TOOLS = {}\n").unwrap();
        let loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        let info = loader.info();
        assert_eq!(info.name, "colony-graph");
        assert_eq!(info.node_count, 1);
        assert_eq!(info.edge_count, 0);
        assert_eq!(info.required_tools, vec!["read_file", "web_scrape"]);
        assert!(info.has_tools_module);
        assert_eq!(info.goal_name, "Find facts");
        assert_eq!(info.success_criteria.len(), 2);
        assert_eq!(info.nodes[0].tools.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn validate_reports_missing_tools_then_accepts_registered_module() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), worker_config());
        let mut loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        let result = loader.validate();
        assert!(result.valid);
        assert_eq!(result.missing_tools, vec!["read_file", "web_scrape"]);
        assert!(
            result
                .warnings
                .contains(&"Missing tool implementations: read_file, web_scrape".to_string())
        );

        let mut module = ToolModule::default();
        for name in ["read_file", "web_scrape"] {
            module.tools.insert(
                name.to_string(),
                Tool::new(name, name, json!({"type": "object"})),
            );
        }
        assert_eq!(loader.register_tool_module(&module), 2);
        let result = loader.validate();
        assert!(result.missing_tools.is_empty());
        assert!(
            !result
                .warnings
                .iter()
                .any(|warning| warning.contains("Missing tool implementations"))
        );
    }

    #[test]
    fn validate_warns_missing_llm_credential_with_upstream_text() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let mut opts = options(&temp);
        opts.model = Some("anthropic/claude-x".into());
        let loader = AgentLoader::load(&colony, opts).unwrap();
        let result = loader.validate();
        assert_eq!(result.missing_credentials, vec!["ANTHROPIC_API_KEY"]);
        assert!(
            result.warnings.contains(
                &"Agent has LLM nodes but ANTHROPIC_API_KEY not set (model: anthropic/claude-x)"
                    .to_string()
            )
        );
    }

    #[test]
    fn local_model_needs_no_credential_and_no_warning() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        let result = loader.validate();
        assert!(result.missing_credentials.is_empty());
    }

    #[test]
    fn preload_validation_rejects_structural_errors() {
        let temp = tempfile::tempdir().unwrap();
        let mut graph = GraphSpec::new("g", "goal", "missing");
        graph.nodes.push(NodeSpec {
            id: "other".into(),
            name: "Other".into(),
            description: String::new(),
            ..NodeSpec::default()
        });
        let error = AgentLoader::from_graph(
            temp.path().join("colony"),
            graph,
            Goal::new("goal", "G", ""),
            options(&temp),
        )
        .unwrap_err();
        assert!(error.to_string().starts_with("Pre-load validation failed:"));
        assert!(error.to_string().contains("Entry node 'missing' not found"));
    }

    #[test]
    fn preload_credential_failure_and_success_paths() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let mut opts = options(&temp);
        opts.model = Some("anthropic/claude-x".into());
        opts.skip_credential_validation = false;
        opts.env = Some(BTreeMap::new());
        let error = AgentLoader::load(&colony, opts.clone()).unwrap_err();
        assert!(matches!(error, LoaderError::Credential(_)));
        assert!(
            error
                .to_string()
                .contains("ANTHROPIC_API_KEY for event_loop nodes")
        );

        opts.env = Some(
            [("ANTHROPIC_API_KEY".to_string(), "fake-key".to_string())]
                .into_iter()
                .collect(),
        );
        assert!(AgentLoader::load(&colony, opts).is_ok());
    }

    #[test]
    fn declarative_definition_file_auto_detects() {
        let temp = tempfile::tempdir().unwrap();
        let agent_dir = temp.path().join("agent");
        let path = agent_dir.join("agent.json");
        write(
            &path,
            json!({
                "name": "decl",
                "goal": {"description": "g"},
                "entry_node": "start",
                "nodes": [{"id": "start", "system_prompt": "hi"}]
            }),
        );
        let loader = load_definition_file(&path, options(&temp)).unwrap();
        assert_eq!(loader.graph.id, "decl-graph");
        assert_eq!(loader.agent_path, resolve_path(&agent_dir).unwrap());
    }

    #[test]
    fn export_definition_file_auto_detects() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("export").join("agent.json");
        write(
            &path,
            json!({
                "graph": {
                    "id": "export-graph",
                    "entry_node": "n",
                    "nodes": [{"id": "n", "name": "N", "description": ""}]
                },
                "goal": {"id": "export-goal", "name": "E", "description": ""}
            }),
        );
        let loader = load_definition_file(&path, options(&temp)).unwrap();
        assert_eq!(loader.graph.id, "export-graph");
        assert_eq!(loader.goal.id, "export-goal");
    }

    #[test]
    fn tool_selection_uses_registry_and_node_policy() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), worker_config());
        let mut loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        let executor: ToolExecutor = std::sync::Arc::new(|_inputs: Map<String, Value>| {
            Box::pin(async { Ok(ToolResult::text("", "ok")) })
        });
        for name in ["read_file", "web_scrape", "unrelated"] {
            loader.register_tool(
                name,
                Tool::new(name, name, json!({"type": "object"})),
                std::sync::Arc::clone(&executor),
            );
        }
        let selection = loader.tools_for_node("research_worker").unwrap();
        assert_eq!(selection.tool_names, vec!["read_file", "web_scrape"]);
        assert!(loader.tools_for_node("missing").is_none());
    }

    #[test]
    fn skill_runtime_is_scoped_to_the_agent_directory() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let path = colony.join("skills").join("alpha").join("SKILL.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "---\nname: alpha\ndescription: Alpha\n---\nbody\n").unwrap();
        let loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        let runtime = loader.skill_runtime(false);
        runtime.load();
        assert!(runtime.skills().iter().any(|skill| skill.name == "alpha"));
    }

    #[test]
    fn non_ascii_worker_names_and_prompts_survive_loading() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("殖民地");
        write(
            &colony.join("工人.json"),
            json!({
                "name": "数据_工人",
                "description": "处理 🧮 数据",
                "system_prompt": "你是分析员。",
                "tools": ["工具_甲"],
                "goal": {"description": "完成任务", "success_criteria": ["数据正确"]}
            }),
        );
        let loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        assert_eq!(loader.graph.nodes[0].name, "数据 工人");
        assert_eq!(
            loader.graph.nodes[0].system_prompt.as_deref(),
            Some("你是分析员。")
        );
        assert_eq!(loader.goal.success_criteria[0].description, "数据正确");
    }

    #[test]
    fn preload_accepts_an_encrypted_store_key() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let mut keys = BTreeMap::new();
        keys.insert("api_key".to_string(), "store-key".to_string());
        let mut credentials = BTreeMap::new();
        credentials.insert("anthropic".to_string(), keys);
        let store = Arc::new(hive_credentials::CredentialStore::for_testing(&credentials));
        let mut opts = options(&temp);
        opts.model = Some("anthropic/claude-x".into());
        opts.skip_credential_validation = false;
        opts.env = Some(
            [("HIVE_CREDENTIAL_KEY".to_string(), "seed".to_string())]
                .into_iter()
                .collect(),
        );
        opts.credential_store = Some(store);
        let loader = AgentLoader::load(&colony, opts).unwrap();
        let result = loader.validate();
        assert!(result.missing_credentials.is_empty());
    }

    #[test]
    fn generic_constructor_storage_default_omits_worker_subdirectory() {
        let temp = tempfile::tempdir().unwrap();
        let agent_path = temp.path().join("colony");
        let mut graph = GraphSpec::new("g", "goal", "worker");
        graph.nodes.push(NodeSpec {
            id: "worker".into(),
            name: "W".into(),
            description: String::new(),
            ..NodeSpec::default()
        });
        let mut opts = options(&temp);
        opts.storage_path = None;
        let loader =
            AgentLoader::from_graph(&agent_path, graph, Goal::new("goal", "G", ""), opts).unwrap();
        assert_eq!(
            loader.storage_path,
            temp.path().join("hive").join("agents").join("colony")
        );
        assert!(loader.storage_path.is_dir());
    }

    #[test]
    fn load_agent_dispatches_directories_and_files() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), json!({"name": "w"}));
        let loader = load_agent(&colony, options(&temp)).unwrap();
        assert_eq!(loader.graph.id, "colony-graph");

        let agent_file = temp.path().join("defs").join("agent.json");
        write(
            &agent_file,
            json!({
                "name": "decl",
                "goal": {"description": "g"},
                "entry_node": "start",
                "nodes": [{"id": "start"}]
            }),
        );
        let loader = load_agent(&agent_file, options(&temp)).unwrap();
        assert_eq!(loader.graph.id, "decl-graph");

        let missing = load_agent(temp.path().join("nope"), options(&temp)).unwrap_err();
        assert!(missing.to_string().starts_with("agent path not found:"));
    }

    #[test]
    fn loop_config_projects_known_keys_over_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let colony = temp.path().join("colony");
        write(&colony.join("worker.json"), worker_config());
        let loader = AgentLoader::load(&colony, options(&temp)).unwrap();
        let loop_config = loader.loop_config().unwrap();
        assert_eq!(loop_config.max_iterations, 9);
        assert_eq!(loop_config.tool_call_budget, 0);
    }

    #[test]
    fn python_title_matches_python_word_casing() {
        assert_eq!(python_title("deep research"), "Deep Research");
        assert_eq!(python_title("worker_one"), "Worker_One");
        assert_eq!(python_title("数据 工人"), "数据 工人");
    }
}
