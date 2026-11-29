//! Credential lifecycle providers.
//!
//! Trace: DATA-09. Parity: `framework/credentials/provider.py`; reference
//! `go_hive/go-hive/internal/credentials/provider.go`.

use chrono::{Duration, Utc};

use crate::errors::{CredentialError, Result};
use crate::models::{CredentialObject, CredentialType};

/// Lifecycle operations a credential store delegates to a provider.
pub trait CredentialProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn supported_types(&self) -> Vec<CredentialType>;
    fn refresh(&self, credential: &CredentialObject) -> Result<CredentialObject>;
    fn validate(&self, credential: &CredentialObject) -> bool;

    /// Refresh if any key expires within the five-minute buffer.
    fn should_refresh(&self, credential: &CredentialObject) -> bool {
        let deadline = Utc::now() + Duration::minutes(5);
        credential
            .keys
            .values()
            .filter_map(|key| key.expires_at)
            .any(|expires_at| expires_at <= deadline)
    }

    fn can_handle(&self, credential: &CredentialObject) -> bool {
        self.supported_types().contains(&credential.credential_type)
    }

    /// Optional; the default reports unsupported.
    fn revoke(&self, _credential: &CredentialObject) -> bool {
        false
    }
}

fn has_non_blank_value(credential: &CredentialObject) -> bool {
    credential.keys.values().any(|key| {
        let value = key.get_secret_value();
        !value.is_empty() && !value.trim().is_empty()
    })
}

/// Static API keys (never refreshed).
#[derive(Clone, Copy, Debug, Default)]
pub struct StaticProvider;

impl CredentialProvider for StaticProvider {
    fn provider_id(&self) -> &str {
        "static"
    }

    fn supported_types(&self) -> Vec<CredentialType> {
        vec![
            CredentialType::ApiKey,
            CredentialType::BasicAuth,
            CredentialType::Custom,
        ]
    }

    fn refresh(&self, credential: &CredentialObject) -> Result<CredentialObject> {
        Ok(credential.clone())
    }

    fn validate(&self, credential: &CredentialObject) -> bool {
        !credential.keys.is_empty() && has_non_blank_value(credential)
    }

    fn should_refresh(&self, _credential: &CredentialObject) -> bool {
        false
    }
}

/// Bearer tokens without a refresh grant.
#[derive(Clone, Copy, Debug, Default)]
pub struct BearerTokenProvider;

impl CredentialProvider for BearerTokenProvider {
    fn provider_id(&self) -> &str {
        "bearer_token"
    }

    fn supported_types(&self) -> Vec<CredentialType> {
        vec![CredentialType::BearerToken]
    }

    fn refresh(&self, credential: &CredentialObject) -> Result<CredentialObject> {
        Err(CredentialError::Refresh(format!(
            "Bearer token '{}' cannot be refreshed. Obtain a new token and save it to the credential store.",
            credential.id
        )))
    }

    fn validate(&self, credential: &CredentialObject) -> bool {
        ["access_token", "token"]
            .iter()
            .find_map(|name| credential.keys.get(name))
            .is_some_and(|key| !key.is_expired())
    }

    fn should_refresh(&self, credential: &CredentialObject) -> bool {
        let deadline = Utc::now() + Duration::minutes(5);
        ["access_token", "token"].iter().any(|name| {
            credential
                .keys
                .get(name)
                .and_then(|key| key.expires_at)
                .is_some_and(|expires_at| expires_at <= deadline)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CredentialKey;

    // Parity: test_credential_store.py::TestStaticProvider
    #[test]
    fn static_provider_contract() {
        let provider = StaticProvider;
        assert_eq!(provider.provider_id(), "static");
        let types = provider.supported_types();
        assert!(types.contains(&CredentialType::ApiKey));
        assert!(types.contains(&CredentialType::Custom));

        let mut credential = CredentialObject::new("test");
        credential.set_key("k", "v", None, None);
        let refreshed = provider.refresh(&credential).unwrap();
        assert_eq!(refreshed.get_key("k"), Some("v"));
        assert!(provider.validate(&credential));
        assert!(!provider.validate(&CredentialObject::new("empty")));
        assert!(!provider.should_refresh(&credential));

        let mut blank = CredentialObject::new("blank");
        blank.set_key("k", "   ", None, None);
        assert!(!provider.validate(&blank));

        let mut non_ascii = CredentialObject::new("unicode");
        non_ascii.set_key("k", "密钥", None, None);
        assert!(provider.validate(&non_ascii));
    }

    // Parity: test_credential_store.py OAuth2 adjacent models; Go
    // credentials.BearerTokenProvider.
    #[test]
    fn bearer_provider_refresh_and_expiry() {
        let provider = BearerTokenProvider;
        assert_eq!(provider.provider_id(), "bearer_token");

        let mut credential = CredentialObject::new("bearer");
        credential.credential_type = CredentialType::BearerToken;
        credential.set_key("access_token", "token", None, None);
        assert!(provider.validate(&credential));
        assert!(!provider.should_refresh(&credential));

        let error = provider.refresh(&credential).unwrap_err();
        assert!(matches!(error, CredentialError::Refresh(ref message)
            if message.contains("cannot be refreshed")));

        let past = Utc::now() - Duration::hours(1);
        let mut expired = CredentialObject::new("bearer");
        expired.credential_type = CredentialType::BearerToken;
        expired.set_key("access_token", "old", Some(past), None);
        assert!(!provider.validate(&expired));
        assert!(provider.should_refresh(&expired));

        let mut no_key = CredentialObject::new("none");
        no_key.credential_type = CredentialType::BearerToken;
        assert!(!provider.validate(&no_key));
    }

    // Parity: provider.py CredentialProvider.should_refresh five-minute buffer.
    #[test]
    fn default_should_refresh_uses_five_minute_buffer() {
        struct DefaultRefreshProvider;
        impl CredentialProvider for DefaultRefreshProvider {
            fn provider_id(&self) -> &str {
                "default-refresh"
            }
            fn supported_types(&self) -> Vec<CredentialType> {
                vec![CredentialType::Custom]
            }
            fn refresh(&self, credential: &CredentialObject) -> Result<CredentialObject> {
                Ok(credential.clone())
            }
            fn validate(&self, _credential: &CredentialObject) -> bool {
                true
            }
        }

        let deadline = Utc::now() + Duration::minutes(4);
        let mut credential = CredentialObject::new("soon");
        credential.keys.insert(
            "token",
            CredentialKey {
                expires_at: Some(deadline),
                ..CredentialKey::new("token", "v")
            },
        );
        assert!(DefaultRefreshProvider.should_refresh(&credential));

        let later = Utc::now() + Duration::minutes(10);
        credential.keys.insert(
            "token",
            CredentialKey {
                expires_at: Some(later),
                ..CredentialKey::new("token", "v")
            },
        );
        assert!(!DefaultRefreshProvider.should_refresh(&credential));
    }
}
