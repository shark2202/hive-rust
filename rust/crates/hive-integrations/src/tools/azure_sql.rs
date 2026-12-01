//! Azure SQL Database management API (Azure Resource Manager).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/azure_sql_tool/azure_sql_tool.py` (5 actions).
//! Credentials: `tools/src/aden_tools/credentials/azure_sql.py`
//! (`azure_sql_token` → `AZURE_SQL_ACCESS_TOKEN`,
//! `azure_subscription_id` → `AZURE_SUBSCRIPTION_ID`). Go structural
//! reference: `go_hive/go-hive/internal/tools/integrations/data/azure_sql.go`.
//! Contract: `contracts/integration-tools.json` (`azure_sql_tool`).
//!
//! Parity: every action is an ARM `GET` against
//! `https://management.azure.com/subscriptions/{subscription}/...` with
//! `api-version=2023-08-01`, the upstream `Authorization: Bearer` and JSON
//! `Content-Type` headers, and a 30 s timeout. Responses are projected exactly
//! like the upstream `_extract_server`/`_extract_database` helpers (including
//! `null` for missing properties) and list actions return
//! `{"count", "servers" | "databases" | "firewall_rules"}`. HTTP `>= 400`
//! returns `HTTP <status>: <body[:500]>`; a success body that already contains
//! an `error` field is returned unchanged (upstream `if "error" in data`).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str, required_str,
};
use crate::http::{HttpError, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "azure_sql_tool";
/// Azure Resource Manager root.
pub const BASE_URL: &str = "https://management.azure.com";
/// Upstream API version (`API_VERSION = "2023-08-01"`).
pub const API_VERSION: &str = "2023-08-01";
/// Upstream request timeout (`httpx.get(..., timeout=30)`).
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

/// Request headers for ARM calls.
type Headers = Vec<(&'static str, String)>;

/// Resolve `(headers, subscription_id)` or the upstream configuration error.
fn config(ctx: &ToolContext) -> Result<(Headers, String), Value> {
    let token = credential(ctx, "azure_sql_token", "AZURE_SQL_ACCESS_TOKEN");
    let subscription = credential(ctx, "azure_subscription_id", "AZURE_SUBSCRIPTION_ID");
    let (Some(token), Some(subscription)) = (token, subscription) else {
        return Err(json!({
            "error": "AZURE_SQL_ACCESS_TOKEN and AZURE_SUBSCRIPTION_ID are required",
            "help": "Set AZURE_SQL_ACCESS_TOKEN and AZURE_SUBSCRIPTION_ID environment variables",
        }));
    };
    let headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
    ];
    Ok((headers, subscription))
}

fn path_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                escaped.push(byte as char);
            }
            _ => escaped.push_str(&format!("%{byte:02X}")),
        }
    }
    escaped
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn http_error(response: &HttpResponse) -> Value {
    error_object(format!(
        "HTTP {}: {}",
        response.status,
        truncate(&response.body, MAX_BODY)
    ))
}

fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request to Azure SQL timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Azure SQL request failed: {message}"))
        }
    }
}

/// One ARM `GET` with the upstream `api-version` parameter.
async fn get(ctx: &ToolContext, headers: &[(&'static str, String)], url: &str) -> Value {
    let response = match ctx
        .http
        .get(
            url,
            &[("api-version", API_VERSION.to_string())],
            headers,
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status >= 400 {
        return http_error(&response);
    }
    match serde_json::from_str::<Value>(&response.body) {
        Ok(value) if value.is_object() => value,
        _ => error_object("Azure SQL API error: invalid JSON response"),
    }
}

fn property(object: Option<&Map<String, Value>>, name: &str) -> Value {
    object
        .and_then(|object| object.get(name))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Upstream `_extract_server`.
fn extract_server(server: &Value) -> Value {
    let object = server.as_object();
    let properties = object
        .and_then(|object| object.get("properties"))
        .and_then(Value::as_object);
    json!({
        "id": property(object, "id"),
        "name": property(object, "name"),
        "location": property(object, "location"),
        "fqdn": property(properties, "fullyQualifiedDomainName"),
        "state": property(properties, "state"),
        "version": property(properties, "version"),
        "admin_login": property(properties, "administratorLogin"),
    })
}

/// Upstream `_extract_database`.
fn extract_database(database: &Value) -> Value {
    let object = database.as_object();
    let properties = object
        .and_then(|object| object.get("properties"))
        .and_then(Value::as_object);
    let sku = object
        .and_then(|object| object.get("sku"))
        .and_then(Value::as_object);
    json!({
        "id": property(object, "id"),
        "name": property(object, "name"),
        "location": property(object, "location"),
        "status": property(properties, "status"),
        "sku_name": property(sku, "name"),
        "sku_tier": property(sku, "tier"),
        "max_size_bytes": property(properties, "maxSizeBytes"),
        "collation": property(properties, "collation"),
        "creation_date": property(properties, "creationDate"),
        "current_service_objective": property(properties, "currentServiceObjectiveName"),
        "zone_redundant": property(properties, "zoneRedundant"),
    })
}

async fn list_servers(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (headers, subscription) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let resource_group = optional_str(args, "resource_group", "");
    let url = if resource_group.is_empty() {
        format!(
            "{BASE_URL}/subscriptions/{}/providers/Microsoft.Sql/servers",
            path_escape(&subscription)
        )
    } else {
        format!(
            "{BASE_URL}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Sql/servers",
            path_escape(&subscription),
            path_escape(&resource_group)
        )
    };
    let data = get(ctx, &headers, &url).await;
    if data.get("error").is_some() {
        return data;
    }
    let servers: Vec<Value> = data
        .get("value")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(extract_server).collect())
        .unwrap_or_default();
    json!({"count": servers.len(), "servers": servers})
}

async fn get_server(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (headers, subscription) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(resource_group) = required_str(args, "resource_group") else {
        return error_object("resource_group and server_name are required");
    };
    let Ok(server_name) = required_str(args, "server_name") else {
        return error_object("resource_group and server_name are required");
    };
    if resource_group.is_empty() || server_name.is_empty() {
        return error_object("resource_group and server_name are required");
    }
    let url = format!(
        "{BASE_URL}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Sql/servers/{}",
        path_escape(&subscription),
        path_escape(&resource_group),
        path_escape(&server_name)
    );
    let data = get(ctx, &headers, &url).await;
    if data.get("error").is_some() {
        return data;
    }
    extract_server(&data)
}

async fn list_databases(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (headers, subscription) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(resource_group) = required_str(args, "resource_group") else {
        return error_object("resource_group and server_name are required");
    };
    let Ok(server_name) = required_str(args, "server_name") else {
        return error_object("resource_group and server_name are required");
    };
    if resource_group.is_empty() || server_name.is_empty() {
        return error_object("resource_group and server_name are required");
    }
    let url = format!(
        "{BASE_URL}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Sql/servers/{}/databases",
        path_escape(&subscription),
        path_escape(&resource_group),
        path_escape(&server_name)
    );
    let data = get(ctx, &headers, &url).await;
    if data.get("error").is_some() {
        return data;
    }
    let databases: Vec<Value> = data
        .get("value")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(extract_database).collect())
        .unwrap_or_default();
    json!({"count": databases.len(), "databases": databases})
}

async fn get_database(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (headers, subscription) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(resource_group) = required_str(args, "resource_group") else {
        return error_object("resource_group, server_name, and database_name are required");
    };
    let Ok(server_name) = required_str(args, "server_name") else {
        return error_object("resource_group, server_name, and database_name are required");
    };
    let Ok(database_name) = required_str(args, "database_name") else {
        return error_object("resource_group, server_name, and database_name are required");
    };
    if resource_group.is_empty() || server_name.is_empty() || database_name.is_empty() {
        return error_object("resource_group, server_name, and database_name are required");
    }
    let url = format!(
        "{BASE_URL}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Sql/servers/{}/databases/{}",
        path_escape(&subscription),
        path_escape(&resource_group),
        path_escape(&server_name),
        path_escape(&database_name)
    );
    let data = get(ctx, &headers, &url).await;
    if data.get("error").is_some() {
        return data;
    }
    extract_database(&data)
}

async fn list_firewall_rules(ctx: &ToolContext, args: &Map<String, Value>) -> Value {
    let (headers, subscription) = match config(ctx) {
        Ok(config) => config,
        Err(error) => return error,
    };
    let Ok(resource_group) = required_str(args, "resource_group") else {
        return error_object("resource_group and server_name are required");
    };
    let Ok(server_name) = required_str(args, "server_name") else {
        return error_object("resource_group and server_name are required");
    };
    if resource_group.is_empty() || server_name.is_empty() {
        return error_object("resource_group and server_name are required");
    }
    let url = format!(
        "{BASE_URL}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.Sql/servers/{}/firewallRules",
        path_escape(&subscription),
        path_escape(&resource_group),
        path_escape(&server_name)
    );
    let data = get(ctx, &headers, &url).await;
    if data.get("error").is_some() {
        return data;
    }
    let rules: Vec<Value> = data
        .get("value")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|rule| {
                    let object = rule.as_object();
                    let properties = object
                        .and_then(|object| object.get("properties"))
                        .and_then(Value::as_object);
                    json!({
                        "id": property(object, "id"),
                        "name": property(object, "name"),
                        "start_ip": property(properties, "startIpAddress"),
                        "end_ip": property(properties, "endIpAddress"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({"count": rules.len(), "firewall_rules": rules})
}

fn handler_list_servers(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { list_servers(&ctx, &args).await })
}

fn handler_get_server(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_server(&ctx, &args).await })
}

fn handler_list_databases(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { list_databases(&ctx, &args).await })
}

fn handler_get_database(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_database(&ctx, &args).await })
}

fn handler_list_firewall_rules(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { list_firewall_rules(&ctx, &args).await })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "azure_sql_list_servers",
                "List Azure SQL servers in the subscription or a specific resource group.",
                vec![ParamDef::optional("resource_group", "string", json!(""))],
            ),
            handler_list_servers,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "azure_sql_get_server",
                "Get details of a specific Azure SQL server.",
                vec![
                    ParamDef::required("resource_group", "string"),
                    ParamDef::required("server_name", "string"),
                ],
            ),
            handler_get_server,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "azure_sql_list_databases",
                "List databases on an Azure SQL server.",
                vec![
                    ParamDef::required("resource_group", "string"),
                    ParamDef::required("server_name", "string"),
                ],
            ),
            handler_list_databases,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "azure_sql_get_database",
                "Get details of a specific Azure SQL database.",
                vec![
                    ParamDef::required("resource_group", "string"),
                    ParamDef::required("server_name", "string"),
                    ParamDef::required("database_name", "string"),
                ],
            ),
            handler_get_database,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "azure_sql_list_firewall_rules",
                "List firewall rules for an Azure SQL server.",
                vec![
                    ParamDef::required("resource_group", "string"),
                    ParamDef::required("server_name", "string"),
                ],
            ),
            handler_list_firewall_rules,
        ),
    ]
}
