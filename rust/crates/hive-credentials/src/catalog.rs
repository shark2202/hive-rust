//! Read-only account/provider metadata for `hive-cred browse` / `inspect`.
//!
//! Trace: DATA-09. Parity: `framework/credentials/catalog.py`; reference
//! `go_hive/go-hive/internal/credentials/catalog.go`. Values are never
//! returned here: only provider names, aliases, identities, key *names* and
//! credential type.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::store::CredentialStore;

/// Maximum number of connectable providers in one browse response.
pub const MAX_BROWSE_PROVIDERS: usize = 40;

/// One account dict (`provider`/`credential_id`/`alias`/`identity`/...).
pub type Account = Map<String, Value>;

/// One `aden_tools.credentials.CREDENTIAL_SPECS` entry (explicit registry per
/// ADR-006; the Python module imports this from `aden_tools`).
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct CredentialSpec {
    #[serde(default)]
    pub credential_id: Option<String>,
    #[serde(default)]
    pub aden_provider_name: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub env_var: String,
    #[serde(default)]
    pub help_url: String,
    #[serde(default)]
    pub api_key_instructions: String,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub node_types: Vec<String>,
    #[serde(default)]
    pub aden_supported: bool,
    #[serde(default)]
    pub direct_api_key_supported: bool,
    #[serde(default)]
    pub credential_key: String,
    #[serde(default)]
    pub health_check_endpoint: Option<String>,
    #[serde(default)]
    pub health_check_method: Option<String>,
    #[serde(default)]
    pub credential_group: Option<String>,
    #[serde(default = "default_required")]
    pub required: bool,
}

fn default_required() -> bool {
    true
}

impl Default for CredentialSpec {
    fn default() -> Self {
        Self {
            credential_id: None,
            aden_provider_name: None,
            description: String::new(),
            env_var: String::new(),
            help_url: String::new(),
            api_key_instructions: String::new(),
            tools: Vec::new(),
            node_types: Vec::new(),
            aden_supported: false,
            direct_api_key_supported: false,
            credential_key: String::new(),
            health_check_endpoint: None,
            health_check_method: None,
            credential_group: None,
            required: true,
        }
    }
}

impl CredentialSpec {
    /// `spec.credential_id or name`.
    pub fn id_for(&self, name: &str) -> String {
        self.credential_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| name.to_string())
    }
}

/// A named spec (`CREDENTIAL_SPECS` is `dict[name, spec]`).
#[derive(Clone, Debug)]
pub struct NamedSpec {
    pub name: String,
    pub spec: CredentialSpec,
}

impl NamedSpec {
    pub fn new(name: impl Into<String>, spec: CredentialSpec) -> Self {
        Self {
            name: name.into(),
            spec,
        }
    }
}

/// The adapter surface catalog functions need.
pub trait CatalogAdapter {
    fn store(&self) -> Option<&CredentialStore>;
    fn all_account_info(&self) -> Vec<Account>;
}

/// Python truthiness for account values.
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)` for JSON scalars.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(flag) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn trimmed(value: &Value) -> String {
    py_str(value).trim().to_string()
}

/// `account_provider(acct)`.
pub fn account_provider(account: &Account) -> String {
    for field in ["provider", "credential_id"] {
        if let Some(value) = account.get(field)
            && py_truthy(value)
        {
            return trimmed(value);
        }
    }
    String::new()
}

fn account_alias(account: &Account, default_alias: &str) -> String {
    match account.get("alias") {
        Some(value) if py_truthy(value) => py_str(value),
        _ => default_alias.to_string(),
    }
}

fn format_identity(identity: Option<&Value>) -> String {
    let Some(Value::Object(identity)) = identity else {
        return String::new();
    };
    // Sorted keys keep output deterministic (R-012).
    let mut parts = Vec::new();
    let mut keys: Vec<&String> = identity.keys().collect();
    keys.sort();
    for key in keys {
        let value = &identity[key];
        if py_truthy(value) {
            parts.push(py_str(value));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}

/// `format_account_line(acct, include_provider, include_status, default_alias)`.
pub fn format_account_line(
    account: &Account,
    include_provider: bool,
    include_status: bool,
    default_alias: &str,
) -> String {
    let provider = if include_provider {
        format!("{} ", account_provider(account))
    } else {
        String::new()
    };
    let alias = account_alias(account, default_alias);
    let source = account
        .get("source")
        .cloned()
        .unwrap_or(Value::String("aden".into()));
    let tag = if source == Value::String("local".into()) {
        " [local]"
    } else {
        ""
    };
    let status_tag = if include_status {
        match account.get("status") {
            Some(status) if py_truthy(status) && py_str(status) != "active" => {
                format!(" — {}", py_str(status))
            }
            _ => String::new(),
        }
    } else {
        String::new()
    };
    format!(
        "- {provider}\"{alias}\"{}{tag}{status_tag}",
        format_identity(account.get("identity"))
    )
}

/// One connected account in the JSON response (whitelisted keys only).
#[derive(Clone, Debug, Serialize)]
pub struct PublicAccount {
    pub provider: String,
    pub alias: String,
    pub identity: Option<Value>,
    pub source: Value,
    pub status: Value,
}

impl PublicAccount {
    fn from_account(account: &Account) -> Self {
        Self {
            provider: account_provider(account),
            alias: account_alias(account, "default"),
            identity: match account.get("identity") {
                Some(value @ Value::Object(_)) => Some(value.clone()),
                _ => None,
            },
            source: account
                .get("source")
                .cloned()
                .unwrap_or(Value::String("aden".into())),
            status: match account.get("status") {
                Some(value) if py_truthy(value) => value.clone(),
                _ => Value::String("active".into()),
            },
        }
    }

    /// Account dict accepted by `format_account_line`.
    pub fn to_account(&self) -> Account {
        let mut account = Account::new();
        account.insert("provider".into(), Value::String(self.provider.clone()));
        account.insert("alias".into(), Value::String(self.alias.clone()));
        account.insert(
            "identity".into(),
            self.identity.clone().unwrap_or(Value::Null),
        );
        account.insert("source".into(), self.source.clone());
        account.insert("status".into(), self.status.clone());
        account
    }
}

/// One connectable provider entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Connectable {
    pub credential_id: String,
    pub description: String,
}

/// `catalog.browse` result.
#[derive(Clone, Debug, Serialize)]
pub struct BrowseResult {
    pub ok: bool,
    pub connected: Vec<PublicAccount>,
    pub connectable: Vec<Connectable>,
    pub connectable_truncated: usize,
}

/// Connected accounts + connectable providers, filtered by `query`.
pub fn browse(
    adapter: Option<&dyn CatalogAdapter>,
    query: Option<&str>,
    specs: &[NamedSpec],
) -> BrowseResult {
    let accounts = adapter
        .map(CatalogAdapter::all_account_info)
        .unwrap_or_default();
    let query = query.unwrap_or("").trim().to_lowercase();

    let connected_providers: BTreeSet<String> = accounts.iter().map(account_provider).collect();
    let shown: Vec<&Account> = accounts
        .iter()
        .filter(|account| {
            query.is_empty()
                || format_account_line(account, true, true, "default")
                    .to_lowercase()
                    .contains(&query)
        })
        .collect();

    let mut connectable = Vec::new();
    for named in specs {
        let credential_id = named.spec.id_for(&named.name);
        let provider = named
            .spec
            .aden_provider_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| credential_id.clone());
        if connected_providers.contains(&provider) || connected_providers.contains(&credential_id) {
            continue;
        }
        let description = named.spec.description.clone();
        if !query.is_empty()
            && !format!("{credential_id} {description}")
                .to_lowercase()
                .contains(&query)
        {
            continue;
        }
        connectable.push(Connectable {
            credential_id,
            description,
        });
    }
    connectable.sort_by(|left, right| left.credential_id.cmp(&right.credential_id));

    let truncated = connectable.len().saturating_sub(MAX_BROWSE_PROVIDERS);
    connectable.truncate(MAX_BROWSE_PROVIDERS);

    BrowseResult {
        ok: true,
        connected: shown.into_iter().map(PublicAccount::from_account).collect(),
        connectable,
        connectable_truncated: truncated,
    }
}

/// `render_browse`.
pub fn render_browse(result: &BrowseResult) -> String {
    let mut lines = vec!["# Available credentials".to_string(), String::new()];
    if result.connected.is_empty() {
        lines.push("No credentials are connected yet.".to_string());
        lines.push(String::new());
    } else {
        lines.push("Connected (usable now via account=<alias>):".to_string());
        lines.extend(
            result
                .connected
                .iter()
                .map(|account| format_account_line(&account.to_account(), true, true, "default")),
        );
        lines.push(String::new());
    }
    if !result.connectable.is_empty() {
        lines.push(
            "Connectable providers (ask the user to connect one with the credentials tool, action=collect):"
                .to_string(),
        );
        for connectable in &result.connectable {
            let line = format!(
                "- {} — {}",
                connectable.credential_id, connectable.description
            );
            lines.push(line.trim_end_matches(" —").to_string());
        }
        if result.connectable_truncated > 0 {
            lines.push(format!(
                "… and {} more (pass a query to filter).",
                result.connectable_truncated
            ));
        }
        lines.push(String::new());
    }
    lines.push(
        "`hive-cred inspect <id> --account <alias>` for details; `hive-cred token <id> --account <alias>` for a fresh value."
            .to_string(),
    );
    lines.join("\n")
}

/// `catalog.inspect` result.
#[derive(Clone, Debug, Serialize)]
pub struct InspectResult {
    pub ok: bool,
    pub credential_id: String,
    pub account: Option<String>,
    pub accounts: Vec<PublicAccount>,
    pub keys: Vec<String>,
    #[serde(rename = "type")]
    pub credential_type: Option<String>,
}

/// Metadata for one credential: accounts, key names, type. No values.
pub fn inspect(
    adapter: Option<&dyn CatalogAdapter>,
    credential_id: &str,
    account: &str,
) -> InspectResult {
    let accounts = adapter
        .map(CatalogAdapter::all_account_info)
        .unwrap_or_default();
    let mut filtered: Vec<&Account> = accounts
        .iter()
        .filter(|entry| {
            account_provider(entry) == credential_id
                || entry
                    .get("credential_id")
                    .is_some_and(|value| value.as_str().is_some_and(|text| text == credential_id))
        })
        .collect();
    if !account.is_empty() {
        filtered.retain(|entry| account_alias(entry, "default") == account);
    }

    let mut keys = Vec::new();
    let mut credential_type = None;
    if let Some(store) = adapter.and_then(CatalogAdapter::store)
        && let Ok(Some(credential)) = store.get_credential(credential_id, false)
    {
        keys = credential
            .keys
            .names()
            .filter(|name| !name.starts_with('_'))
            .cloned()
            .collect();
        keys.sort();
        credential_type = Some(credential.credential_type.to_string());
    }

    InspectResult {
        ok: true,
        credential_id: credential_id.to_string(),
        account: if account.is_empty() {
            None
        } else {
            Some(account.to_string())
        },
        accounts: filtered
            .into_iter()
            .map(PublicAccount::from_account)
            .collect(),
        keys,
        credential_type,
    }
}

/// `render_inspect`.
pub fn render_inspect(result: &InspectResult) -> String {
    let mut out = vec![match &result.account {
        Some(account) => format!("# {} (account \"{account}\")", result.credential_id),
        None => format!("# {}", result.credential_id),
    }];
    if result.accounts.is_empty() {
        out.push("No connected account found for this id.".to_string());
    } else {
        out.push("Accounts:".to_string());
        out.extend(
            result
                .accounts
                .iter()
                .map(|account| format_account_line(&account.to_account(), true, true, "default")),
        );
    }
    if !result.keys.is_empty() {
        out.push(format!("Keys: {}", result.keys.join(", ")));
    }
    if let Some(credential_type) = &result.credential_type
        && !credential_type.is_empty()
    {
        out.push(format!("Type: {credential_type}"));
    }
    out.push(String::new());
    out.push(
        "To use it, pass account=<alias> to the relevant tool. Need the raw value in a script? `hive-cred token` fetches a fresh one at call time."
            .to_string(),
    );
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CredentialObject;
    use crate::store::CredentialStore;
    use serde_json::json;

    struct FakeAdapter {
        store: CredentialStore,
        accounts: Vec<Account>,
    }

    impl CatalogAdapter for FakeAdapter {
        fn store(&self) -> Option<&CredentialStore> {
            Some(&self.store)
        }

        fn all_account_info(&self) -> Vec<Account> {
            self.accounts.clone()
        }
    }

    fn account(provider: &str, alias: &str, email: Option<&str>, source: &str) -> Account {
        let mut account = Account::new();
        account.insert("provider".into(), json!(provider));
        account.insert("alias".into(), json!(alias));
        if let Some(email) = email {
            account.insert("identity".into(), json!({"email": email}));
        }
        account.insert("source".into(), json!(source));
        account
    }

    fn spec(name: &str, credential_id: Option<&str>, description: &str) -> NamedSpec {
        NamedSpec::new(
            name,
            CredentialSpec {
                credential_id: credential_id.map(str::to_string),
                description: description.to_string(),
                ..CredentialSpec::default()
            },
        )
    }

    fn adapter() -> FakeAdapter {
        let mut credential = CredentialObject::new("brave_search");
        credential.set_key("api_key", "secret", None, None);
        credential.set_key("_alias", "hidden", None, None);
        let store = CredentialStore::for_testing(&{
            let mut credentials = std::collections::BTreeMap::new();
            credentials.insert(
                "brave_search".to_string(),
                std::collections::BTreeMap::from([("api_key".to_string(), "secret".to_string())]),
            );
            credentials
        });
        store.save_credential(&credential).unwrap();
        FakeAdapter {
            store,
            accounts: vec![
                account("google", "work", Some("work@example.com"), "aden"),
                account("slack", "team", None, "local"),
            ],
        }
    }

    // Parity: catalog.py::browse (connected + connectable, query filter, sort,
    // truncation, whitelisted account shape)
    #[test]
    fn browse_filters_and_sorts() {
        let adapter = adapter();
        let specs = vec![
            spec("github", None, "GitHub"),
            spec("brave", Some("brave_search"), "Brave search"),
            spec("google", Some("google"), "Already connected"),
        ];

        let result = browse(Some(&adapter), None, &specs);
        assert!(result.ok);
        assert_eq!(result.connected.len(), 2);
        assert_eq!(result.connected[0].provider, "google");
        assert_eq!(result.connected[0].alias, "work");
        assert_eq!(
            result.connected[0].identity,
            Some(json!({"email": "work@example.com"}))
        );
        assert_eq!(result.connected[1].source, json!("local"));
        assert_eq!(
            result.connectable,
            [
                Connectable {
                    credential_id: "brave_search".into(),
                    description: "Brave search".into()
                },
                Connectable {
                    credential_id: "github".into(),
                    description: "GitHub".into()
                }
            ]
        );
        assert_eq!(result.connectable_truncated, 0);

        let filtered = browse(Some(&adapter), Some("brave"), &specs);
        // Connected accounts are filtered by the same query over their
        // rendered line; neither account line mentions "brave".
        assert_eq!(filtered.connected.len(), 0);
        assert_eq!(filtered.connectable.len(), 1);
        assert_eq!(filtered.connectable[0].credential_id, "brave_search");

        let connected_filter = browse(Some(&adapter), Some("work@example"), &specs);
        assert_eq!(connected_filter.connected.len(), 1);
        assert_eq!(connected_filter.connected[0].alias, "work");
        assert!(connected_filter.connectable.is_empty());

        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["connected"][0]["provider"], "google");
        assert_eq!(json["connectable"][0]["credential_id"], "brave_search");
    }

    // Parity: catalog.py::browse truncation at MAX_BROWSE_PROVIDERS.
    #[test]
    fn browse_truncates_connectable_providers() {
        let specs: Vec<NamedSpec> = (0..45)
            .map(|index| spec(&format!("provider-{index:02}"), None, ""))
            .collect();
        let result = browse(None, None, &specs);
        assert_eq!(result.connectable.len(), MAX_BROWSE_PROVIDERS);
        assert_eq!(result.connectable_truncated, 5);
        assert_eq!(result.connectable[0].credential_id, "provider-00");
        assert!(result.connected.is_empty());
    }

    // Parity: catalog.py::render_browse
    #[test]
    fn renders_browse_text() {
        let adapter = adapter();
        let specs = vec![spec("github", None, "GitHub"), spec("resend", None, "")];
        let text = render_browse(&browse(Some(&adapter), None, &specs));
        assert!(text.starts_with("# Available credentials\n\n"));
        assert!(text.contains(
            "Connected (usable now via account=<alias>):\n- google \"work\" (work@example.com)"
        ));
        assert!(text.contains("- slack \"team\" [local]"));
        assert!(text.contains("- github — GitHub"));
        assert!(text.contains("- resend"));
        assert!(text.contains("`hive-cred inspect <id> --account <alias>`"));

        let empty = render_browse(&browse(None, None, &[]));
        assert!(empty.contains("No credentials are connected yet."));
    }

    // Parity: catalog.py::inspect (key names only, sorted, underscores hidden)
    #[test]
    fn inspect_returns_key_names_and_type_without_values() {
        let adapter = adapter();
        let result = inspect(Some(&adapter), "brave_search", "");
        assert!(result.ok);
        assert_eq!(result.credential_id, "brave_search");
        assert_eq!(result.account, None);
        assert!(result.accounts.is_empty());
        assert_eq!(result.keys, ["api_key"]);
        assert_eq!(result.credential_type.as_deref(), Some("api_key"));

        let google = inspect(Some(&adapter), "google", "work");
        assert_eq!(google.account.as_deref(), Some("work"));
        assert_eq!(google.accounts.len(), 1);
        assert_eq!(google.accounts[0].provider, "google");

        let missing = inspect(Some(&adapter), "nope", "");
        assert!(missing.keys.is_empty());
        assert!(missing.credential_type.is_none());
        let json = serde_json::to_value(&result).unwrap();
        assert!(!json.to_string().contains("secret"));
        assert_eq!(json["keys"][0], "api_key");
        assert_eq!(json["type"], "api_key");
    }

    // Parity: catalog.py::render_inspect
    #[test]
    fn renders_inspect_text() {
        let adapter = adapter();
        let text = render_inspect(&inspect(Some(&adapter), "brave_search", ""));
        assert!(text.starts_with("# brave_search\n"));
        assert!(text.contains("No connected account found for this id."));
        assert!(text.contains("Keys: api_key"));
        assert!(text.contains("Type: api_key"));

        let account_text = render_inspect(&inspect(Some(&adapter), "google", "work"));
        assert!(account_text.contains("# google (account \"work\")"));
        assert!(account_text.contains("Accounts:\n- google \"work\" (work@example.com)"));
    }

    // Parity-exempt: format helpers are covered indirectly upstream.
    #[test]
    fn format_helpers_and_account_provider_fallback() {
        assert_eq!(
            account_provider(&account("google", "w", None, "aden")),
            "google"
        );
        let mut by_id = Account::new();
        by_id.insert("credential_id".into(), json!("brave"));
        assert_eq!(account_provider(&by_id), "brave");
        assert_eq!(account_provider(&Account::new()), "");

        assert_eq!(
            format_account_line(
                &account("google", "work", None, "aden"),
                true,
                true,
                "default"
            ),
            "- google \"work\""
        );
        assert_eq!(
            format_account_line(&account("", "", None, "aden"), true, true, "default"),
            "-  \"default\""
        );

        let mut status = account("google", "work", None, "aden");
        status.insert("status".into(), json!("failed"));
        assert!(format_account_line(&status, true, true, "default").ends_with(" — failed"));
        assert!(!format_account_line(&status, true, false, "default").contains("failed"));

        let identity = json!({"email": "a@example.com", "workspace": "acme"});
        assert_eq!(format_identity(Some(&identity)), " (a@example.com, acme)");
        assert_eq!(format_identity(Some(&json!("nope"))), "");
        assert_eq!(format_identity(None), "");
        assert!(py_truthy(&json!([1])));
        assert!(!py_truthy(&json!(0)));
        assert_eq!(py_str(&json!(true)), "True");
    }

    // Parity-exempt: Python str(dict) differs; the JSON fallback is Rust-only.
    #[test]
    fn py_str_handles_non_ascii_scalars() {
        assert_eq!(py_str(&json!("密钥")), "密钥");
        assert_eq!(py_str(&json!(12.5)), "12.5");
        assert_eq!(py_str(&Value::Null), "");
    }
}
