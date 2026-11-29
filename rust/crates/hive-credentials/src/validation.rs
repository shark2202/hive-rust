//! Credential validation models and bootstrap.
//!
//! Trace: DATA-09. Parity: `framework/credentials/validation.py`; reference
//! `go_hive/go-hive/internal/credentials/{bootstrap,agent_validation}.go`.
//!
//! Health checks (`check_credential_health`) are network/tool-layer behaviour
//! and are left to the tool integration crate; without a checker the statuses
//! keep `valid = None`, exactly like upstream when `aden_tools` is absent.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::catalog::{CredentialSpec, NamedSpec};
use crate::errors::{CredentialError, Result};
use crate::key_storage::{ADEN_ENV_VAR, CREDENTIAL_KEY_ENV_VAR, EnvVars, KeyStorage};
use crate::shell::{self, ShellType};
use crate::store::CredentialStore;
use hive_home::Home;

/// One graph node's credential-relevant surface (`node.tools` / `node.node_type`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialNode {
    pub tools: Vec<String>,
    pub node_type: Option<String>,
}

impl CredentialNode {
    pub fn new(tools: Vec<String>, node_type: Option<String>) -> Self {
        Self { tools, node_type }
    }
}

/// Status of one required credential after validation.
#[derive(Clone, Debug)]
pub struct CredentialStatus {
    pub credential_name: String,
    pub credential_id: String,
    pub env_var: String,
    pub description: String,
    pub help_url: String,
    pub api_key_instructions: String,
    pub tools: Vec<String>,
    pub node_types: Vec<String>,
    pub available: bool,
    /// `None` = not checked.
    pub valid: Option<bool>,
    pub validation_message: Option<String>,
    pub aden_supported: bool,
    pub direct_api_key_supported: bool,
    pub credential_key: String,
    /// Aden-only credential, `ADEN_API_KEY` set, integration missing.
    pub aden_not_connected: bool,
    /// Non-None when several providers can satisfy the same tool.
    pub alternative_group: Option<String>,
}

/// Result of validating all credentials required by an agent.
#[derive(Clone, Debug)]
pub struct CredentialValidationResult {
    pub credentials: Vec<CredentialStatus>,
    pub has_aden_key: bool,
}

impl CredentialValidationResult {
    /// Credentials that are missing, invalid, or Aden-not-connected. For an
    /// alternative group, only report failures when the whole group is
    /// unsatisfied.
    pub fn failed(&self) -> Vec<&CredentialStatus> {
        let mut alt_satisfied: BTreeMap<&str, bool> = BTreeMap::new();
        for status in &self.credentials {
            let Some(group) = status.alternative_group.as_deref() else {
                continue;
            };
            let entry = alt_satisfied.entry(group).or_insert(false);
            if status.available && status.valid != Some(false) {
                *entry = true;
            }
        }

        let mut failed = Vec::new();
        for status in &self.credentials {
            if let Some(group) = status.alternative_group.as_deref() {
                if alt_satisfied.get(group).copied().unwrap_or(false) {
                    continue;
                }
                if !status.available || status.valid == Some(false) {
                    failed.push(status);
                }
            } else if !status.available || status.valid == Some(false) {
                failed.push(status);
            }
        }
        failed
    }

    pub fn has_errors(&self) -> bool {
        !self.failed().is_empty()
    }

    /// Names that need (re-)collection, excluding Aden-not-connected.
    pub fn failed_cred_names(&self) -> Vec<String> {
        self.failed()
            .into_iter()
            .filter(|status| !status.aden_not_connected)
            .map(|status| status.credential_name.clone())
            .collect()
    }

    /// `format_error_message`: human-readable CLI/runner output.
    pub fn format_error_message(&self) -> String {
        let missing: Vec<&CredentialStatus> = self
            .credentials
            .iter()
            .filter(|status| !status.available && !status.aden_not_connected)
            .collect();
        let invalid: Vec<&CredentialStatus> = self
            .credentials
            .iter()
            .filter(|status| status.available && status.valid == Some(false))
            .collect();
        let aden_not_connected: Vec<&CredentialStatus> = self
            .credentials
            .iter()
            .filter(|status| status.aden_not_connected)
            .collect();

        let mut lines: Vec<String> = Vec::new();
        if !missing.is_empty() {
            lines.push("Missing credentials:\n".to_string());
            for status in &missing {
                let mut entry = format!("  {} for {}", status.env_var, status_label(status));
                if !status.help_url.is_empty() {
                    entry.push_str(&format!("\n    Get it at: {}", status.help_url));
                }
                lines.push(entry);
            }
        }
        if !invalid.is_empty() {
            if !missing.is_empty() {
                lines.push(String::new());
            }
            lines.push("Invalid or expired credentials:\n".to_string());
            for status in &invalid {
                let mut entry = format!(
                    "  {} for {} — {}",
                    status.env_var,
                    status_label(status),
                    status.validation_message.as_deref().unwrap_or("")
                );
                if !status.help_url.is_empty() {
                    entry.push_str(&format!("\n    Get a new key at: {}", status.help_url));
                }
                lines.push(entry);
            }
        }
        if !aden_not_connected.is_empty() {
            if !missing.is_empty() || !invalid.is_empty() {
                lines.push(String::new());
            }
            lines.push(
                "Aden integrations not connected (ADEN_API_KEY is set but OAuth tokens unavailable):\n"
                    .to_string(),
            );
            for status in &aden_not_connected {
                lines.push(format!(
                    "  {} for {}\n    Connect this integration at hive.adenhq.com first.",
                    status.env_var,
                    status_label(status)
                ));
            }
        }
        lines.push(
            "\nIf you've already set up credentials, restart your terminal to load them."
                .to_string(),
        );
        lines.join("\n")
    }
}

fn status_label(status: &CredentialStatus) -> String {
    if !status.tools.is_empty() {
        return status.tools.join(", ");
    }
    if !status.node_types.is_empty() {
        return format!("{} nodes", status.node_types.join(", "));
    }
    status.credential_name.clone()
}

/// Options for `validate_agent_credentials`.
#[derive(Clone, Copy, Debug)]
pub struct ValidationOptions {
    /// Run health checks where available (no checker is wired here, so
    /// statuses stay `valid = None`).
    pub verify: bool,
    /// Return `Err(CredentialValidationError)` when validation fails.
    pub raise_on_error: bool,
}

impl Default for ValidationOptions {
    fn default() -> Self {
        Self {
            verify: true,
            raise_on_error: true,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_status(
    spec: &CredentialSpec,
    cred_name: &str,
    affected_tools: Vec<String>,
    affected_node_types: Vec<String>,
    alternative_group: Option<String>,
    available: bool,
    has_aden_key: bool,
) -> CredentialStatus {
    let aden_not_connected =
        !available && has_aden_key && spec.aden_supported && !spec.direct_api_key_supported;
    CredentialStatus {
        credential_name: cred_name.to_string(),
        credential_id: spec.id_for(cred_name),
        env_var: spec.env_var.clone(),
        description: spec.description.clone(),
        help_url: spec.help_url.clone(),
        api_key_instructions: spec.api_key_instructions.clone(),
        tools: affected_tools,
        node_types: affected_node_types,
        available,
        valid: None,
        validation_message: None,
        aden_supported: spec.aden_supported,
        direct_api_key_supported: spec.direct_api_key_supported,
        credential_key: spec.credential_key.clone(),
        aden_not_connected,
        alternative_group,
    }
}

/// Check that a graph's required credentials are available.
///
/// Store construction (env-first composite with encrypted fallback) is the
/// caller's: pass the same `CredentialStore` the runtime uses.
pub fn validate_agent_credentials(
    nodes: &[CredentialNode],
    specs: &[NamedSpec],
    store: &CredentialStore,
    has_aden_key: bool,
    options: ValidationOptions,
) -> Result<CredentialValidationResult> {
    let _ = options.verify; // no health checker in this crate
    let spec_by_name: BTreeMap<&str, &NamedSpec> = specs
        .iter()
        .map(|named| (named.name.as_str(), named))
        .collect();

    let mut required_tools: BTreeSet<String> = BTreeSet::new();
    let mut node_types: BTreeSet<String> = BTreeSet::new();
    for node in nodes {
        required_tools.extend(node.tools.iter().cloned());
        if let Some(node_type) = &node.node_type {
            node_types.insert(node_type.clone());
        }
    }

    let mut tool_to_creds: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut node_type_to_cred: BTreeMap<String, String> = BTreeMap::new();
    for named in specs {
        for tool in &named.spec.tools {
            tool_to_creds
                .entry(tool.clone())
                .or_default()
                .push(named.name.clone());
        }
        for node_type in &named.spec.node_types {
            node_type_to_cred.insert(node_type.clone(), named.name.clone());
        }
    }

    let mut checked: BTreeSet<String> = BTreeSet::new();
    let mut all_credentials: Vec<CredentialStatus> = Vec::new();

    let affected_tools_for = |name: &str| -> Vec<String> {
        let Some(named) = spec_by_name.get(name) else {
            return Vec::new();
        };
        required_tools
            .iter()
            .filter(|tool| named.spec.tools.contains(tool))
            .cloned()
            .collect()
    };

    for tool_name in &required_tools {
        let Some(cred_names) = tool_to_creds.get(tool_name) else {
            continue;
        };
        let unchecked: Vec<&String> = cred_names
            .iter()
            .filter(|name| !checked.contains(*name))
            .collect();
        if unchecked.is_empty() {
            continue;
        }

        if unchecked.len() == 1 {
            let cred_name = unchecked[0];
            checked.insert(cred_name.clone());
            let Some(named) = spec_by_name.get(cred_name.as_str()) else {
                continue;
            };
            if !named.spec.required {
                continue;
            }
            let available = store.is_available(&named.spec.id_for(cred_name))?;
            all_credentials.push(build_status(
                &named.spec,
                cred_name,
                affected_tools_for(cred_name),
                Vec::new(),
                None,
                available,
                has_aden_key,
            ));
            continue;
        }

        // Multi-provider tool: satisfied by any available provider.
        let mut available_name = None;
        for cred_name in &unchecked {
            let Some(named) = spec_by_name.get(cred_name.as_str()) else {
                continue;
            };
            if store.is_available(&named.spec.id_for(cred_name))? {
                available_name = Some((*cred_name).clone());
                break;
            }
        }

        match available_name {
            Some(cred_name) => {
                checked.insert(cred_name.clone());
                let named = spec_by_name[cred_name.as_str()];
                all_credentials.push(build_status(
                    &named.spec,
                    &cred_name,
                    affected_tools_for(&cred_name),
                    Vec::new(),
                    None,
                    true,
                    has_aden_key,
                ));
            }
            None => {
                for cred_name in unchecked {
                    checked.insert(cred_name.clone());
                    let Some(named) = spec_by_name.get(cred_name.as_str()) else {
                        continue;
                    };
                    all_credentials.push(build_status(
                        &named.spec,
                        cred_name,
                        affected_tools_for(cred_name),
                        Vec::new(),
                        Some(tool_name.clone()),
                        false,
                        has_aden_key,
                    ));
                }
            }
        }
    }

    for node_type in &node_types {
        let Some(cred_name) = node_type_to_cred.get(node_type) else {
            continue;
        };
        if checked.contains(cred_name) {
            continue;
        }
        checked.insert(cred_name.clone());
        let Some(named) = spec_by_name.get(cred_name.as_str()) else {
            continue;
        };
        if !named.spec.required {
            continue;
        }
        let affected_types: Vec<String> = node_types
            .iter()
            .filter(|node_type| named.spec.node_types.contains(node_type))
            .cloned()
            .collect();
        let available = store.is_available(&named.spec.id_for(cred_name))?;
        all_credentials.push(build_status(
            &named.spec,
            cred_name,
            Vec::new(),
            affected_types,
            None,
            available,
            has_aden_key,
        ));
    }

    let result = CredentialValidationResult {
        credentials: all_credentials,
        has_aden_key,
    };
    if options.raise_on_error && result.has_errors() {
        return Err(CredentialError::Validation(result.format_error_message()));
    }
    Ok(result)
}

/// Return `(tools_to_drop, messages)` for failed non-MCP credentials.
pub fn compute_unavailable_tools(
    result: &CredentialValidationResult,
) -> (BTreeSet<String>, Vec<String>) {
    let mut drop = BTreeSet::new();
    let mut messages = Vec::new();
    for status in result.failed() {
        if status.tools.is_empty() {
            continue;
        }
        drop.extend(status.tools.iter().cloned());
        let reason = if status.aden_not_connected {
            "aden_not_connected"
        } else if status.available && status.valid == Some(false) {
            "invalid"
        } else {
            "missing"
        };
        let sample = status
            .tools
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if status.tools.len() > 6 {
            format!(" +{} more", status.tools.len() - 6)
        } else {
            String::new()
        };
        messages.push(format!(
            "{} ({reason}) → drops {} tool(s): {sample}{suffix}",
            status.env_var,
            status.tools.len()
        ));
    }
    (drop, messages)
}

/// Options for `ensure_credential_key_env`.
#[derive(Clone, Debug, Default)]
pub struct BootstrapOptions {
    /// Additional env vars to backfill from shell config.
    pub extra_env_vars: Vec<String>,
    /// Currently configured LLM env var to backfill.
    pub llm_env_var: Option<String>,
    /// Shell override (otherwise detected).
    pub shell: Option<ShellType>,
    /// User home override for rc-file lookup (tests, embedded runtimes).
    pub shell_home: Option<PathBuf>,
}

/// Load bootstrap credentials into the environment overlay.
///
/// Boot order matters: `HIVE_CREDENTIAL_KEY` first (the encrypted store needs
/// it), then `ADEN_API_KEY`, then shell-config backfill for the configured
/// tool/LLM variables.
pub fn ensure_credential_key_env(home: &Home, env: &mut EnvVars, options: &BootstrapOptions) {
    let storage =
        KeyStorage::new(home.clone()).with_shell_context(options.shell_home.clone(), options.shell);
    storage.load_credential_key(env);
    storage.load_aden_api_key(env);

    let shell = options.shell.unwrap_or_else(shell::detect_shell);
    let shell_home = options.shell_home.clone().or_else(shell::user_home);

    let mut names = options.extra_env_vars.clone();
    if let Some(llm_env_var) = &options.llm_env_var {
        names.push(llm_env_var.clone());
    }
    for name in names {
        if name.is_empty() || name == CREDENTIAL_KEY_ENV_VAR || name == ADEN_ENV_VAR {
            continue;
        }
        if env.get_non_empty(&name).is_some() {
            continue;
        }
        let Some(shell_home) = shell_home.as_deref() else {
            continue;
        };
        let (found, value) = shell::check_env_var_in_shell_config(shell_home, &name, shell);
        if found && !value.is_empty() {
            env.set(name, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::CredentialSpec;

    fn status(
        name: &str,
        available: bool,
        valid: Option<bool>,
        group: Option<&str>,
        aden_not_connected: bool,
        tools: &[&str],
    ) -> CredentialStatus {
        CredentialStatus {
            credential_name: name.to_string(),
            credential_id: name.to_string(),
            env_var: format!("{}_API_KEY", name.to_uppercase()),
            description: String::new(),
            help_url: String::new(),
            api_key_instructions: String::new(),
            tools: tools.iter().map(|tool| (*tool).to_string()).collect(),
            node_types: Vec::new(),
            available,
            valid,
            validation_message: valid.filter(|valid| !valid).map(|_| "bad key".to_string()),
            aden_supported: false,
            direct_api_key_supported: false,
            credential_key: "api_key".into(),
            aden_not_connected,
            alternative_group: group.map(str::to_string),
        }
    }

    fn spec(name: &str, tools: &[&str], node_types: &[&str]) -> NamedSpec {
        NamedSpec::new(
            name,
            CredentialSpec {
                env_var: format!("{}_API_KEY", name.to_uppercase()),
                tools: tools.iter().map(|tool| (*tool).to_string()).collect(),
                node_types: node_types
                    .iter()
                    .map(|node_type| (*node_type).to_string())
                    .collect(),
                credential_key: "api_key".into(),
                ..CredentialSpec::default()
            },
        )
    }

    fn store_with(ids: &[&str]) -> CredentialStore {
        let mut credentials = BTreeMap::new();
        for id in ids {
            credentials.insert(
                (*id).to_string(),
                BTreeMap::from([("api_key".to_string(), "value".to_string())]),
            );
        }
        CredentialStore::for_testing(&credentials)
    }

    // Parity: validation.py CredentialValidationResult.failed alternative groups
    #[test]
    fn failed_groups_only_fail_when_all_members_fail() {
        let result = CredentialValidationResult {
            credentials: vec![
                status(
                    "resend",
                    false,
                    None,
                    Some("send_email"),
                    false,
                    &["send_email"],
                ),
                status(
                    "google",
                    true,
                    None,
                    Some("send_email"),
                    false,
                    &["send_email"],
                ),
                status("brave", false, None, None, false, &["search"]),
                status("slack", true, Some(false), None, false, &["post"]),
            ],
            has_aden_key: false,
        };
        let failed: Vec<&str> = result
            .failed()
            .into_iter()
            .map(|status| status.credential_name.as_str())
            .collect();
        assert_eq!(failed, ["brave", "slack"]);
        assert!(result.has_errors());
        assert_eq!(result.failed_cred_names(), ["brave", "slack"]);
    }

    // Parity: validation.py format_error_message (missing / invalid / aden-not-connected)
    #[test]
    fn formats_error_message_sections() {
        let mut missing = status("brave", false, None, None, false, &["search"]);
        missing.help_url = "https://example.com/brave".into();
        let invalid = status("slack", true, Some(false), None, false, &["post"]);
        let mut aden = status("gmail", false, None, None, true, &["send"]);
        aden.aden_supported = true;
        let result = CredentialValidationResult {
            credentials: vec![missing, invalid, aden],
            has_aden_key: true,
        };

        let message = result.format_error_message();
        assert!(message.contains("Missing credentials:\n\n  BRAVE_API_KEY for search"));
        assert!(message.contains("Get it at: https://example.com/brave"));
        assert!(message.contains("Invalid or expired credentials:"));
        assert!(message.contains("SLACK_API_KEY for post — bad key"));
        assert!(message.contains("Aden integrations not connected"));
        assert!(message.contains("GMAIL_API_KEY for send"));
        assert!(message.contains("Connect this integration at hive.adenhq.com first."));
        assert!(message.ends_with(
            "If you've already set up credentials, restart your terminal to load them."
        ));
        // Aden-not-connected is a failure but is excluded from collection names.
        assert_eq!(result.failed_cred_names(), ["brave", "slack"]);
    }

    // Parity: validation.py validate_agent_credentials presence phase
    #[test]
    fn validates_tool_and_node_type_credentials() {
        let specs = [
            spec("brave", &["search"], &[]),
            spec("anthropic", &[], &["llm"]),
            spec("optional", &["rare_tool"], &[]),
        ];
        let mut optional = specs[2].clone();
        optional.spec.required = false;
        let specs = [specs[0].clone(), specs[1].clone(), optional];

        let nodes = vec![
            CredentialNode::new(vec!["search".into()], None),
            CredentialNode::new(Vec::new(), Some("llm".into())),
            CredentialNode::new(vec!["rare_tool".into()], None),
        ];

        let result = validate_agent_credentials(
            &nodes,
            &specs,
            &store_with(&["brave", "anthropic"]),
            false,
            ValidationOptions {
                verify: true,
                raise_on_error: false,
            },
        )
        .unwrap();
        assert_eq!(result.credentials.len(), 2);
        assert!(result.credentials.iter().all(|status| status.available));
        assert!(
            result
                .credentials
                .iter()
                .all(|status| status.valid.is_none())
        );
        assert!(!result.has_errors());
        // The optional spec is marked checked but produces no status.
        assert!(
            !result
                .credentials
                .iter()
                .any(|status| status.credential_name == "optional")
        );

        let error = validate_agent_credentials(
            &nodes,
            &specs,
            &store_with(&[]),
            false,
            ValidationOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(error, CredentialError::Validation(ref message)
            if message.contains("Missing credentials:")));
    }

    // Parity: validation.py multi-provider tools (any available member wins)
    #[test]
    fn multi_provider_tools_use_alternative_groups() {
        let specs = vec![
            spec("resend", &["send_email"], &[]),
            spec("google", &["send_email"], &[]),
        ];
        let nodes = vec![CredentialNode::new(vec!["send_email".into()], None)];

        let satisfied = validate_agent_credentials(
            &nodes,
            &specs,
            &store_with(&["google"]),
            false,
            ValidationOptions::default(),
        )
        .unwrap();
        assert_eq!(satisfied.credentials.len(), 1);
        assert_eq!(satisfied.credentials[0].credential_name, "google");
        assert!(satisfied.credentials[0].available);
        assert!(satisfied.credentials[0].alternative_group.is_none());
        assert!(!satisfied.has_errors());

        let missing = validate_agent_credentials(
            &nodes,
            &specs,
            &store_with(&[]),
            false,
            ValidationOptions {
                verify: false,
                raise_on_error: false,
            },
        )
        .unwrap();
        assert_eq!(missing.credentials.len(), 2);
        assert!(
            missing
                .credentials
                .iter()
                .all(|status| status.alternative_group.as_deref() == Some("send_email"))
        );
        let failed: Vec<&str> = missing
            .failed()
            .into_iter()
            .map(|status| status.credential_name.as_str())
            .collect();
        assert_eq!(failed, ["resend", "google"]);
    }

    // Parity: validation.py Aden-not-connected classification
    #[test]
    fn aden_only_missing_credentials_are_marked_not_connected() {
        let mut named = spec("gmail", &["send"], &[]);
        named.spec.aden_supported = true;
        named.spec.direct_api_key_supported = false;
        let nodes = vec![CredentialNode::new(vec!["send".into()], None)];

        let result = validate_agent_credentials(
            &nodes,
            &[named],
            &store_with(&[]),
            true,
            ValidationOptions {
                verify: false,
                raise_on_error: false,
            },
        )
        .unwrap();
        assert!(result.credentials[0].aden_not_connected);
        assert!(result.failed().len() == 1);
        assert!(result.failed_cred_names().is_empty());
        assert!(
            result
                .format_error_message()
                .contains("Aden integrations not connected")
        );
    }

    // Parity: validation.py compute_unavailable_tools
    #[test]
    fn computes_tools_to_drop_with_messages() {
        let result = CredentialValidationResult {
            credentials: vec![
                status(
                    "brave",
                    false,
                    None,
                    None,
                    false,
                    &[
                        "search", "news", "images", "maps", "videos", "local", "extra",
                    ],
                ),
                status("slack", true, Some(false), None, false, &["post"]),
                status("no_tools", false, None, None, false, &[]),
            ],
            has_aden_key: false,
        };
        let (drop, messages) = compute_unavailable_tools(&result);
        assert_eq!(drop.len(), 8);
        assert!(drop.contains("search"));
        assert!(drop.contains("post"));
        assert!(!drop.contains("no_tools"));
        assert_eq!(messages.len(), 2);
        assert!(messages[0].starts_with("BRAVE_API_KEY (missing) → drops 7 tool(s):"));
        assert!(messages[0].ends_with(" +1 more"));
        assert_eq!(
            messages[1],
            "SLACK_API_KEY (invalid) → drops 1 tool(s): post"
        );
    }

    // Parity-exempt: label fallback to node types (validation.py::_label).
    #[test]
    fn status_label_prefers_tools_then_node_types() {
        let mut status = status("cred", true, None, None, false, &[]);
        assert_eq!(status_label(&status), "cred");
        status.node_types = vec!["llm".into(), "embed".into()];
        assert_eq!(status_label(&status), "llm, embed nodes");
        status.tools = vec!["search".into()];
        assert_eq!(status_label(&status), "search");
    }

    // Parity: validation.py ensure_credential_key_env (boot order and shell backfill)
    #[test]
    fn bootstrap_loads_keys_and_backfills_shell_vars() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive-home"));
        let shell_home = tempfile::tempdir().unwrap();
        std::fs::write(
            shell_home.path().join(".zshrc"),
            "export HIVE_CREDENTIAL_KEY=\"shell-key\"\nexport EXTRA_KEY=\"extra\"\nexport LLM_KEY='llm'\n",
        )
        .unwrap();

        let mut env = EnvVars::default();
        ensure_credential_key_env(
            &home,
            &mut env,
            &BootstrapOptions {
                extra_env_vars: vec!["EXTRA_KEY".into(), CREDENTIAL_KEY_ENV_VAR.into()],
                llm_env_var: Some("LLM_KEY".into()),
                shell: Some(ShellType::Zsh),
                shell_home: Some(shell_home.path().to_path_buf()),
            },
        );
        assert_eq!(env.get(CREDENTIAL_KEY_ENV_VAR), Some("shell-key"));
        assert_eq!(env.get("EXTRA_KEY"), Some("extra"));
        assert_eq!(env.get("LLM_KEY"), Some("llm"));
        assert!(home.secrets_dir().join("credential_key").is_file());
    }

    // Parity: ensure_credential_key_env never overrides an already-set value.
    #[test]
    fn bootstrap_does_not_override_existing_env() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive-home"));
        let shell_home = tempfile::tempdir().unwrap();
        std::fs::write(
            shell_home.path().join(".zshrc"),
            "export EXTRA_KEY=\"from-shell\"\n",
        )
        .unwrap();

        let mut env = EnvVars::default();
        env.set("EXTRA_KEY", "already-set");
        ensure_credential_key_env(
            &home,
            &mut env,
            &BootstrapOptions {
                extra_env_vars: vec!["EXTRA_KEY".into()],
                llm_env_var: None,
                shell: Some(ShellType::Zsh),
                shell_home: Some(shell_home.path().to_path_buf()),
            },
        );
        assert_eq!(env.get("EXTRA_KEY"), Some("already-set"));
    }
}
