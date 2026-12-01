//! Agent-driven sender setup: save what can be saved, hand off the rest.
//!
//! Trace: TOOL-07 (GAP-05). Upstream:
//! `tools/src/aden_tools/senders/setup.py`. Reference:
//! `go_hive/go-hive/internal/senders/sender.go` (provider normalization and
//! deep-link helpers).
//!
//! `sendgrid`/`mailjet` need only an API key, so the agent can create them
//! itself. `google`/`hubspot` need OAuth consent and bind to an already
//! connected integration when one matches. Anything else degrades into a
//! `hive://senders/add` deep link that opens the desktop form pre-filled; a
//! failed save is a handoff, never a dead end.
//!
//! The cloud's `validate` only proves the credential works, not that
//! `from_email` may send, so API-key senders additionally report
//! `from_verified` from the provider's verified-sender list.

use serde_json::{Map, Value};

use crate::pyjson;
use crate::registry::{IntegrationInfo, SenderRegistry};

/// Provider → auth type (`_AUTH_TYPE_BY_PROVIDER`).
pub fn auth_type(provider: &str) -> &'static str {
    match provider {
        "google" | "hubspot" => "oauth",
        "mailjet" | "sendgrid" | "smtp" => "api_key",
        _ => "",
    }
}

/// `normalize_provider`: map a pasted label/host to a modelled provider.
///
/// An unrecognized *hostname* (has a dot, no space, no `@`) is a generic
/// mailbox (`smtp`), which is what lets an arbitrary pasted mail host configure
/// itself.
pub fn normalize_provider(provider: &str) -> Option<&'static str> {
    let key = provider.trim().to_lowercase();
    let alias = match key.as_str() {
        "google" | "gmail" => Some("google"),
        "hubspot" => Some("hubspot"),
        "sendgrid" | "smtp.sendgrid.net" => Some("sendgrid"),
        "mailjet" | "in-v3.mailjet.com" => Some("mailjet"),
        "smtp" | "imap" | "mailbox" => Some("smtp"),
        _ => None,
    };
    if alias.is_some() {
        return alias;
    }
    if key.contains('.') && !key.contains(' ') && !key.contains('@') {
        return Some("smtp");
    }
    None
}

/// `default_imap_host`: the inbox host paired with an SMTP host, if known.
pub fn default_imap_host(smtp_host: &str) -> Option<String> {
    let host = smtp_host.trim().to_lowercase();
    let known = match host.as_str() {
        "smtp.gmail.com" => Some("imap.gmail.com"),
        "smtp.office365.com" => Some("outlook.office365.com"),
        "smtp.mail.yahoo.com" => Some("imap.mail.yahoo.com"),
        "smtp.zoho.com" => Some("imap.zoho.com"),
        "smtp.fastmail.com" => Some("imap.fastmail.com"),
        _ => None,
    };
    if let Some(known) = known {
        return Some(known.to_string());
    }
    host.strip_prefix("smtp.")
        .map(|rest| format!("imap.{rest}"))
}

fn quote_plus(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `handoff_url`: `hive://senders/add?provider=...&...`, skipping empty fields.
pub fn handoff_url(
    provider: &str,
    from_email: &str,
    name: &str,
    from_name: &str,
    reason: &str,
) -> String {
    let params = [
        ("provider", provider),
        ("from_email", from_email),
        ("name", name),
        ("from_name", from_name),
        ("reason", reason),
    ];
    let encoded: Vec<String> = params
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect();
    if encoded.is_empty() {
        "hive://senders/add".to_string()
    } else {
        format!("hive://senders/add?{}", encoded.join("&"))
    }
}

/// Keyword arguments for [`setup_sender`] (upstream keyword-only parameters).
#[derive(Clone, Debug)]
pub struct SetupOptions {
    /// Pasted provider label or SMTP host.
    pub provider: String,
    /// From address.
    pub from_email: String,
    /// Sender display name.
    pub name: String,
    /// Optional From display name.
    pub from_name: String,
    /// SendGrid/Mailjet API key.
    pub api_key: String,
    /// Mailjet secret key.
    pub secret_key: String,
    /// Existing OAuth integration id.
    pub integration_id: String,
    /// SMTP host.
    pub smtp_host: String,
    /// SMTP port (0 -> 587).
    pub smtp_port: i64,
    /// SMTP username (empty -> from_email).
    pub username: String,
    /// SMTP password / app password.
    pub password: String,
    /// IMAP host (empty -> inferred from the SMTP host when known).
    pub imap_host: String,
    /// IMAP port (0 -> 993).
    pub imap_port: i64,
    /// Rotation weight.
    pub weight: i64,
    /// Daily cap.
    pub daily_limit: Option<i64>,
    /// Free-form tags.
    pub tags: Vec<String>,
}

impl Default for SetupOptions {
    fn default() -> Self {
        Self {
            provider: String::new(),
            from_email: String::new(),
            name: String::new(),
            from_name: String::new(),
            api_key: String::new(),
            secret_key: String::new(),
            integration_id: String::new(),
            smtp_host: String::new(),
            smtp_port: 0,
            username: String::new(),
            password: String::new(),
            imap_host: String::new(),
            imap_port: 0,
            weight: 1,
            daily_limit: None,
            tags: Vec::new(),
        }
    }
}

impl SetupOptions {
    /// Minimal options for `provider` + `from_email`.
    pub fn new(provider: impl Into<String>, from_email: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            from_email: from_email.into(),
            ..Self::default()
        }
    }
}

fn find_oauth_integration(
    registry: &SenderRegistry,
    provider: &str,
    from_email: &str,
) -> Option<String> {
    let client = registry.cloud()?;
    let integrations = match client.list_integrations() {
        Ok(integrations) => integrations,
        Err(error) => {
            eprintln!("Sender setup: could not list integrations: {error}");
            return None;
        }
    };
    let wanted = from_email.trim().to_lowercase();
    integrations
        .into_iter()
        .find(|integration: &IntegrationInfo| {
            integration.provider == provider
                && integration.status == "active"
                && integration
                    .email
                    .as_deref()
                    .map(|email| email.trim().to_lowercase() == wanted)
                    .unwrap_or(false)
        })
        .map(|integration| integration.integration_id)
}

fn check_from_verified(
    registry: &SenderRegistry,
    provider: &str,
    secret: &Map<String, Value>,
    from_email: &str,
) -> Option<bool> {
    let client = registry.cloud()?;
    let verified = match client.list_provider_verified_senders(provider, secret) {
        Ok(verified) => verified,
        Err(error) => {
            eprintln!("Sender setup: verified-sender probe failed: {error}");
            return None;
        }
    };
    let wanted = from_email.trim().to_lowercase();
    Some(verified.iter().any(|row| {
        row.get("email")
            .map(pyjson::py_str)
            .map(|email| email.trim().to_lowercase() == wanted)
            .unwrap_or(false)
    }))
}

fn needs_user(provider: &str, from_email: &str, reason: String, setup_url: String) -> Value {
    let mut map = Map::new();
    map.insert("status".into(), Value::String("needs_user".into()));
    map.insert("provider".into(), Value::String(provider.to_string()));
    map.insert("from_email".into(), Value::String(from_email.to_string()));
    map.insert("reason".into(), Value::String(reason));
    map.insert("setup_url".into(), Value::String(setup_url));
    Value::Object(map)
}

fn error_status(error: String) -> Value {
    let mut map = Map::new();
    map.insert("status".into(), Value::String("error".into()));
    map.insert("error".into(), Value::String(error));
    Value::Object(map)
}

/// `setup_sender`: create one sender, or degrade into a pre-filled handoff.
pub fn setup_sender(registry: &SenderRegistry, options: &SetupOptions) -> Value {
    let chosen_name = [&options.name, &options.from_name, &options.from_email]
        .into_iter()
        .find(|value| !value.is_empty())
        .map(String::as_str)
        .unwrap_or("");
    let display_name = chosen_name.trim().to_string();

    if options.from_email.is_empty() || !options.from_email.contains('@') {
        return error_status(format!(
            "Invalid from_email: {}",
            pyjson::repr(&Value::String(options.from_email.clone()))
        ));
    }

    let Some(resolved) = normalize_provider(&options.provider) else {
        return needs_user(
            &options.provider,
            &options.from_email,
            format!(
                "'{}' is not a supported sender provider. Senders must be Gmail or HubSpot (connected over OAuth), or SendGrid or Mailjet (API key). An SMTP host + app password cannot be stored. To use this mailbox, connect it as Gmail over OAuth.",
                options.provider
            ),
            handoff_url(
                "",
                &options.from_email,
                &display_name,
                &options.from_name,
                &format!(
                    "{} is not supported — connect this mailbox over OAuth instead",
                    options.provider
                ),
            ),
        );
    };

    let Some(client) = registry.cloud() else {
        return error_status(
            "This device is not signed in to Aden cloud (no ADEN_API_KEY), so senders cannot be created."
                .to_string(),
        );
    };

    let mut payload = Map::new();
    payload.insert("name".into(), Value::String(display_name.clone()));
    payload.insert("provider".into(), Value::String(resolved.to_string()));
    payload.insert(
        "from_email".into(),
        Value::String(options.from_email.clone()),
    );
    payload.insert("weight".into(), Value::from(options.weight));
    if !options.from_name.is_empty() {
        payload.insert("from_name".into(), Value::String(options.from_name.clone()));
    }
    if let Some(limit) = options.daily_limit {
        payload.insert("daily_limit".into(), Value::from(limit));
    }
    if !options.tags.is_empty() {
        payload.insert(
            "tags".into(),
            Value::Array(options.tags.iter().cloned().map(Value::String).collect()),
        );
    }

    let mut from_verified: Option<bool> = None;

    if resolved == "smtp" {
        // A real mailbox: the credential is a login and the sender can receive,
        // which is what makes the reply loop possible.
        let host = if options.smtp_host.is_empty() {
            options.provider.clone()
        } else {
            options.smtp_host.clone()
        };
        if host.is_empty() || !host.contains('.') {
            return error_status(
                "SMTP senders need an smtp_host (e.g. smtp.gmail.com).".to_string(),
            );
        }
        let username = if options.username.is_empty() {
            options.from_email.clone()
        } else {
            options.username.clone()
        };
        if options.password.is_empty() {
            return needs_user(
                "smtp",
                &options.from_email,
                format!(
                    "No password supplied for the mailbox {} on {host}. Most providers (Gmail/Workspace included) require an app password, not the account password.",
                    options.from_email
                ),
                handoff_url(
                    "smtp",
                    &options.from_email,
                    &display_name,
                    &options.from_name,
                    &format!("paste the app password for {}", options.from_email),
                ),
            );
        }
        let inbox = if options.imap_host.is_empty() {
            default_imap_host(&host).unwrap_or_default()
        } else {
            options.imap_host.clone()
        };
        let port = if options.smtp_port != 0 {
            options.smtp_port
        } else {
            587
        };
        let mut secret = Map::new();
        secret.insert("host".into(), Value::String(host));
        secret.insert("port".into(), Value::from(port));
        secret.insert("username".into(), Value::String(username));
        secret.insert("password".into(), Value::String(options.password.clone()));
        secret.insert(
            "security".into(),
            Value::String(if port == 465 { "tls" } else { "starttls" }.to_string()),
        );
        if !inbox.is_empty() {
            secret.insert("imap_host".into(), Value::String(inbox));
            let imap_port = if options.imap_port != 0 {
                options.imap_port
            } else {
                993
            };
            secret.insert("imap_port".into(), Value::from(imap_port));
            if options.imap_host.is_empty() {
                secret.insert("imap_inferred".into(), Value::Bool(true));
            }
        }
        payload.insert("secret".into(), Value::Object(secret));
    } else if auth_type(resolved) == "api_key" {
        if options.api_key.is_empty() {
            return needs_user(
                resolved,
                &options.from_email,
                format!(
                    "No API key supplied for the {resolved} sender {}.",
                    options.from_email
                ),
                handoff_url(
                    resolved,
                    &options.from_email,
                    &display_name,
                    &options.from_name,
                    &format!("paste the {resolved} API key"),
                ),
            );
        }
        if resolved == "mailjet" && options.secret_key.is_empty() {
            return error_status("Mailjet needs both an api_key and a secret_key.".to_string());
        }
        let mut secret = Map::new();
        secret.insert("api_key".into(), Value::String(options.api_key.clone()));
        if !options.secret_key.is_empty() {
            secret.insert(
                "secret_key".into(),
                Value::String(options.secret_key.clone()),
            );
        }
        payload.insert("secret".into(), Value::Object(secret.clone()));
        from_verified = check_from_verified(registry, resolved, &secret, &options.from_email);
    } else {
        // OAuth: bind an already-connected account; the consent screen is the
        // one thing an agent cannot walk.
        let bound = if options.integration_id.is_empty() {
            find_oauth_integration(registry, resolved, &options.from_email)
        } else {
            Some(options.integration_id.clone())
        };
        let Some(bound) = bound else {
            return needs_user(
                resolved,
                &options.from_email,
                format!(
                    "{} is not connected over OAuth yet. Connecting it requires signing in through the provider's consent screen, which only you can do.",
                    options.from_email
                ),
                handoff_url(
                    resolved,
                    &options.from_email,
                    &display_name,
                    &options.from_name,
                    &format!("connect {} over OAuth", options.from_email),
                ),
            );
        };
        payload.insert("integration_id".into(), Value::String(bound));
    }

    let created = match client.create_team_sender(&payload) {
        Ok(created) => created,
        Err(error) => {
            let mut map = Map::new();
            map.insert("status".into(), Value::String("error".into()));
            map.insert("provider".into(), Value::String(resolved.to_string()));
            map.insert(
                "from_email".into(),
                Value::String(options.from_email.clone()),
            );
            map.insert("error".into(), Value::String(error.to_string()));
            map.insert(
                "setup_url".into(),
                Value::String(handoff_url(
                    resolved,
                    &options.from_email,
                    &display_name,
                    &options.from_name,
                    "creating this sender failed — check the details",
                )),
            );
            return Value::Object(map);
        }
    };

    registry.refresh(); // usable in this same conversation

    let validation = created
        .get("validation")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let valid = validation.get("valid").map(pyjson::truthy).unwrap_or(false);

    let mut result = Map::new();
    result.insert("status".into(), Value::String("saved".into()));
    result.insert(
        "sender_id".into(),
        Value::String(created.get("id").map(pyjson::py_str).unwrap_or_default()),
    );
    result.insert(
        "name".into(),
        Value::String(
            created
                .get("name")
                .map(pyjson::py_str)
                .unwrap_or_else(|| display_name.clone()),
        ),
    );
    result.insert("provider".into(), Value::String(resolved.to_string()));
    result.insert(
        "from_email".into(),
        Value::String(options.from_email.clone()),
    );
    result.insert("credential_valid".into(), Value::Bool(valid));
    if !valid
        && let Some(error) = validation
            .get("error")
            .filter(|value| pyjson::truthy(value))
    {
        result.insert(
            "credential_error".into(),
            Value::String(pyjson::py_str(error)),
        );
    }

    if resolved == "smtp" {
        let can_receive = created
            .get("can_receive")
            .map(pyjson::truthy)
            .unwrap_or(false);
        result.insert("can_receive".into(), Value::Bool(can_receive));
        if !can_receive {
            result.insert(
                "warning".into(),
                Value::String(format!(
                    "{} can send but has no IMAP inbox configured, so replies to it will NOT be seen by the agent. Add imap_host to enable the reply loop.",
                    options.from_email
                )),
            );
        }
    }

    // Honest deliverability signal: `valid` only proves the credential works.
    match from_verified {
        Some(false) => {
            result.insert("from_verified".into(), Value::Bool(false));
            result.insert(
                "warning".into(),
                Value::String(format!(
                    "The {resolved} credential works, but {} is not in this account's verified-sender list. If its domain is authenticated in {resolved} this is fine; otherwise sends from this address will be rejected. Verify the address or authenticate the domain in {resolved} before running a campaign.",
                    options.from_email
                )),
            );
        }
        Some(true) => {
            result.insert("from_verified".into(), Value::Bool(true));
        }
        None => {}
    }

    Value::Object(result)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::{
        SetupOptions, auth_type, default_imap_host, handoff_url, normalize_provider, setup_sender,
    };
    use crate::registry::{IntegrationInfo, SenderRegistry};
    use crate::test_support::FakeCloud;

    fn registry(cloud: Arc<FakeCloud>) -> SenderRegistry {
        cloud.set_team_senders(Ok(Vec::new()));
        SenderRegistry::with_cloud(cloud)
    }

    #[test]
    fn provider_aliases_hosts_and_imap_defaults() {
        assert_eq!(normalize_provider(" Gmail "), Some("google"));
        assert_eq!(normalize_provider("smtp.sendgrid.net"), Some("sendgrid"));
        assert_eq!(normalize_provider("in-v3.mailjet.com"), Some("mailjet"));
        assert_eq!(normalize_provider("imap"), Some("smtp"));
        assert_eq!(normalize_provider("smtp.example.org"), Some("smtp"));
        assert_eq!(normalize_provider("not a host"), None);
        assert_eq!(normalize_provider("user@example.com"), None);
        assert_eq!(auth_type("google"), "oauth");
        assert_eq!(auth_type("sendgrid"), "api_key");
        assert_eq!(auth_type("nope"), "");

        assert_eq!(
            default_imap_host("smtp.gmail.com").as_deref(),
            Some("imap.gmail.com")
        );
        assert_eq!(
            default_imap_host("SMTP.Example.COM").as_deref(),
            Some("imap.example.com")
        );
        assert_eq!(default_imap_host("mail.example.com"), None);
    }

    #[test]
    fn handoff_url_uses_python_quote_plus_and_skips_empty_fields() {
        assert_eq!(handoff_url("", "", "", "", ""), "hive://senders/add");
        assert_eq!(
            handoff_url("smtp", "a b@example.com", "Name", "", "why/not & more"),
            "hive://senders/add?provider=smtp&from_email=a+b%40example.com&name=Name&reason=why%2Fnot+%26+more"
        );
        assert_eq!(
            handoff_url("", "你好@example.com", "", "", ""),
            "hive://senders/add?from_email=%E4%BD%A0%E5%A5%BD%40example.com"
        );
    }

    #[test]
    fn invalid_email_and_unsupported_provider_degrade_cleanly() {
        let cloud = Arc::new(FakeCloud::default());
        let registry = registry(cloud);
        let invalid = setup_sender(&registry, &SetupOptions::new("gmail", "not-an-email"));
        assert_eq!(invalid["status"], json!("error"));
        assert_eq!(
            invalid["error"],
            json!("Invalid from_email: 'not-an-email'")
        );

        let unsupported = setup_sender(&registry, &SetupOptions::new("pigeon", "a@example.com"));
        assert_eq!(unsupported["status"], json!("needs_user"));
        assert!(
            unsupported["reason"]
                .as_str()
                .expect("reason")
                .contains("'pigeon' is not a supported sender provider")
        );
        assert!(
            unsupported["setup_url"]
                .as_str()
                .expect("url")
                .starts_with("hive://senders/add?from_email=a%40example.com")
        );
    }

    #[test]
    fn no_cloud_is_an_explicit_error() {
        let offline = SenderRegistry::new();
        let result = setup_sender(&offline, &SetupOptions::new("gmail", "a@example.com"));
        assert_eq!(result["status"], json!("error"));
        assert_eq!(
            result["error"],
            json!(
                "This device is not signed in to Aden cloud (no ADEN_API_KEY), so senders cannot be created."
            )
        );
    }

    #[test]
    fn api_key_senders_require_keys_and_report_validation_and_verification() {
        let cloud = Arc::new(FakeCloud::default());
        let registry = registry(cloud.clone());

        let missing = setup_sender(&registry, &SetupOptions::new("sendgrid", "a@example.com"));
        assert_eq!(missing["status"], json!("needs_user"));
        assert_eq!(
            missing["reason"],
            json!("No API key supplied for the sendgrid sender a@example.com.")
        );

        let mut mailjet = SetupOptions::new("mailjet", "a@example.com");
        mailjet.api_key = "k".into();
        let missing_secret = setup_sender(&registry, &mailjet);
        assert_eq!(missing_secret["status"], json!("error"));
        assert_eq!(
            missing_secret["error"],
            json!("Mailjet needs both an api_key and a secret_key.")
        );

        cloud.set_verified(Ok(vec![json!({"email": "A@Example.com"})]));
        cloud.set_create(Ok(json!({
            "id": "s1",
            "name": "Created",
            "validation": {"valid": false, "error": "bad key"},
            "can_receive": false,
        })));
        let mut sendgrid = SetupOptions::new("sendgrid", "a@example.com");
        sendgrid.api_key = "k".into();
        sendgrid.tags = vec!["outreach".into()];
        sendgrid.daily_limit = Some(7);
        let result = setup_sender(&registry, &sendgrid);
        assert_eq!(result["status"], json!("saved"));
        assert_eq!(result["sender_id"], json!("s1"));
        assert_eq!(result["name"], json!("Created"));
        assert_eq!(result["credential_valid"], json!(false));
        assert_eq!(result["credential_error"], json!("bad key"));
        assert_eq!(result["from_verified"], json!(true));
        let payload = &cloud.create_payloads()[0];
        assert_eq!(payload["tags"], json!(["outreach"]));
        assert_eq!(payload["daily_limit"], json!(7));
        assert_eq!(payload["secret"]["api_key"], json!("k"));
    }

    #[test]
    fn oauth_binds_existing_or_hands_off() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_integrations(Ok(vec![
            IntegrationInfo {
                integration_id: "other".into(),
                provider: "google".into(),
                status: "active".into(),
                email: Some("other@example.com".into()),
            },
            IntegrationInfo {
                integration_id: "int-1".into(),
                provider: "google".into(),
                status: "active".into(),
                email: Some("A@Example.com".into()),
            },
        ]));
        cloud.set_create(Ok(json!({"id": "s1", "validation": {"valid": true}})));
        let registry = registry(cloud.clone());

        let result = setup_sender(&registry, &SetupOptions::new("gmail", "a@example.com"));
        assert_eq!(result["status"], json!("saved"));
        assert_eq!(cloud.create_payloads()[0]["integration_id"], json!("int-1"));

        let mut explicit = SetupOptions::new("hubspot", "b@example.com");
        explicit.integration_id = "int-2".into();
        let result = setup_sender(&registry, &explicit);
        assert_eq!(result["status"], json!("saved"));
        assert_eq!(cloud.create_payloads()[1]["integration_id"], json!("int-2"));

        let result = setup_sender(
            &registry,
            &SetupOptions::new("google", "missing@example.com"),
        );
        assert_eq!(result["status"], json!("needs_user"));
        assert!(
            result["reason"]
                .as_str()
                .expect("reason")
                .contains("is not connected over OAuth yet")
        );
    }

    #[test]
    fn smtp_requires_host_and_password_and_marks_guessed_imap() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_create(Ok(
            json!({"id": "s1", "validation": {"valid": true}, "can_receive": false}),
        ));
        let registry = registry(cloud.clone());

        let mut missing_host = SetupOptions::new("smtp", "a@example.com");
        missing_host.password = "p".into();
        let result = setup_sender(&registry, &missing_host);
        assert_eq!(result["status"], json!("error"));
        assert_eq!(
            result["error"],
            json!("SMTP senders need an smtp_host (e.g. smtp.gmail.com).")
        );

        let mut missing_password = SetupOptions::new("smtp", "a@example.com");
        missing_password.smtp_host = "smtp.gmail.com".into();
        let result = setup_sender(&registry, &missing_password);
        assert_eq!(result["status"], json!("needs_user"));
        assert!(
            result["reason"]
                .as_str()
                .expect("reason")
                .contains("require an app password")
        );

        let mut options = SetupOptions::new("smtp", "a@example.com");
        options.smtp_host = "smtp.gmail.com".into();
        options.password = "p".into();
        let result = setup_sender(&registry, &options);
        assert_eq!(result["status"], json!("saved"));
        assert_eq!(result["can_receive"], json!(false));
        assert!(
            result["warning"]
                .as_str()
                .expect("warning")
                .contains("no IMAP inbox configured")
        );
        let secret = &cloud.create_payloads()[0]["secret"];
        assert_eq!(secret["host"], json!("smtp.gmail.com"));
        assert_eq!(secret["port"], json!(587));
        assert_eq!(secret["security"], json!("starttls"));
        assert_eq!(secret["imap_host"], json!("imap.gmail.com"));
        assert_eq!(secret["imap_port"], json!(993));
        assert_eq!(secret["imap_inferred"], json!(true));

        let mut tls = SetupOptions::new("smtp", "a@example.com");
        tls.smtp_host = "mail.example.com".into();
        tls.smtp_port = 465;
        tls.password = "p".into();
        setup_sender(&registry, &tls);
        let secret = &cloud.create_payloads()[1]["secret"];
        assert_eq!(secret["security"], json!("tls"));
        assert!(secret.get("imap_host").is_none());
    }

    #[test]
    fn unverified_from_address_reports_a_warning() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_verified(Ok(vec![json!({"email": "someone@example.com"})]));
        cloud.set_create(Ok(json!({"id": "s1", "validation": {"valid": true}})));
        let registry = registry(cloud);
        let mut options = SetupOptions::new("sendgrid", "a@example.com");
        options.api_key = "k".into();
        let result = setup_sender(&registry, &options);
        assert_eq!(result["from_verified"], json!(false));
        assert!(
            result["warning"]
                .as_str()
                .expect("warning")
                .contains("is not in this account's verified-sender list")
        );
    }

    #[test]
    fn failed_create_returns_error_with_handoff() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_create(Err(crate::CloudError::new("cloud said no")));
        let registry = registry(cloud);
        let mut options = SetupOptions::new("sendgrid", "a@example.com");
        options.api_key = "k".into();
        let result = setup_sender(&registry, &options);
        assert_eq!(result["status"], json!("error"));
        assert_eq!(result["error"], json!("cloud said no"));
        assert!(
            result["setup_url"]
                .as_str()
                .expect("url")
                .contains("reason=creating+this+sender+failed")
        );
    }
}
