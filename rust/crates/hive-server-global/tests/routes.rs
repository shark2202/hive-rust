//! HTTP contract tests for the global-data/CRM route group.
//!
//! Every route is driven in-process with `tower::ServiceExt::oneshot`; the
//! cloud backend is a fake [`GlobalDataClient`] that records the exact
//! request the storage client would send. No network, no process environment,
//! no real credentials (R-020).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use hive_server_global::{
    CrmChangeSink, CrmClient, CrmError, CrmStatusError, EXIT_NOT_FOUND, EXIT_NOT_SIGNED_IN,
    EXIT_PERMISSION, GlobalDataClient, GlobalDbError, GroupState, NOT_SIGNED_IN_MESSAGE,
    router_with,
};
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Clone, Debug)]
struct Call {
    method: String,
    path: String,
    params: Vec<(String, String)>,
    body: Option<Value>,
}

type Responder = dyn Fn(&Call) -> Result<Value, GlobalDbError> + Send + Sync;

struct FakeGlobal {
    calls: Mutex<Vec<Call>>,
    responder: Box<Responder>,
}

impl FakeGlobal {
    fn new<F>(responder: F) -> Arc<Self>
    where
        F: Fn(&Call) -> Result<Value, GlobalDbError> + Send + Sync + 'static,
    {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            responder: Box::new(responder),
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn calls_to(&self, method: &str, path: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| call.method == method && call.path == path)
            .collect()
    }

    fn last(&self) -> Call {
        self.calls()
            .pop()
            .expect("fake backend received no request")
    }
}

#[async_trait]
impl GlobalDataClient for FakeGlobal {
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, GlobalDbError> {
        let call = Call {
            method: method.to_string(),
            path: path.to_string(),
            params: params
                .map(|params| {
                    params
                        .iter()
                        .map(|(key, value)| (key.to_string(), value.to_string()))
                        .collect()
                })
                .unwrap_or_default(),
            body: body.cloned(),
        };
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(call.clone());
        (self.responder)(&call)
    }
}

struct FakeCrm {
    result: Result<Value, CrmStatusError>,
}

#[async_trait]
impl CrmClient for FakeCrm {
    async fn setup_status(&self) -> Result<Value, CrmStatusError> {
        self.result.clone()
    }
}

#[derive(Default)]
struct FakeSink {
    published: Mutex<Vec<(Vec<String>, bool)>>,
}

#[async_trait]
impl CrmChangeSink for FakeSink {
    async fn publish_crm_changed(&self, entities: &[String], schema: bool) {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((entities.to_vec(), schema));
    }
}

fn leads_meta() -> Value {
    json!({
        "table": "leads",
        "columns": [
            {"name": "lead_id", "type": "text", "notnull": true, "pk": 1, "dflt_value": null},
            {"name": "name", "type": "text", "notnull": false, "pk": 0, "dflt_value": null},
            {"name": "email", "type": "text", "notnull": false, "pk": 0, "dflt_value": null},
            {"name": "linkedin_url", "type": "text", "notnull": false, "pk": 0, "dflt_value": null},
            {"name": "status", "type": "text", "notnull": false, "pk": 0, "dflt_value": null}
        ],
        "primary_key": ["lead_id"],
        "rows": [],
        "total": 0,
        "limit": 1,
        "offset": 0
    })
}

fn widgets_meta() -> Value {
    json!({
        "table": "widgets",
        "columns": [
            {"name": "id", "type": "text", "notnull": true, "pk": 1, "dflt_value": null},
            {"name": "name", "type": "text", "notnull": false, "pk": 0, "dflt_value": null}
        ],
        "primary_key": ["id"],
        "rows": [],
        "total": 0,
        "limit": 1,
        "offset": 0
    })
}

fn no_pk_meta() -> Value {
    json!({
        "table": "logs",
        "columns": [{"name": "message", "type": "text", "notnull": false, "pk": 0, "dflt_value": null}],
        "primary_key": [],
        "rows": [],
        "total": 0,
        "limit": 1,
        "offset": 0
    })
}

#[derive(Default)]
struct Backend {
    conflict: bool,
    total: Option<Value>,
    query_rows: Option<Value>,
    fk_rows: Option<Value>,
    tables: Option<Value>,
    error: Option<GlobalDbError>,
    meta: Option<Value>,
}

impl Backend {
    fn respond(&self, call: &Call) -> Result<Value, GlobalDbError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        match (call.method.as_str(), call.path.as_str()) {
            ("GET", "/v1/global-db/tables") => Ok(self
                .tables
                .clone()
                .unwrap_or_else(|| json!({"tables": [{"name": "leads", "row_count": 3}]}))),
            ("GET", "/v1/global-db/changes") => Ok(json!({
                "cursor": "2026-07-20 01:02:03.000004+00",
                "covered": ["interactions", "leads"],
                "truncated": false,
                "tables": {"leads": {"count": 1, "rows": [{"pk": {"lead_id": "x"}, "op": "update"}]}}
            })),
            ("GET", path) if path.ends_with("/widgets/rows") => {
                Ok(self.meta.clone().unwrap_or_else(widgets_meta))
            }
            ("GET", path) if path.ends_with("/rows") => {
                Ok(self.meta.clone().unwrap_or_else(leads_meta))
            }
            ("POST", "/v1/global-db/upsert") => {
                if self.conflict {
                    Err(GlobalDbError::conflict(
                        "A row with this key already exists in 'leads'.",
                    ))
                } else {
                    Ok(json!({"success": true, "inserted": 1}))
                }
            }
            ("POST", "/v1/global-db/query") => {
                let sql = call
                    .body
                    .as_ref()
                    .and_then(|body| body.get("sql"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if sql.contains(" AS total") {
                    Ok(json!({"rows": [{"total": self.total.clone().unwrap_or(json!(1))}]}))
                } else if sql.contains("information_schema") {
                    Ok(json!({"rows": self.fk_rows.clone().unwrap_or_else(|| json!([]))}))
                } else {
                    Ok(json!({
                        "rows": self.query_rows.clone().unwrap_or_else(|| json!([{"id": 1, "name": "Jane"}]))
                    }))
                }
            }
            ("POST", "/v1/global-db/sql") => Ok(json!({"rowCount": 1})),
            ("PATCH", path) if path.ends_with("/rows") => Ok(json!({"updated": 1})),
            ("GET", "/v1/crm/grid/schema") => Ok(json!({"entities": ["people", "organizations"]})),
            _ if call.path.starts_with("/v1/crm/") => Ok(json!({"proxied": call.path})),
            _ => Err(GlobalDbError::Backend {
                message: call.path.clone(),
                status: Some(404),
            }),
        }
    }
}

fn state_with_backend(backend: &Arc<Backend>) -> (Arc<FakeGlobal>, GroupState) {
    let backend = backend.clone();
    let fake = FakeGlobal::new(move |call| backend.respond(call));
    let state = GroupState::new().with_global_client(fake.clone());
    (fake, state)
}

async fn call_raw(
    state: &GroupState,
    method: &str,
    uri: &str,
    raw: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if !raw.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder.body(Body::from(raw)).unwrap();
    let response = router_with(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn http_call(
    state: &GroupState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let raw = body
        .map(|body| body.to_string().into_bytes())
        .unwrap_or_default();
    call_raw(state, method, uri, raw).await
}

// ---------------------------------------------------------------------------
// Global data: list / changes / rows / update
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_tables_is_a_passthrough() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(&state, "GET", "/api/global/data/tables", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tables"][0]["name"], "leads");
    assert_eq!(fake.last().path, "/v1/global-db/tables");
}

#[tokio::test]
async fn no_global_client_answers_the_signed_out_envelope() {
    let state = GroupState::new();
    for uri in [
        "/api/global/data/tables",
        "/api/global/data/changes",
        "/api/global/data/foreign-keys",
        "/api/crm/grid/schema",
        "/api/crm/grid/people/p-1",
    ] {
        let (status, body) = http_call(&state, "GET", uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        assert_eq!(body["signed_out"], true, "{uri}");
        assert_eq!(body["error"], NOT_SIGNED_IN_MESSAGE, "{uri}");
    }
}

#[tokio::test]
async fn local_validation_precedes_the_signed_out_check() {
    let state = GroupState::new();
    let (status, body) = call_raw(
        &state,
        "PATCH",
        "/api/global/data/tables/leads/rows",
        b"not json".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid JSON body"}));

    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/query",
        Some(json!({"limit": null})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid limit/offset"}));

    let (status, body) = http_call(
        &state,
        "DELETE",
        "/api/global/data/tables/leads/rows",
        Some(json!({"pk": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "pk must be a non-empty object"}));

    // A locally valid request still reaches the signed-out envelope.
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/query",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["signed_out"], true);
}

#[tokio::test]
async fn backend_status_passes_through_and_transport_is_a_generic_502() {
    let backend = Arc::new(Backend {
        error: Some(GlobalDbError::Backend {
            message: "no such table".to_string(),
            status: Some(404),
        }),
        ..Backend::default()
    });
    let (_fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(&state, "GET", "/api/global/data/tables", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "no such table"}));

    let backend = Arc::new(Backend {
        error: Some(GlobalDbError::Transport("dns".to_string())),
        ..Backend::default()
    });
    let (_fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(&state, "GET", "/api/global/data/tables", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, json!({"error": "global_db_proxy_error"}));
}

#[tokio::test]
async fn changes_init_omits_since_and_cursor_is_forwarded() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);

    let (status, body) = http_call(&state, "GET", "/api/global/data/changes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cursor"], "2026-07-20 01:02:03.000004+00");
    let call = fake.last();
    assert_eq!(call.path, "/v1/global-db/changes");
    assert!(call.params.is_empty());

    let (status, _) = http_call(
        &state,
        "GET",
        "/api/global/data/changes?since=2026-07-20+01%3A02%3A03.000004%2B00",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let call = fake.last();
    assert_eq!(
        call.params,
        vec![(
            "since".to_string(),
            "2026-07-20 01:02:03.000004+00".to_string()
        )]
    );
}

#[tokio::test]
async fn table_rows_forwards_exactly_the_four_grid_params() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "GET",
        "/api/global/data/tables/leads/rows?limit=5&offset=2&order_by=name&order_dir=desc&ignored=1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["table"], "leads");
    let call = fake.last();
    assert_eq!(call.path, "/v1/global-db/tables/leads/rows");
    assert_eq!(
        call.params,
        vec![
            ("limit".to_string(), "5".to_string()),
            ("offset".to_string(), "2".to_string()),
            ("order_by".to_string(), "name".to_string()),
            ("order_dir".to_string(), "desc".to_string()),
        ]
    );
}

#[tokio::test]
async fn table_segments_are_percent_encoded() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, _) = http_call(&state, "GET", "/api/global/data/tables/a%20b/rows", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.last().path, "/v1/global-db/tables/a%20b/rows");
}

#[tokio::test]
async fn update_row_forwards_pk_and_updates() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);

    let (status, body) = http_call(
        &state,
        "PATCH",
        "/api/global/data/tables/leads/rows",
        Some(json!({"pk": {"lead_id": "x"}, "updates": {"name": "Renamed"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"updated": 1}));
    let call = fake.last();
    assert_eq!(call.method, "PATCH");
    assert_eq!(call.path, "/v1/global-db/tables/leads/rows");
    assert_eq!(
        call.body,
        Some(json!({"pk": {"lead_id": "x"}, "updates": {"name": "Renamed"}}))
    );

    let (status, body) = call_raw(
        &state,
        "PATCH",
        "/api/global/data/tables/leads/rows",
        b"not json".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid JSON body"}));

    let (status, body) = http_call(
        &state,
        "PATCH",
        "/api/global/data/tables/leads/rows",
        Some(json!({"pk": ["x"], "updates": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "pk and updates must be objects"}));

    // An absent pk/updates pair becomes two empty objects, matching
    // `body.get("pk") or {}`.
    let (status, _) = http_call(
        &state,
        "PATCH",
        "/api/global/data/tables/leads/rows",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.last().body, Some(json!({"pk": {}, "updates": {}})));
}

// ---------------------------------------------------------------------------
// Global data: query / group-counts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn query_builds_grid_envelope_and_drops_unknown_order_by() {
    let backend = Arc::new(Backend {
        total: Some(json!(7)),
        ..Backend::default()
    });
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/query",
        Some(json!({
            "filter": [{"column": "name", "op": "eq", "value": "Jane"}],
            "search": "Jan",
            "order_by": "ghost",
            "order_dir": "desc",
            "limit": 500,
            "offset": 3
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["table"], "leads");
    assert_eq!(body["total"], 7);
    assert_eq!(body["limit"], 500);
    assert_eq!(body["offset"], 3);
    assert_eq!(body["primary_key"], json!(["lead_id"]));
    assert_eq!(body["columns"].as_array().unwrap().len(), 5);
    assert_eq!(body["rows"], json!([{"id": 1, "name": "Jane"}]));

    let queries = fake.calls_to("POST", "/v1/global-db/query");
    assert_eq!(queries.len(), 2, "one select + one count");
    let select = queries[0].body.as_ref().unwrap()["sql"].as_str().unwrap();
    let count = queries[1].body.as_ref().unwrap()["sql"].as_str().unwrap();
    assert!(!select.contains("ORDER BY"), "unknown order_by dropped");
    assert!(select.contains("LIMIT 500 OFFSET 3"));
    assert!(select.contains("\"name\" = 'Jane'"));
    assert!(select.contains("ILIKE"));
    assert!(count.contains("count(*) AS total"));
    assert_eq!(queries[0].body.as_ref().unwrap()["row_cap"], 500);
}

#[tokio::test]
async fn query_clamps_pagination() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/query",
        Some(json!({"limit": 0, "offset": -5})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], 1);
    assert_eq!(body["offset"], 0);
    let queries = fake.calls_to("POST", "/v1/global-db/query");
    let select = queries[0].body.as_ref().unwrap()["sql"].as_str().unwrap();
    assert!(select.contains("LIMIT 1 OFFSET 0"));
}

#[tokio::test]
async fn query_rejects_bad_filters_and_invalid_pagination() {
    let backend = Arc::new(Backend::default());
    let (_fake, state) = state_with_backend(&backend);
    let cases = [
        (json!({"filter": {"a": 1}}), "filter must be a list"),
        (json!({"filter": [1]}), "each filter must be an object"),
        (
            json!({"filter": [{"column": "name", "op": 5}]}),
            "unsupported filter op: 5",
        ),
        (json!({"limit": null}), "invalid limit/offset"),
        (json!({"offset": "nope"}), "invalid limit/offset"),
    ];
    for (body, message) in cases {
        let (status, response) = http_call(
            &state,
            "POST",
            "/api/global/data/tables/leads/query",
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(response["error"], message, "{body}");
    }
}

#[tokio::test]
async fn query_rejects_an_identifier_that_escapes_the_allow_list() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/query",
        Some(json!({"filter": [{"column": "name; DROP TABLE leads", "op": "eq", "value": 1}]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("invalid identifier"),
        "{}",
        body
    );
    // Nothing beyond the schema probe reached the backend.
    let queries = fake.calls_to("POST", "/v1/global-db/query");
    assert!(queries.is_empty());
}

#[tokio::test]
async fn query_rejects_a_traversing_table_name() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads%22/query",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("invalid identifier")
    );
    // The probe percent-encoded the table; no raw identifier reached SQL.
    assert!(
        fake.calls()
            .iter()
            .all(|call| !call.path.contains("leads\""))
    );
}

#[tokio::test]
async fn group_counts_projects_value_and_count() {
    let backend = Arc::new(Backend {
        query_rows: Some(json!([
            {"value": "won", "count": 4},
            {"value": "lost", "count": "nope"},
            {"value": null, "count": 1}
        ])),
        ..Backend::default()
    });
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/group-counts",
        Some(json!({"group_by": "status"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["table"], "leads");
    assert_eq!(body["group_by"], "status");
    assert_eq!(
        body["groups"],
        json!([
            {"value": "won", "count": 4},
            {"value": "lost", "count": 0},
            {"value": null, "count": 1}
        ])
    );
    let query = fake.calls_to("POST", "/v1/global-db/query");
    assert_eq!(query.len(), 1);
    assert_eq!(query[0].body.as_ref().unwrap()["row_cap"], 200);
    assert!(
        query[0].body.as_ref().unwrap()["sql"]
            .as_str()
            .unwrap()
            .contains("LIMIT 200")
    );
}

#[tokio::test]
async fn group_counts_requires_a_string_group_by() {
    let backend = Arc::new(Backend::default());
    let (_fake, state) = state_with_backend(&backend);

    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/group-counts",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "group_by is required"}));

    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/group-counts",
        Some(json!({"group_by": 5})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid identifier: 5"}));
}

// ---------------------------------------------------------------------------
// Global data: insert / delete / foreign keys
// ---------------------------------------------------------------------------

#[tokio::test]
async fn insert_lead_derives_the_linkedin_slug() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/rows",
        Some(json!({"row": {"name": "Jane", "linkedin_url": "https://www.linkedin.com/in/jane/"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"inserted": 1, "pk": {"lead_id": "linkedin.com/in/jane"}})
    );
    let upsert = fake.calls_to("POST", "/v1/global-db/upsert");
    assert_eq!(upsert.len(), 1);
    let payload = upsert[0].body.as_ref().unwrap();
    assert_eq!(payload["mode"], "insert");
    assert_eq!(payload["row"]["lead_id"], "linkedin.com/in/jane");
}

#[tokio::test]
async fn insert_lead_without_identifier_is_rejected_before_the_backend() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/rows",
        Some(json!({"row": {"name": "No Id"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("email or LinkedIn")
    );
    assert!(fake.calls_to("POST", "/v1/global-db/upsert").is_empty());
}

#[tokio::test]
async fn insert_conflict_maps_to_409_with_the_attempted_pk() {
    let backend = Arc::new(Backend {
        conflict: true,
        ..Backend::default()
    });
    let (_fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/rows",
        Some(json!({"row": {"name": "Dup", "email": "dup@x.com"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "conflict");
    assert_eq!(body["pk"], json!({"lead_id": "dup@x.com"}));
    assert_eq!(
        body["message"],
        "A row with this key already exists in 'leads'."
    );
}

#[tokio::test]
async fn insert_rejects_unknown_columns() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/leads/rows",
        Some(json!({"row": {"name": "X", "bogus": 1, "other": 2, "lead_id": "l"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error": "unknown columns: ['bogus', 'other']"})
    );
    assert!(fake.calls_to("POST", "/v1/global-db/upsert").is_empty());
}

#[tokio::test]
async fn insert_non_lead_text_pk_mints_a_hex_uuid() {
    let backend = Arc::new(Backend {
        meta: Some(widgets_meta()),
        ..Backend::default()
    });
    let (fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/global/data/tables/widgets/rows",
        Some(json!({"row": {"name": "W"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = body["pk"]["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()));
    let upsert = fake.calls_to("POST", "/v1/global-db/upsert");
    assert_eq!(upsert[0].body.as_ref().unwrap()["row"]["id"], id);
}

#[tokio::test]
async fn delete_row_builds_sql_and_validates_the_pk() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);

    let (status, body) = http_call(
        &state,
        "DELETE",
        "/api/global/data/tables/leads/rows",
        Some(json!({"pk": {"lead_id": "x"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"deleted": 1}));
    let sql = fake.last().body.unwrap()["sql"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(sql, "DELETE FROM \"leads\" WHERE \"lead_id\" = 'x'");

    for (body, message) in [
        (
            json!({"pk": {}}),
            "pk must be a non-empty object".to_string(),
        ),
        (
            json!({"pk": {"name": "x"}}),
            "missing primary key columns: ['lead_id']".to_string(),
        ),
        (
            json!({"name": "x"}),
            "pk must be a non-empty object".to_string(),
        ),
    ] {
        let (status, response) = http_call(
            &state,
            "DELETE",
            "/api/global/data/tables/leads/rows",
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(response["error"], message, "{body}");
    }
}

#[tokio::test]
async fn delete_row_requires_a_primary_key() {
    let backend = Arc::new(Backend {
        meta: Some(no_pk_meta()),
        ..Backend::default()
    });
    let (_fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(
        &state,
        "DELETE",
        "/api/global/data/tables/logs/rows",
        Some(json!({"pk": {"message": "x"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "table 'logs' has no primary key"}));
}

#[tokio::test]
async fn foreign_keys_project_information_schema_columns() {
    let backend = Arc::new(Backend {
        fk_rows: Some(json!([{
            "table_name": "interactions",
            "column_name": "lead_id",
            "ref_table": "leads",
            "ref_column": "lead_id"
        }])),
        ..Backend::default()
    });
    let (_fake, state) = state_with_backend(&backend);
    let (status, body) = http_call(&state, "GET", "/api/global/data/foreign-keys", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"foreign_keys": [{
            "table": "interactions",
            "column": "lead_id",
            "ref_table": "leads",
            "ref_column": "lead_id"
        }]})
    );
}

// ---------------------------------------------------------------------------
// CRM status / grid proxy / changed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn crm_status_is_unavailable_by_default() {
    let state = GroupState::new();
    let (status, body) = http_call(&state, "GET", "/api/global/crm/status", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(
        body,
        json!({"error": "CRM is not available in this build", "code": "crm_unavailable"})
    );
}

#[tokio::test]
async fn crm_status_maps_exit_codes_and_passes_success_through() {
    let ok = GroupState::new().with_crm_client(Arc::new(FakeCrm {
        result: Ok(json!({"configured": true})),
    }));
    let (status, body) = http_call(&ok, "GET", "/api/global/crm/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"configured": true}));

    for (exit_code, want_status, signed_out) in [
        (EXIT_NOT_SIGNED_IN, StatusCode::UNAUTHORIZED, true),
        (EXIT_PERMISSION, StatusCode::FORBIDDEN, false),
        (EXIT_NOT_FOUND, StatusCode::NOT_FOUND, false),
        (99, StatusCode::BAD_REQUEST, false),
    ] {
        let state = GroupState::new().with_crm_client(Arc::new(FakeCrm {
            result: Err(CrmStatusError::Crm(CrmError::new(
                "crm failed",
                "crm_code",
                exit_code,
            ))),
        }));
        let (status, body) = http_call(&state, "GET", "/api/global/crm/status", None).await;
        assert_eq!(status, want_status, "exit {exit_code}");
        assert_eq!(body["error"], "crm failed");
        assert_eq!(body["code"], "crm_code");
        assert_eq!(body["signed_out"], signed_out);
    }

    let state = GroupState::new().with_crm_client(Arc::new(FakeCrm {
        result: Err(CrmStatusError::Global(GlobalDbError::Transport(
            "dns".to_string(),
        ))),
    }));
    let (status, body) = http_call(&state, "GET", "/api/global/crm/status", None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, json!({"error": "global_db_proxy_error"}));
}

#[tokio::test]
async fn crm_grid_proxy_forwards_methods_paths_and_bodies() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);

    let (status, body) = http_call(&state, "GET", "/api/crm/grid/schema", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["entities"], json!(["people", "organizations"]));
    assert_eq!(fake.last().path, "/v1/crm/grid/schema");

    let (status, _) = http_call(
        &state,
        "POST",
        "/api/crm/grid/people/query",
        Some(json!({"filter": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let call = fake.last();
    assert_eq!(call.method, "POST");
    assert_eq!(call.path, "/v1/crm/grid/people/query");
    assert_eq!(call.body, Some(json!({"filter": []})));

    let (status, _) = http_call(&state, "GET", "/api/crm/grid/people/p-1", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.last().path, "/v1/crm/grid/people/p-1");

    let (status, _) = http_call(
        &state,
        "POST",
        "/api/crm/grid/people",
        Some(json!({"fields": {"name": "X"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.last().path, "/v1/crm/grid/people");

    let (status, _) = http_call(
        &state,
        "PATCH",
        "/api/crm/grid/people/p-1",
        Some(json!({"fields": {"name": "X"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let call = fake.last();
    assert_eq!(call.method, "PATCH");
    assert_eq!(call.path, "/v1/crm/grid/people/p-1");

    let (status, _) = http_call(&state, "DELETE", "/api/crm/grid/people/p-1", None).await;
    assert_eq!(status, StatusCode::OK);
    let call = fake.last();
    assert_eq!(call.method, "DELETE");
    assert_eq!(call.path, "/v1/crm/grid/people/p-1");
    assert_eq!(call.body, None);

    let (status, _) = http_call(
        &state,
        "POST",
        "/api/crm/grid/people/p-1/stage",
        Some(json!({"value": "won"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.last().path, "/v1/crm/grid/people/p-1/stage");

    for path in ["/api/crm/claim", "/api/crm/release"] {
        let (status, _) = http_call(&state, "POST", path, Some(json!({"ids": ["p-1"]}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            fake.last().path,
            format!("/v1/crm{}", &path["/api/crm".len()..])
        );
    }
}

#[tokio::test]
async fn crm_grid_proxy_quotes_path_segments() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);
    let (status, _) = http_call(&state, "GET", "/api/crm/grid/a%20b/p%201", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fake.last().path, "/v1/crm/grid/a%20b/p%201");
}

#[tokio::test]
async fn crm_proxy_body_handling_matches_upstream() {
    let backend = Arc::new(Backend::default());
    let (fake, state) = state_with_backend(&backend);

    let (status, body) =
        call_raw(&state, "POST", "/api/crm/grid/people", b"not json".to_vec()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid JSON body"}));

    // DELETE tolerates an unparseable body and forwards no body.
    let (status, _) = call_raw(
        &state,
        "DELETE",
        "/api/crm/grid/people/p-1",
        b"not json".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let call = fake.last();
    assert_eq!(call.path, "/v1/crm/grid/people/p-1");
    assert_eq!(call.body, None);
}

#[tokio::test]
async fn crm_changed_filters_dedupes_sorts_and_publishes() {
    let sink = Arc::new(FakeSink::default());
    let state = GroupState::new().with_crm_change_sink(sink.clone());
    let (status, body) = http_call(
        &state,
        "POST",
        "/api/crm/changed",
        Some(json!({
            "entities": ["people", "bogus", "people", "organizations", 5],
            "schema": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"ok": true}));
    let published = sink.published.lock().unwrap().clone();
    assert_eq!(
        published,
        vec![(
            vec!["organizations".to_string(), "people".to_string()],
            true
        )]
    );

    // A malformed ping still succeeds with an empty entity list.
    let (status, body) = call_raw(&state, "POST", "/api/crm/changed", b"not json".to_vec()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"ok": true}));
    let published = sink.published.lock().unwrap().clone();
    assert_eq!(published.last().unwrap(), &(Vec::new(), false));
}
