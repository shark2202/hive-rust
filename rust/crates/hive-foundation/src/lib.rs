//! Foundation utilities mirrored from the upstream runtime.
//!
//! Trace: FND-02–FND-09, FND-11–FND-13. Upstream: `framework/utils/`,
//! `framework/config.py`, `framework/observability/`, `framework/host/runtime_health.py`.

#![forbid(unsafe_code)]

pub mod atomicfs;
pub mod attachments;
pub mod clock;
pub mod logging;
pub mod netguard;
pub mod observability;
pub mod platform;
pub mod pyenv;
pub mod runtimehealth;
pub mod text;
pub mod version;
