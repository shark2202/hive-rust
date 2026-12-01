//! Credential store core: models, encrypted file storage, template resolution,
//! key bootstrap, validation and the store facade.
//!
//! Trace: DATA-09/DATA-10. Upstream: `framework/credentials/{models,catalog,
//! key_storage,storage,template,validation,store,provider}.py`; reference
//! `go_hive/go-hive/internal/credentials` (models, fernet, storage, store,
//! template, catalog, keys, bootstrap, shell). Fernet wire format is
//! byte-compatible with `cryptography.fernet` (0x80 version, 8-byte
//! timestamp, 16-byte IV, AES-128-CBC + PKCS7, HMAC-SHA256, padded
//! URL-safe base64).
//!
//! The named local-account registry lives in [`local`] (DATA-11 / REG-137,
//! `framework/credentials/local/`). Deliberately out of scope here: `oauth2/`,
//! `aden/`, the `hive-cred` CLI, interactive setup and shell-config writers.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod catalog;
pub mod errors;
pub mod fernet;
pub mod key_storage;
pub mod local;
pub mod models;
pub mod provider;
pub mod shell;
pub mod specs_generated;
pub mod storage;
pub mod store;
pub mod template;
pub mod validation;

pub use errors::CredentialError;
pub use fernet::{Fernet, FernetError};
pub use local::{LocalAccountInfo, LocalCredentialRegistry};
pub use models::{
    CredentialIdentity, CredentialKey, CredentialKeys, CredentialObject, CredentialType,
    CredentialUsageSpec, SecretString, utc_now,
};
pub use provider::{BearerTokenProvider, CredentialProvider, StaticProvider};
pub use storage::{
    CompositeStorage, CredentialStorage, EncryptedFileStorage, EnvSource, EnvVarStorage,
    InMemoryStorage, ProcessEnv,
};
pub use store::CredentialStore;
pub use template::TemplateResolver;
