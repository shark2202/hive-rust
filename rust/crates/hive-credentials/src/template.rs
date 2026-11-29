//! `{{credential_id.key_name}}` template resolution.
//!
//! Trace: DATA-09. Parity: `framework/credentials/template.py`; reference
//! `go_hive/go-hive/internal/credentials/template.go`. The reference regex is
//! `\{\{([a-zA-Z0-9_-]+)(?:\.([a-zA-Z0-9_-]+))?\}\}`; the scanner below
//! reproduces its left-to-right matching (including `{{{x}}}` matching at the
//! inner `{{`) without a regex dependency.

use crate::errors::{CredentialError, Result};
use crate::store::CredentialStore;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateMatch {
    pub start: usize,
    pub end: usize,
    pub credential_id: String,
    pub key: Option<String>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// All template references in `text`, in order.
pub fn find_matches(text: &str) -> Vec<TemplateMatch> {
    let mut matches = Vec::new();
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find("{{") {
        let start = cursor + relative;
        let Some(close_relative) = text[start + 2..].find("}}") else {
            break;
        };
        let close = start + 2 + close_relative;
        let inner = &text[start + 2..close];
        let parsed = match inner.split_once('.') {
            Some((id, key)) if !key.contains('.') => Some((id, Some(key)))
                .filter(|(id, key)| valid_name(id) && key.is_some_and(valid_name)),
            Some((_id, _key)) => None,
            None => Some((inner, None)).filter(|(id, _)| valid_name(id)),
        };

        match parsed {
            Some((id, key)) => {
                matches.push(TemplateMatch {
                    start,
                    end: close + 2,
                    credential_id: id.to_string(),
                    key: key.map(str::to_string),
                });
                cursor = close + 2;
            }
            // The regex engine advances one character on a failed attempt, so
            // `{{{{x}}}}` can still match at the inner brace.
            None => cursor = start + 1,
        }
    }
    matches
}

/// Resolves templates against a `CredentialStore`.
pub struct TemplateResolver<'a> {
    store: &'a CredentialStore,
}

impl<'a> TemplateResolver<'a> {
    pub fn new(store: &'a CredentialStore) -> Self {
        Self { store }
    }

    /// Replace every reference; `fail_on_missing=false` leaves unknown
    /// references untouched.
    pub fn resolve(&self, template: &str, fail_on_missing: bool) -> Result<String> {
        let matches = find_matches(template);
        if matches.is_empty() {
            return Ok(template.to_string());
        }
        let mut out = String::with_capacity(template.len());
        let mut last = 0;
        for template_match in matches {
            out.push_str(&template[last..template_match.start]);
            let credential = self
                .store
                .get_credential(&template_match.credential_id, true)?;
            let Some(credential) = credential else {
                if fail_on_missing {
                    return Err(CredentialError::NotFound(
                        template_match.credential_id.clone(),
                    ));
                }
                out.push_str(&template[template_match.start..template_match.end]);
                last = template_match.end;
                continue;
            };

            let value = match &template_match.key {
                Some(key) => {
                    credential
                        .get_key(key)
                        .ok_or_else(|| CredentialError::KeyNotFound {
                            credential: template_match.credential_id.clone(),
                            key: key.clone(),
                        })?
                }
                None => credential
                    .get_default_key()
                    .ok_or_else(|| CredentialError::NoKeys(template_match.credential_id.clone()))?,
            };
            let value = value.to_string();
            self.store.record_usage(&template_match.credential_id);
            out.push_str(&value);
            last = template_match.end;
        }
        out.push_str(&template[last..]);
        Ok(out)
    }

    pub fn resolve_headers(
        &self,
        header_templates: &indexmap::IndexMap<String, String>,
        fail_on_missing: bool,
    ) -> Result<indexmap::IndexMap<String, String>> {
        let mut out = indexmap::IndexMap::with_capacity(header_templates.len());
        for (name, template) in header_templates {
            out.insert(name.clone(), self.resolve(template, fail_on_missing)?);
        }
        Ok(out)
    }

    pub fn resolve_params(
        &self,
        param_templates: &indexmap::IndexMap<String, String>,
        fail_on_missing: bool,
    ) -> Result<indexmap::IndexMap<String, String>> {
        self.resolve_headers(param_templates, fail_on_missing)
    }

    /// `has_templates`: any matched reference.
    pub fn has_templates(&self, text: &str) -> bool {
        !find_matches(text).is_empty()
    }

    /// `extract_references`: `(credential_id, key_name)` pairs in order.
    pub fn extract_references(&self, text: &str) -> Vec<(String, Option<String>)> {
        find_matches(text)
            .into_iter()
            .map(|template_match| (template_match.credential_id, template_match.key))
            .collect()
    }

    /// `validate_references`: every problem message, empty when valid.
    pub fn validate_references(&self, text: &str) -> Result<Vec<String>> {
        let mut errors = Vec::new();
        for (credential_id, key) in self.extract_references(text) {
            let credential = self.store.get_credential(&credential_id, false)?;
            let Some(credential) = credential else {
                errors.push(format!("Credential '{credential_id}' not found"));
                continue;
            };
            match key {
                Some(key) if !credential.has_key(&key) => errors.push(format!(
                    "Key '{key}' not found in credential '{credential_id}'"
                )),
                None if credential.keys.is_empty() => {
                    errors.push(format!("Credential '{credential_id}' has no keys"));
                }
                _ => {}
            }
        }
        Ok(errors)
    }

    /// `get_required_credentials`: unique ids in first-appearance order.
    pub fn get_required_credentials(&self, text: &str) -> Vec<String> {
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for (credential_id, _) in self.extract_references(text) {
            if seen.insert(credential_id.clone()) {
                out.push(credential_id);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::CredentialStore;
    use std::collections::BTreeMap;

    fn test_store() -> CredentialStore {
        let mut credentials = BTreeMap::new();
        let mut brave = BTreeMap::new();
        brave.insert("api_key".to_string(), "test-brave-key".to_string());
        credentials.insert("brave_search".to_string(), brave);
        let mut github = BTreeMap::new();
        github.insert("access_token".to_string(), "ghp_xxx".to_string());
        github.insert("refresh_token".to_string(), "ghr_xxx".to_string());
        credentials.insert("github_oauth".to_string(), github);
        credentials.insert("empty".to_string(), BTreeMap::new());
        CredentialStore::for_testing(&credentials)
    }

    // Parity: test_credential_store.py::TestTemplateResolver (simple, multiple,
    // default key, headers, missing credential/key, detection, extraction)
    #[test]
    fn resolves_templates_like_upstream() {
        let store = test_store();
        let resolver = TemplateResolver::new(&store);

        assert_eq!(
            resolver
                .resolve("Bearer {{github_oauth.access_token}}", true)
                .unwrap(),
            "Bearer ghp_xxx"
        );
        assert_eq!(
            resolver
                .resolve(
                    "{{github_oauth.access_token}} and {{brave_search.api_key}}",
                    true
                )
                .unwrap(),
            "ghp_xxx and test-brave-key"
        );
        assert_eq!(
            resolver.resolve("Key: {{brave_search}}", true).unwrap(),
            "Key: test-brave-key"
        );

        let mut headers = indexmap::IndexMap::new();
        headers.insert(
            "Authorization".to_string(),
            "Bearer {{github_oauth.access_token}}".to_string(),
        );
        headers.insert(
            "X-API-Key".to_string(),
            "{{brave_search.api_key}}".to_string(),
        );
        let resolved = resolver.resolve_headers(&headers, true).unwrap();
        assert_eq!(resolved["Authorization"], "Bearer ghp_xxx");
        assert_eq!(resolved["X-API-Key"], "test-brave-key");

        let error = resolver.resolve("{{nonexistent.key}}", true).unwrap_err();
        assert!(matches!(error, CredentialError::NotFound(ref id) if id == "nonexistent"));
        assert_eq!(error.to_string(), "Credential 'nonexistent' not found");

        let error = resolver
            .resolve("{{github_oauth.nonexistent}}", true)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Key 'nonexistent' not found in credential 'github_oauth'"
        );

        assert!(resolver.has_templates("{{cred.key}}"));
        assert!(resolver.has_templates("Bearer {{token}}"));
        assert!(!resolver.has_templates("no templates here"));

        let refs = resolver.extract_references("{{github.token}} and {{brave.key}}");
        assert_eq!(
            refs,
            [
                ("github".to_string(), Some("token".to_string())),
                ("brave".to_string(), Some("key".to_string()))
            ]
        );

        assert_eq!(
            find_matches("{{a.b.c}}"),
            Vec::<TemplateMatch>::new(),
            "two dots is not a template"
        );
    }

    // Parity: template.py fail_on_missing=False and empty-credential error.
    #[test]
    fn missing_modes_and_validation() {
        let store = test_store();
        let resolver = TemplateResolver::new(&store);

        assert_eq!(
            resolver.resolve("A {{nope.key}} B", false).unwrap(),
            "A {{nope.key}} B"
        );

        let error = resolver.resolve("{{empty}}", true).unwrap_err();
        assert_eq!(error.to_string(), "Credential 'empty' has no keys");

        let problems = resolver
            .validate_references("{{github_oauth.nonexistent}} {{missing.key}} {{empty}}")
            .unwrap();
        assert_eq!(
            problems,
            [
                "Key 'nonexistent' not found in credential 'github_oauth'",
                "Credential 'missing' not found",
                "Credential 'empty' has no keys"
            ]
        );

        assert_eq!(
            resolver.get_required_credentials("{{a.x}} {{b.y}} {{a.z}}"),
            ["a", "b"]
        );

        assert!(
            resolver
                .validate_references("{{github_oauth.access_token}}")
                .unwrap()
                .is_empty()
        );

        let mut params = indexmap::IndexMap::new();
        params.insert("key".to_string(), "{{brave_search.api_key}}".to_string());
        assert_eq!(
            resolver.resolve_params(&params, true).unwrap()["key"],
            "test-brave-key"
        );
    }

    // Parity-exempt: Go/regex scanning edge; no upstream unit test.
    #[test]
    fn nested_braces_match_the_inner_reference() {
        let matches = find_matches("{{{x}}}");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].start, 1);
        assert_eq!(matches[0].credential_id, "x");

        assert!(find_matches("{{}}").is_empty());
        assert!(find_matches("{{a..b}}").is_empty());
        assert!(find_matches("{{  a}}").is_empty());
        assert!(find_matches("{{a}} {{").len() == 1);
    }

    // Parity: R-013 non-ASCII is not a template name; text survives verbatim.
    #[test]
    fn non_ascii_templates_are_left_alone() {
        let matches = find_matches("{{密钥}} and {{ok}}");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].credential_id, "ok");
        assert_eq!(
            find_matches("前缀 {{github.token}} 后缀")[0].credential_id,
            "github"
        );
    }
}
