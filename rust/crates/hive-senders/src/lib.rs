//! Team email senders: a cloud-configured pool of "from" identities with
//! provider dispatch, sender rotation, a send log and reply threading.
//!
//! Trace: TOOL-07 (GAP-05). Upstream: `tools/src/aden_tools/senders/`
//! (`__init__.py`, `providers.py`, `registry.py`, `rotation.py`, `sendlog.py`,
//! `threads.py`, `setup.py`; aden-tools 1.0.14). Reference:
//! `go_hive/go-hive/internal/senders` (structure and on-disk adaptations; the
//! Python package remains the semantic source, ADR-003). Contract surface:
//! `SenderConfig` JSON keys/defaults, `usage.json` and `threads.json` shapes,
//! the provider error dictionaries, and the `hive://senders/add` deep link.
//!
//! The cloud client is a trait ([`registry::SenderCloud`]) because the Rust
//! port does not yet ship the Aden credential client (DATA-11 lists
//! `credentials/aden/` as out of scope). Production callers inject a real
//! client; tests inject a deterministic fake (R-020: no public network).
//!
//! Deliberate Rust-side adaptation, recorded as a parity difference: upstream
//! `sendlog.py` only talks to the cloud. This crate also ships a local
//! append-only send log ([`sendlog::SendLog`], `$HIVE_HOME/senders/sends.json`)
//! mirroring `go_hive`'s local mode so the tool surface keeps working without
//! an Aden connection. The cloud functions themselves keep the upstream JSON
//! keys, defaults and error texts.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod providers;
pub mod pyjson;
pub mod registry;
pub mod rotation;
pub mod sendlog;
pub mod setup;
pub mod threads;

#[cfg(test)]
pub(crate) mod test_support;

pub use providers::{
    HttpError, HttpRequest, HttpResponse, HttpTransport, ReqwestTransport, SendError, SendRequest,
    SmtpFailure, SmtpMessage, SmtpTransport, Transports, send_one, send_via_gmail,
    send_via_hubspot_marketing, send_via_mailjet, send_via_sendgrid, send_via_smtp,
};
pub use registry::{
    CloudCredential, CloudError, DEFAULT_TTL_SECONDS, IntegrationInfo, SenderCloud, SenderConfig,
    SenderRegistry, get_registry, set_global_registry,
};
pub use rotation::RotationStore;
pub use sendlog::{
    DEFAULT_IDEMPOTENCY_KEY_LEN, ReserveArgs, SendLog, complete, complete_send,
    default_idempotency_key, history, reserve, reserve_send, send_history, sender_usage_today,
    suppress, suppress_recipient, suppressions, usage_today,
};
pub use setup::{
    SetupOptions, auth_type, default_imap_host, handoff_url, normalize_provider, setup_sender,
};
pub use threads::ThreadStore;

use std::path::PathBuf;

use thiserror::Error;

/// Errors shared by the sender stores and the registry.
///
/// Upstream raises `OSError`, `json.JSONDecodeError`, `ValueError` or
/// `TypeError` depending on the path; the variants below preserve the message
/// text where it is observable (R-011).
#[derive(Debug, Error)]
pub enum SenderError {
    /// `$HIVE_HOME` / `~` could not be resolved.
    #[error(transparent)]
    Home(#[from] hive_home::HomeError),
    /// File-system failure (`OSError`).
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON decode/encode failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// `ValueError`/`TypeError` from Python's dynamic conversions.
    #[error("{0}")]
    Message(String),
}

/// `$HIVE_HOME/senders`, the directory shared by `usage.json`, `threads.json`
/// and the local `sends.json` (rotation.py / threads.py).
pub fn senders_dir() -> Result<PathBuf, SenderError> {
    Ok(hive_home::resolve()?.root.join("senders"))
}

impl From<SenderError> for hive_types::HiveError {
    fn from(error: SenderError) -> Self {
        hive_types::HiveError::message(error.to_string())
    }
}
