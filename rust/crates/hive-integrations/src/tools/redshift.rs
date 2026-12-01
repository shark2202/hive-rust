//! Amazon Redshift Data API with native SigV4 signing.
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/redshift_tool/redshift_tool.py` (5 actions).
//! Credentials: `tools/src/aden_tools/credentials/redshift.py`
//! (`redshift_access_key` → `AWS_ACCESS_KEY_ID`,
//! `redshift_secret_key` → `AWS_SECRET_ACCESS_KEY`; region from `AWS_REGION`,
//! default `us-east-1`). Go structural reference:
//! `go_hive/go-hive/internal/tools/integrations/data/redshift.go`. Contract:
//! `contracts/integration-tools.json` (`redshift_tool`).
//!
//! Parity: every action is a SigV4-signed `POST /` to
//! `https://redshift-data.{region}.amazonaws.com` with the upstream
//! `X-Amz-Target: RedshiftData.<Action>` header and the
//! `application/x-amz-json-1.1` content type, a 30 s timeout, and the same
//! payload keys/order (`ExecuteStatement`, `DescribeStatement`,
//! `GetStatementResult`, `ListDatabases`, `ListTables`). Response projections
//! match upstream, including the Redshift Data API field union
//! (`isNull`/`stringValue`/`longValue`/...), the 100-row result cap and
//! `truncated = len(records) > 100`. HTTP `>= 400` returns
//! `HTTP <status>: <body[:500]>`.
//!
//! Known differences: only long-term IAM access keys are supported (no STS
//! session token); the request body is serialized compactly (the signature is
//! computed over the actual bytes, which is what SigV4 requires).

use std::time::Duration;

use chrono::Utc;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str, required_str,
};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "redshift_tool";
/// SigV4 service name.
pub const SERVICE: &str = "redshift-data";
/// Upstream result row cap (`records[:100]`).
pub const MAX_ROWS: usize = 100;
/// Upstream request timeout (`httpx.post(..., timeout=30)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 500;

fn credential(ctx: &ToolContext, name: &str, env_name: &str) -> Option<String> {
    match ctx.credentials.get(name) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(env_name)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY are required",
        "help": "Set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment variables",
    })
}

/// Resolved SigV4 credentials.
struct Config {
    access_key: String,
    secret_key: String,
    region: String,
}

/// Resolve the credentials or the upstream error.
fn config(ctx: &ToolContext) -> Result<Config, Value> {
    let access_key = credential(ctx, "redshift_access_key", "AWS_ACCESS_KEY_ID")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let secret_key = credential(ctx, "redshift_secret_key", "AWS_SECRET_ACCESS_KEY")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let (Some(access_key), Some(secret_key)) = (access_key, secret_key) else {
        return Err(auth_error());
    };
    let mut region = std::env::var("AWS_REGION")
        .unwrap_or_default()
        .trim()
        .to_string();
    if region.is_empty() {
        region = "us-east-1".to_string();
    }
    Ok(Config {
        access_key,
        secret_key,
        region,
    })
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|byte| byte ^ 0x36));
    inner.update(message);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(block.map(|byte| byte ^ 0x5c));
    outer.update(inner_hash);
    let output = outer.finalize();
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&output);
    digest
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // INFALLIBLE: writing to a String cannot fail.
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn signing_key(secret_key: &str, datestamp: &str, region: &str) -> [u8; 32] {
    let date_key = hmac_sha256(format!("AWS4{secret_key}").as_bytes(), datestamp.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, SERVICE.as_bytes());
    hmac_sha256(&service_key, b"aws4_request")
}

fn sha256_hex(message: &[u8]) -> String {
    hex(&Sha256::digest(message))
}

/// Build the upstream `Authorization` header for one request.
#[allow(clippy::too_many_arguments)] // SigV4 needs every canonical-request input explicit.
fn authorization_header(
    access_key: &str,
    secret_key: &str,
    region: &str,
    datestamp: &str,
    amz_date: &str,
    host: &str,
    action: &str,
    body: &str,
) -> String {
    let payload_hash = sha256_hex(body.as_bytes());
    let signed_headers = "content-type;host;x-amz-date;x-amz-target";
    let canonical_headers = format!(
        "content-type:application/x-amz-json-1.1\nhost:{host}\nx-amz-date:{amz_date}\nx-amz-target:RedshiftData.{action}\n"
    );
    let canonical_request =
        format!("POST\n/\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    let credential_scope = format!("{datestamp}/{region}/{SERVICE}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex(&hmac_sha256(
        &signing_key(secret_key, datestamp, region),
        string_to_sign.as_bytes(),
    ));
    format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn http_error(status: u16, body: &str) -> Value {
    error_object(format!("HTTP {status}: {}", truncate(body, MAX_BODY)))
}

fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Redshift timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Redshift request failed: {message}"))
        }
    }
}

fn parse_object(body: &str) -> Result<Value, Value> {
    match serde_json::from_str::<Value>(body) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err(error_object("Redshift API error: invalid JSON response")),
    }
}

fn object_value<'a>(payload: &'a Value, name: &str) -> Option<&'a Value> {
    payload.as_object().and_then(|object| object.get(name))
}

/// Sign and post one Redshift Data API action.
async fn api_call(ctx: &ToolContext, config: &Config, action: &str, payload: &Value) -> Value {
    let host = format!("{SERVICE}.{}.amazonaws.com", config.region);
    let Ok(body) = serde_json::to_string(payload) else {
        return error_object("Redshift request failed: payload serialization failed");
    };
    let now = Utc::now();
    let datestamp = now.format("%Y%m%d").to_string();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let authorization = authorization_header(
        &config.access_key,
        &config.secret_key,
        &config.region,
        &datestamp,
        &amz_date,
        &host,
        action,
        &body,
    );
    let target = format!("RedshiftData.{action}");
    let headers = vec![
        ("Content-Type", "application/x-amz-json-1.1".to_string()),
        ("X-Amz-Date", amz_date),
        ("X-Amz-Target", target),
        ("Authorization", authorization),
    ];
    let url = format!("https://{host}/");
    let response = match ctx
        .http
        .send(HttpRequest::post(url, &headers, body, TIMEOUT))
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status >= 400 {
        return http_error(response.status, &response.body);
    }
    match parse_object(&response.body) {
        Ok(data) => data,
        Err(error) => error,
    }
}

/// Upstream `_extract_field` union decoding.
fn extract_field(field: &Value) -> Value {
    let Some(object) = field.as_object() else {
        return Value::Null;
    };
    if object.get("isNull").and_then(Value::as_bool) == Some(true) {
        return Value::Null;
    }
    for key in [
        "stringValue",
        "longValue",
        "doubleValue",
        "booleanValue",
        "blobValue",
    ] {
        if let Some(value) = object.get(key) {
            return value.clone();
        }
    }
    Value::Null
}

async fn execute_sql(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let config = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(sql) = required_str(args, "sql") else {
        return error_object("sql and database are required");
    };
    let Ok(database) = required_str(args, "database") else {
        return error_object("sql and database are required");
    };
    let cluster_identifier = optional_str(args, "cluster_identifier", "");
    let workgroup_name = optional_str(args, "workgroup_name", "");
    let secret_arn = optional_str(args, "secret_arn", "");
    let db_user = optional_str(args, "db_user", "");
    if sql.trim().is_empty() || database.is_empty() {
        return error_object("sql and database are required");
    }
    if cluster_identifier.is_empty() && workgroup_name.is_empty() {
        return error_object("cluster_identifier or workgroup_name is required");
    }

    let mut payload = Map::new();
    payload.insert("Sql".to_string(), json!(sql));
    payload.insert("Database".to_string(), json!(database));
    if !cluster_identifier.is_empty() {
        payload.insert("ClusterIdentifier".to_string(), json!(cluster_identifier));
    }
    if !workgroup_name.is_empty() {
        payload.insert("WorkgroupName".to_string(), json!(workgroup_name));
    }
    if !secret_arn.is_empty() {
        payload.insert("SecretArn".to_string(), json!(secret_arn));
    }
    if !db_user.is_empty() {
        payload.insert("DbUser".to_string(), json!(db_user));
    }

    let data = api_call(ctx, &config, "ExecuteStatement", &Value::Object(payload)).await;
    if data.get("error").is_some() {
        return data;
    }
    json!({
        "statement_id": object_value(&data, "Id").cloned().unwrap_or(Value::Null),
        "status": "submitted",
        "database": object_value(&data, "Database").cloned().unwrap_or(Value::Null),
    })
}

async fn describe_statement(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let config = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(statement_id) = required_str(args, "statement_id") else {
        return error_object("statement_id is required");
    };
    if statement_id.is_empty() {
        return error_object("statement_id is required");
    }
    let data = api_call(
        ctx,
        &config,
        "DescribeStatement",
        &json!({"Id": statement_id}),
    )
    .await;
    if data.get("error").is_some() {
        return data;
    }
    let statement_error = object_value(&data, "Error")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map_or(Value::Null, |text| json!(text));
    json!({
        "statement_id": object_value(&data, "Id").cloned().unwrap_or(Value::Null),
        "status": object_value(&data, "Status").cloned().unwrap_or(Value::Null),
        "has_result_set": object_value(&data, "HasResultSet").cloned().unwrap_or(Value::Null),
        "result_rows": object_value(&data, "ResultRows").cloned().unwrap_or(Value::Null),
        "duration_ns": object_value(&data, "Duration").cloned().unwrap_or(Value::Null),
        "query": object_value(&data, "QueryString").cloned().unwrap_or(Value::Null),
        "error": statement_error,
    })
}

async fn get_results(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let config = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(statement_id) = required_str(args, "statement_id") else {
        return error_object("statement_id is required");
    };
    if statement_id.is_empty() {
        return error_object("statement_id is required");
    }
    let data = api_call(
        ctx,
        &config,
        "GetStatementResult",
        &json!({"Id": statement_id}),
    )
    .await;
    if data.get("error").is_some() {
        return data;
    }
    let columns: Vec<Value> = data
        .get("ColumnMetadata")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|column| object_value(column, "name").cloned().unwrap_or(Value::Null))
                .collect()
        })
        .unwrap_or_default();
    let records = data
        .get("Records")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let rows: Vec<Value> = records
        .iter()
        .take(MAX_ROWS)
        .map(|record| {
            let fields = record.as_array().cloned().unwrap_or_default();
            Value::Array(fields.iter().map(extract_field).collect())
        })
        .collect();
    json!({
        "columns": columns,
        "rows": rows,
        "total_rows": object_value(&data, "TotalNumRows").cloned().unwrap_or(Value::Null),
        "truncated": records.len() > MAX_ROWS,
    })
}

async fn list_databases(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let config = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let cluster_identifier = optional_str(args, "cluster_identifier", "");
    let workgroup_name = optional_str(args, "workgroup_name", "");
    let database = optional_str(args, "database", "dev");
    let secret_arn = optional_str(args, "secret_arn", "");
    if cluster_identifier.is_empty() && workgroup_name.is_empty() {
        return error_object("cluster_identifier or workgroup_name is required");
    }

    let mut payload = Map::new();
    payload.insert("Database".to_string(), json!(database));
    payload.insert("MaxResults".to_string(), json!(100));
    if !cluster_identifier.is_empty() {
        payload.insert("ClusterIdentifier".to_string(), json!(cluster_identifier));
    }
    if !workgroup_name.is_empty() {
        payload.insert("WorkgroupName".to_string(), json!(workgroup_name));
    }
    if !secret_arn.is_empty() {
        payload.insert("SecretArn".to_string(), json!(secret_arn));
    }

    let data = api_call(ctx, &config, "ListDatabases", &Value::Object(payload)).await;
    if data.get("error").is_some() {
        return data;
    }
    let databases = data
        .get("Databases")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    json!({"count": databases.len(), "databases": databases})
}

async fn list_tables(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let config = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(database) = required_str(args, "database") else {
        return error_object("database is required");
    };
    let cluster_identifier = optional_str(args, "cluster_identifier", "");
    let workgroup_name = optional_str(args, "workgroup_name", "");
    let schema_pattern = optional_str(args, "schema_pattern", "public");
    let secret_arn = optional_str(args, "secret_arn", "");
    if database.is_empty() {
        return error_object("database is required");
    }
    if cluster_identifier.is_empty() && workgroup_name.is_empty() {
        return error_object("cluster_identifier or workgroup_name is required");
    }

    let mut payload = Map::new();
    payload.insert("Database".to_string(), json!(database));
    payload.insert("SchemaPattern".to_string(), json!(schema_pattern));
    payload.insert("MaxResults".to_string(), json!(100));
    if !cluster_identifier.is_empty() {
        payload.insert("ClusterIdentifier".to_string(), json!(cluster_identifier));
    }
    if !workgroup_name.is_empty() {
        payload.insert("WorkgroupName".to_string(), json!(workgroup_name));
    }
    if !secret_arn.is_empty() {
        payload.insert("SecretArn".to_string(), json!(secret_arn));
    }

    let data = api_call(ctx, &config, "ListTables", &Value::Object(payload)).await;
    if data.get("error").is_some() {
        return data;
    }
    let tables: Vec<Value> = data
        .get("Tables")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|table| {
                    json!({
                        "name": object_value(table, "name").cloned().unwrap_or(Value::Null),
                        "schema": object_value(table, "schema").cloned().unwrap_or(Value::Null),
                        "type": object_value(table, "type").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"count": tables.len(), "tables": tables})
}

fn handler_execute_sql(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { execute_sql(&ctx, &args).await })
}

fn handler_describe_statement(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { describe_statement(&ctx, &args).await })
}

fn handler_get_results(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_results(&ctx, &args).await })
}

fn handler_list_databases(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { list_databases(&ctx, &args).await })
}

fn handler_list_tables(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { list_tables(&ctx, &args).await })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "redshift_execute_sql",
                "Execute a SQL statement on Amazon Redshift (async).",
                vec![
                    ParamDef::required("sql", "string"),
                    ParamDef::required("database", "string"),
                    ParamDef::optional("cluster_identifier", "string", json!("")),
                    ParamDef::optional("workgroup_name", "string", json!("")),
                    ParamDef::optional("secret_arn", "string", json!("")),
                    ParamDef::optional("db_user", "string", json!("")),
                ],
            ),
            handler_execute_sql,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "redshift_describe_statement",
                "Check the status of a Redshift SQL statement.",
                vec![ParamDef::required("statement_id", "string")],
            ),
            handler_describe_statement,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "redshift_get_results",
                "Fetch results of a completed Redshift SQL statement.",
                vec![ParamDef::required("statement_id", "string")],
            ),
            handler_get_results,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "redshift_list_databases",
                "List databases in a Redshift cluster or workgroup.",
                vec![
                    ParamDef::optional("cluster_identifier", "string", json!("")),
                    ParamDef::optional("workgroup_name", "string", json!("")),
                    ParamDef::optional("database", "string", json!("dev")),
                    ParamDef::optional("secret_arn", "string", json!("")),
                ],
            ),
            handler_list_databases,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "redshift_list_tables",
                "List tables in a Redshift database schema.",
                vec![
                    ParamDef::required("database", "string"),
                    ParamDef::optional("schema_pattern", "string", json!("public")),
                    ParamDef::optional("cluster_identifier", "string", json!("")),
                    ParamDef::optional("workgroup_name", "string", json!("")),
                    ParamDef::optional("secret_arn", "string", json!("")),
                ],
            ),
            handler_list_tables,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::authorization_header;

    /// Filled-in AWS SigV4 vector for a fixed clock; catches any drift in the
    /// canonical request, HMAC chain or hex encoding.
    #[test]
    fn sigv4_matches_the_fixed_vector() {
        let authorization = authorization_header(
            "test-access-key",
            "test-secret-key",
            "us-east-1",
            "20260101",
            "20260101T000000Z",
            "redshift-data.us-east-1.amazonaws.com",
            "ExecuteStatement",
            r#"{"Sql":"SELECT 1","Database":"dev"}"#,
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=test-access-key/20260101/us-east-1/redshift-data/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-target, Signature=2c67b3dde1d6df5fbb77bb4734c7730b0d15c172b33cc196e04c1f547ae98412"
        );
    }
}
