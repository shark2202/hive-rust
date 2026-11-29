//! Injectable clients and the shared route state.
//!
//! Trace: SRV-04/SRV-07. Parity: `framework/global_db/client.py` (the
//! `httpx` wrapper the proxy routes call) and `framework/crm/client.py`
//! (`setup_status`). Reference: `go_hive/go-hive/internal/globaldb/` and
//! `go_hive/go-hive/internal/server/routes_colony_workers_global.go`
//! (`ColonyWorkerDeps.GlobalDB` / `.CRMStatus`).
//!
//! # Seams
//!
//! * [`GlobalDataClient`] is the cloud `/v1/global-db/*` surface. The default
//!   methods express it in terms of [`GlobalDataClient::request`] (the same
//!   request primitives as the storage client); [`StorageGlobalClient`]
//!   overrides every method to delegate to `hive-storage`'s client, whose
//!   request builder is already parity-tested. Tests implement only `request`.
//! * [`CrmClient`] is the optional desktop CRM package (`setup_status`). It is
//!   `None` by default, which answers `501 crm_unavailable` exactly like a
//!   build without the CRM package (R-021).
//! * [`CrmChangeSink`] receives `/api/crm/changed` pings for republication on
//!   the global SSE channel. The default sink is inert: upstream publishing to
//!   zero subscribers is a successful no-op, and the host wires its event bus
//!   by implementing the trait.

use std::sync::Arc;

use async_trait::async_trait;
use hive_storage::StorageError;
use hive_storage::global_db::{Client as GlobalDbClient, Transport, quote_table};
use serde_json::{Map, Value, json};

use crate::errors::{
    CrmError, CrmStatusError, EXIT_NOT_FOUND, EXIT_NOT_SIGNED_IN, EXIT_PERMISSION, GlobalDbError,
    NOT_SIGNED_IN_MESSAGE,
};

/// The cloud global-DB surface the proxy routes need.
///
/// Every method returns the decoded JSON body untouched: the upstream proxy is
/// a pass-through and must not reshape backend payloads.
#[async_trait]
pub trait GlobalDataClient: Send + Sync {
    /// Issue an authenticated request. `path` is appended verbatim to the
    /// configured base URL; path segments supplied by callers are already
    /// percent-encoded with [`quote_table`].
    async fn request(
        &self,
        method: &str,
        path: &str,
        json: Option<&Value>,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, GlobalDbError>;

    /// `GET /v1/global-db/tables`.
    async fn list_tables(&self) -> Result<Value, GlobalDbError> {
        self.request("GET", "/v1/global-db/tables", None, None)
            .await
    }

    /// `GET /v1/global-db/tables/{table}/rows`.
    async fn list_rows(
        &self,
        table: &str,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, GlobalDbError> {
        let path = format!("/v1/global-db/tables/{}/rows", quote_table(table));
        self.request("GET", &path, None, params).await
    }

    /// `GET /v1/global-db/changes` (no `since` initializes the cursor only).
    async fn list_changes(&self, since: Option<&str>) -> Result<Value, GlobalDbError> {
        let since = since.filter(|value| !value.is_empty());
        let params: Vec<(&str, &str)> = since
            .map(|value| vec![("since", value)])
            .unwrap_or_default();
        self.request(
            "GET",
            "/v1/global-db/changes",
            None,
            if params.is_empty() {
                None
            } else {
                Some(&params)
            },
        )
        .await
    }

    /// `PATCH /v1/global-db/tables/{table}/rows`.
    async fn update_row(
        &self,
        table: &str,
        pk: &Map<String, Value>,
        updates: &Map<String, Value>,
    ) -> Result<Value, GlobalDbError> {
        let body = json!({
            "pk": Value::Object(pk.clone()),
            "updates": Value::Object(updates.clone()),
        });
        let path = format!("/v1/global-db/tables/{}/rows", quote_table(table));
        self.request("PATCH", &path, Some(&body), None).await
    }

    /// `POST /v1/global-db/query`.
    async fn query(&self, sql: &str, row_cap: Option<i64>) -> Result<Value, GlobalDbError> {
        let mut body = Map::new();
        body.insert("sql".to_string(), Value::String(sql.to_string()));
        if let Some(row_cap) = row_cap.filter(|cap| *cap != 0) {
            body.insert("row_cap".to_string(), Value::from(row_cap));
        }
        self.request(
            "POST",
            "/v1/global-db/query",
            Some(&Value::Object(body)),
            None,
        )
        .await
    }

    /// `POST /v1/global-db/sql`.
    async fn sql(&self, sql: &str) -> Result<Value, GlobalDbError> {
        self.request(
            "POST",
            "/v1/global-db/sql",
            Some(&json!({"sql": sql})),
            None,
        )
        .await
    }

    /// `POST /v1/global-db/upsert` (`mode="insert"` rejects conflicts).
    async fn upsert(
        &self,
        table: &str,
        row: &Map<String, Value>,
        mode: Option<&str>,
    ) -> Result<Value, GlobalDbError> {
        let mut body = Map::new();
        body.insert("table".to_string(), Value::String(table.to_string()));
        body.insert("row".to_string(), Value::Object(row.clone()));
        if let Some(mode) = mode.filter(|value| !value.is_empty()) {
            body.insert("mode".to_string(), Value::String(mode.to_string()));
        }
        self.request(
            "POST",
            "/v1/global-db/upsert",
            Some(&Value::Object(body)),
            None,
        )
        .await
    }
}

/// Real [`GlobalDataClient`] over `hive-storage`'s global-DB client.
///
/// The storage client builds the URL, `Authorization: jwt …` header and error
/// extraction exactly as the Python client does; this adapter only maps its
/// error type and drops the sync/async boundary. The injected [`Transport`] is
/// expected to be non-blocking or already run on a blocking executor, exactly
/// like the storage client's other callers.
#[derive(Clone)]
pub struct StorageGlobalClient {
    client: GlobalDbClient,
}

impl StorageGlobalClient {
    /// Wrap an existing storage client.
    pub fn from_client(client: GlobalDbClient) -> Self {
        Self { client }
    }

    /// Build from explicit credentials and a transport.
    pub fn new(
        base_url: impl Into<String>,
        jwt: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            client: GlobalDbClient::new(base_url, jwt, transport),
        }
    }

    /// Build from `HIVE_CLOUD_JWT` / `HIVE_CLOUD_BASE`.
    pub fn from_env(transport: Arc<dyn Transport>) -> Result<Self, GlobalDbError> {
        Ok(Self {
            client: GlobalDbClient::from_env(transport)?,
        })
    }
}

#[async_trait]
impl GlobalDataClient for StorageGlobalClient {
    async fn request(
        &self,
        method: &str,
        path: &str,
        json: Option<&Value>,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, GlobalDbError> {
        self.client
            .request(method, path, json, params)
            .map_err(GlobalDbError::from)
    }

    async fn list_tables(&self) -> Result<Value, GlobalDbError> {
        self.client.list_tables().map_err(GlobalDbError::from)
    }

    async fn list_rows(
        &self,
        table: &str,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, GlobalDbError> {
        self.client
            .list_rows(table, params)
            .map_err(GlobalDbError::from)
    }

    async fn list_changes(&self, since: Option<&str>) -> Result<Value, GlobalDbError> {
        self.client.list_changes(since).map_err(GlobalDbError::from)
    }

    async fn update_row(
        &self,
        table: &str,
        pk: &Map<String, Value>,
        updates: &Map<String, Value>,
    ) -> Result<Value, GlobalDbError> {
        self.client
            .update_row(table, pk, updates)
            .map_err(GlobalDbError::from)
    }

    async fn query(&self, sql: &str, row_cap: Option<i64>) -> Result<Value, GlobalDbError> {
        self.client.query(sql, row_cap).map_err(GlobalDbError::from)
    }

    async fn sql(&self, sql: &str) -> Result<Value, GlobalDbError> {
        self.client.sql(sql, None).map_err(GlobalDbError::from)
    }

    async fn upsert(
        &self,
        table: &str,
        row: &Map<String, Value>,
        mode: Option<&str>,
    ) -> Result<Value, GlobalDbError> {
        self.client
            .upsert(table, row, None, mode)
            .map_err(GlobalDbError::from)
    }
}

/// The optional desktop CRM package's status lookup.
#[async_trait]
pub trait CrmClient: Send + Sync {
    /// Upstream `framework.crm.client.setup_status`.
    async fn setup_status(&self) -> Result<Value, CrmStatusError>;
}

/// Real [`CrmClient`] over the same cloud transport.
///
/// The CRM package is desktop-only and is not part of the Rust port; the host
/// opts in by constructing this adapter. Upstream `CrmError` exit codes are
/// derived from the CRM CLI's status codes, so a backend 401/403/404 maps onto
/// the same 2/3/4 ladder the status route renders.
#[derive(Clone)]
pub struct StorageCrmClient {
    client: GlobalDbClient,
}

impl StorageCrmClient {
    /// Wrap an existing storage client.
    pub fn from_client(client: GlobalDbClient) -> Self {
        Self { client }
    }

    /// Build from explicit credentials and a transport.
    pub fn new(
        base_url: impl Into<String>,
        jwt: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            client: GlobalDbClient::new(base_url, jwt, transport),
        }
    }

    /// Build from `HIVE_CLOUD_JWT` / `HIVE_CLOUD_BASE`.
    pub fn from_env(transport: Arc<dyn Transport>) -> Result<Self, GlobalDbError> {
        Ok(Self {
            client: GlobalDbClient::from_env(transport)?,
        })
    }
}

#[async_trait]
impl CrmClient for StorageCrmClient {
    async fn setup_status(&self) -> Result<Value, CrmStatusError> {
        match self.client.request("GET", "/v1/crm/status", None, None) {
            Ok(value) => Ok(value),
            Err(StorageError::NotSignedIn(message)) => {
                Err(CrmError::new(message, "not_signed_in", EXIT_NOT_SIGNED_IN).into())
            }
            Err(StorageError::GlobalDb { message, status }) => match status {
                Some(401) => {
                    Err(CrmError::new(message, "not_signed_in", EXIT_NOT_SIGNED_IN).into())
                }
                Some(403) => {
                    Err(CrmError::new(message, "permission_denied", EXIT_PERMISSION).into())
                }
                Some(404) => Err(CrmError::new(message, "not_found", EXIT_NOT_FOUND).into()),
                _ => Err(GlobalDbError::Backend { message, status }.into()),
            },
            Err(other) => Err(GlobalDbError::from(other).into()),
        }
    }
}

/// Receives a validated `/api/crm/changed` ping.
#[async_trait]
pub trait CrmChangeSink: Send + Sync {
    /// Republish `entities` (already filtered, deduped and sorted) plus the
    /// `schema` flag on the global SSE channel.
    async fn publish_crm_changed(&self, entities: &[String], schema: bool);
}

/// Default sink: publishing to zero subscribers, the upstream no-op case.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopCrmChangeSink;

#[async_trait]
impl CrmChangeSink for NoopCrmChangeSink {
    async fn publish_crm_changed(&self, _entities: &[String], _schema: bool) {}
}

/// Shared state for the global-data/CRM route group. Cheap to clone.
#[derive(Clone)]
pub struct GroupState {
    global: Option<Arc<dyn GlobalDataClient>>,
    crm: Option<Arc<dyn CrmClient>>,
    crm_changes: Arc<dyn CrmChangeSink>,
}

impl Default for GroupState {
    fn default() -> Self {
        Self::new()
    }
}

impl GroupState {
    /// No cloud client and no CRM package: every proxy answers the upstream
    /// signed-out 401, and the CRM status route answers `501 crm_unavailable`.
    pub fn new() -> Self {
        Self {
            global: None,
            crm: None,
            crm_changes: Arc::new(NoopCrmChangeSink),
        }
    }

    /// Install the cloud global-DB client.
    pub fn with_global_client(mut self, client: Arc<dyn GlobalDataClient>) -> Self {
        self.global = Some(client);
        self
    }

    /// Install the optional CRM status client.
    pub fn with_crm_client(mut self, client: Arc<dyn CrmClient>) -> Self {
        self.crm = Some(client);
        self
    }

    /// Install the `/api/crm/changed` publisher.
    pub fn with_crm_change_sink(mut self, sink: Arc<dyn CrmChangeSink>) -> Self {
        self.crm_changes = sink;
        self
    }

    /// The global-DB client, or the canonical signed-out error.
    pub fn global_client(&self) -> Result<&Arc<dyn GlobalDataClient>, GlobalDbError> {
        self.global
            .as_ref()
            .ok_or_else(|| GlobalDbError::NotSignedIn(NOT_SIGNED_IN_MESSAGE.to_string()))
    }

    /// The CRM client, when this build has one.
    pub fn crm_client(&self) -> Option<&Arc<dyn CrmClient>> {
        self.crm.as_ref()
    }

    /// The `/api/crm/changed` publisher.
    pub fn crm_change_sink(&self) -> &Arc<dyn CrmChangeSink> {
        &self.crm_changes
    }
}

#[cfg(test)]
mod tests {
    // The real adapters are exercised through `hive-storage`'s recording
    // transport; no network is touched.
    use super::*;
    use hive_storage::global_db::HttpResponse;
    use hive_storage::global_db::client::RecordingTransport;
    use serde_json::json;

    fn fake_transport(status: u16, body: &[u8]) -> Arc<RecordingTransport> {
        Arc::new(RecordingTransport::new(HttpResponse {
            status,
            body: body.to_vec(),
        }))
    }

    #[tokio::test]
    async fn storage_global_client_delegates_and_quotes_paths() {
        let transport = fake_transport(200, br#"{"rows": []}"#);
        let client = StorageGlobalClient::new("https://api.example.com/", "tok", transport.clone());
        let value = client
            .list_rows("a b", Some(&[("limit", "1")]))
            .await
            .unwrap();
        assert_eq!(value, json!({"rows": []}));
        let requests = transport.requests();
        assert_eq!(
            requests[0].url,
            "https://api.example.com/v1/global-db/tables/a%20b/rows?limit=1"
        );
        assert!(
            requests[0]
                .headers
                .contains(&("Authorization".to_string(), "jwt tok".to_string()))
        );
    }

    #[tokio::test]
    async fn storage_global_client_maps_errors_and_omits_zero_row_cap() {
        let transport = fake_transport(200, b"{}");
        let client = StorageGlobalClient::new("https://x", "tok", transport.clone());
        client.query("SELECT 1", Some(0)).await.unwrap();
        let body: Value =
            serde_json::from_slice(transport.requests()[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body, json!({"sql": "SELECT 1"}));

        let transport = fake_transport(401, b"{}");
        let client = StorageGlobalClient::new("https://x", "tok", transport);
        match client.list_tables().await.unwrap_err() {
            GlobalDbError::NotSignedIn(message) => assert!(message.contains("401")),
            other => panic!("unexpected error: {other:?}"),
        }

        let transport = fake_transport(409, br#"{"error":{"message":"duplicate key"}}"#);
        let client = StorageGlobalClient::new("https://x", "tok", transport);
        match client.list_tables().await.unwrap_err() {
            GlobalDbError::Backend { message, status } => {
                assert_eq!(message, "duplicate key");
                assert_eq!(status, Some(409));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn storage_crm_client_maps_status_ladder() {
        let ok = StorageCrmClient::new(
            "https://x",
            "tok",
            fake_transport(200, br#"{"configured": true}"#),
        );
        assert_eq!(
            ok.setup_status().await.unwrap(),
            json!({"configured": true})
        );

        for (status, want_exit) in [
            (401, EXIT_NOT_SIGNED_IN),
            (403, EXIT_PERMISSION),
            (404, EXIT_NOT_FOUND),
        ] {
            let client = StorageCrmClient::new(
                "https://x",
                "tok",
                fake_transport(status, br#"{"error":{"message":"crm"}}"#),
            );
            match client.setup_status().await.unwrap_err() {
                CrmStatusError::Crm(error) => {
                    assert_eq!(error.exit_code, want_exit, "status {status}");
                    if status == 401 {
                        // The storage client maps 401 to `NotSignedIn` before
                        // reading the body; its message is the canonical
                        // sign-in rejection.
                        assert!(error.message.contains("401"), "{}", error.message);
                    } else {
                        assert_eq!(error.message, "crm");
                    }
                }
                other => panic!("unexpected error: {other:?}"),
            }
        }

        let client = StorageCrmClient::new(
            "https://x",
            "tok",
            fake_transport(500, br#"{"error":{"message":"boom"}}"#),
        );
        match client.setup_status().await.unwrap_err() {
            CrmStatusError::Global(GlobalDbError::Backend { message, status }) => {
                assert_eq!(message, "boom");
                assert_eq!(status, Some(500));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
