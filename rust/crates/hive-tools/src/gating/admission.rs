//! Credential admission gate for MCP/credentialed tools.
//!
//! Trace: RT-07. Parity: `ToolRegistry._build_mcp_admission_gate`.
//!
//! Rules:
//!
//! * The verified-manifest sentinel tool is never admitted.
//! * A credential-backed tool (present in `tool_provider_map`) is admitted
//!   only when at least one account exists for its provider; the looser
//!   `library_admit` admits it regardless so the Tool Library can show a
//!   Connect button.
//! * A credential-less tool is admitted only when it appears in the server's
//!   verified manifest.
//! * A server that exposes no manifest bypasses the verified gate (legacy
//!   third-party behaviour: admit everything).

use std::collections::{BTreeMap, BTreeSet};

/// Sentinel MCP tool that returns the verified tool manifest.
pub const VERIFIED_MANIFEST_TOOL: &str = "__aden_verified_manifest";

/// Snapshot of the credential state used to filter tools at registration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdmissionGate {
    /// Tool name → Aden provider name for credential-backed tools.
    pub tool_provider_map: BTreeMap<String, String>,
    /// Providers with at least one live account.
    pub live_providers: BTreeSet<String>,
    /// Verified tool names, or `None` for a server without a manifest.
    pub verified_manifest: Option<BTreeSet<String>>,
}

impl AdmissionGate {
    /// Build a gate from a credential snapshot.
    pub fn new(
        tool_provider_map: BTreeMap<String, String>,
        live_providers: BTreeSet<String>,
        verified_manifest: Option<BTreeSet<String>>,
    ) -> Self {
        Self {
            tool_provider_map,
            live_providers,
            verified_manifest,
        }
    }

    /// Gate used for queen/worker registration.
    pub fn admit(&self, tool_name: &str) -> bool {
        if tool_name == VERIFIED_MANIFEST_TOOL {
            return false;
        }
        if let Some(provider) = self.tool_provider_map.get(tool_name) {
            return self.live_providers.contains(provider);
        }
        match &self.verified_manifest {
            None => true,
            Some(verified) => verified.contains(tool_name),
        }
    }

    /// Looser gate used to populate the Tool Library catalog.
    pub fn library_admit(&self, tool_name: &str) -> bool {
        if tool_name == VERIFIED_MANIFEST_TOOL {
            return false;
        }
        if self.tool_provider_map.contains_key(tool_name) {
            return true;
        }
        match &self.verified_manifest {
            None => true,
            Some(verified) => verified.contains(tool_name),
        }
    }
}

#[cfg(test)]
mod tests {
    // Parity: tool_registry._build_mcp_admission_gate.
    use super::*;

    fn gate(live: &[&str], manifest: Option<&[&str]>) -> AdmissionGate {
        AdmissionGate::new(
            BTreeMap::from([
                ("gmail_send".to_string(), "google".to_string()),
                ("slack_post".to_string(), "slack".to_string()),
            ]),
            live.iter()
                .map(|provider| (*provider).to_string())
                .collect(),
            manifest.map(|names| names.iter().map(|name| (*name).to_string()).collect()),
        )
    }

    #[test]
    fn credentialed_tool_needs_a_live_provider() {
        let gate = gate(&["google"], None);
        assert!(gate.admit("gmail_send"));
        assert!(!gate.admit("slack_post"));
        // The library still lists it for a Connect button.
        assert!(gate.library_admit("slack_post"));
    }

    #[test]
    fn credentialless_tool_needs_the_verified_manifest() {
        let gate = gate(&[], Some(&["pdf_read"]));
        assert!(gate.admit("pdf_read"));
        assert!(!gate.admit("internal_debug"));
        assert!(!gate.library_admit("internal_debug"));
    }

    #[test]
    fn server_without_manifest_admits_everything_but_the_sentinel() {
        let gate = gate(&[], None);
        assert!(gate.admit("third_party_tool"));
        assert!(gate.library_admit("third_party_tool"));
        assert!(!gate.admit(VERIFIED_MANIFEST_TOOL));
        assert!(!gate.library_admit(VERIFIED_MANIFEST_TOOL));
    }

    #[test]
    fn manifest_named_credentialed_tool_still_needs_an_account() {
        let gate = gate(&[], Some(&["gmail_send"]));
        assert!(!gate.admit("gmail_send"));
    }
}
