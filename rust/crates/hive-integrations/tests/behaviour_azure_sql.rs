//! Behaviour parity for the Azure SQL management module (TOOL-04).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). Success cases assert the complete projected JSON
//! plus method/URL/`api-version` query/headers/timeout; error cases cover
//! missing credentials, missing arguments, ARM HTTP failures, an `error` field
//! inside a success body, transport failures, invalid JSON and path escaping.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::azure_sql;

const BASE: &str = "https://management.azure.com";
const TOKEN: &str = "test-token";
const SUBSCRIPTION: &str = "sub-123";

fn tool(name: &str) -> RegisteredTool {
    azure_sql::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str, subscription: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[
        ("azure_sql_token", token),
        ("azure_subscription_id", subscription),
    ]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]
}

fn expected_query() -> Vec<(String, String)> {
    vec![("api-version".to_string(), "2023-08-01".to_string())]
}

fn config_error() -> Value {
    json!({
        "error": "AZURE_SQL_ACCESS_TOKEN and AZURE_SUBSCRIPTION_ID are required",
        "help": "Set AZURE_SQL_ACCESS_TOKEN and AZURE_SUBSCRIPTION_ID environment variables",
    })
}

fn server_body() -> String {
    json!({
        "value": [{
            "id": "/subscriptions/sub-123/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver",
            "name": "myserver",
            "location": "eastus",
            "properties": {
                "fullyQualifiedDomainName": "myserver.database.windows.net",
                "state": "Ready",
                "version": "12.0",
                "administratorLogin": "adminuser",
            },
        }],
    })
    .to_string()
}

fn expected_server() -> Value {
    json!({
        "id": "/subscriptions/sub-123/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver",
        "name": "myserver",
        "location": "eastus",
        "fqdn": "myserver.database.windows.net",
        "state": "Ready",
        "version": "12.0",
        "admin_login": "adminuser",
    })
}

fn database_body() -> String {
    json!({
        "value": [{
            "id": "/subscriptions/sub-123/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver/databases/mydb",
            "name": "mydb",
            "location": "eastus",
            "sku": {"name": "S0", "tier": "Standard"},
            "properties": {
                "status": "Online",
                "maxSizeBytes": 268435456000_i64,
                "collation": "SQL_Latin1_General_CP1_CI_AS",
                "creationDate": "2024-01-15T10:30:00Z",
                "currentServiceObjectiveName": "S0",
                "zoneRedundant": false,
            },
        }],
    })
    .to_string()
}

fn expected_database() -> Value {
    json!({
        "id": "/subscriptions/sub-123/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver/databases/mydb",
        "name": "mydb",
        "location": "eastus",
        "status": "Online",
        "sku_name": "S0",
        "sku_tier": "Standard",
        "max_size_bytes": 268435456000_i64,
        "collation": "SQL_Latin1_General_CP1_CI_AS",
        "creation_date": "2024-01-15T10:30:00Z",
        "current_service_objective": "S0",
        "zone_redundant": false,
    })
}

fn assert_get_request(request: &hive_integrations::http::RecordedRequest, url: &str) {
    assert_eq!(request.method, HttpMethod::Get);
    assert_eq!(request.url, url);
    assert_eq!(request.query, expected_query());
    assert_eq!(request.headers, expected_headers());
    assert_eq!(request.timeout, Duration::from_secs(30));
    assert!(!request.follow_redirects);
}

#[test]
fn module_registers_the_five_upstream_actions() {
    let tools = azure_sql::tools();
    assert_eq!(tools.len(), 5);
    let names: Vec<&str> = tools.iter().map(|tool| tool.definition.name).collect();
    assert_eq!(
        names,
        [
            "azure_sql_list_servers",
            "azure_sql_get_server",
            "azure_sql_list_databases",
            "azure_sql_get_database",
            "azure_sql_list_firewall_rules",
        ]
    );
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "azure_sql_tool")
    );
}

#[tokio::test]
async fn list_servers_without_a_resource_group_uses_the_subscription_scope() {
    let url = format!("{BASE}/subscriptions/{SUBSCRIPTION}/providers/Microsoft.Sql/servers");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, server_body()));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_list_servers").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"count": 1, "servers": [expected_server()]}));
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_get_request(&requests[0], &url);
}

#[tokio::test]
async fn list_servers_with_a_resource_group_uses_the_group_scope() {
    let url = format!(
        "{BASE}/subscriptions/{SUBSCRIPTION}/resourceGroups/rg/providers/Microsoft.Sql/servers"
    );
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, r#"{"value": []}"#));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_list_servers")
        .call(args(&[("resource_group", json!("rg"))]), &ctx)
        .await;
    assert_eq!(value, json!({"count": 0, "servers": []}));
    assert_get_request(&mock.requests()[0], &url);
}

#[tokio::test]
async fn get_server_projects_the_upstream_fields() {
    let url = format!(
        "{BASE}/subscriptions/{SUBSCRIPTION}/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver"
    );
    let detail = json!({
        "id": "/subscriptions/sub-123/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver",
        "name": "myserver",
        "location": "eastus",
        "properties": {
            "fullyQualifiedDomainName": "myserver.database.windows.net",
            "state": "Ready",
            "version": "12.0",
            "administratorLogin": "adminuser",
        },
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, detail));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_get_server")
        .call(
            args(&[
                ("resource_group", json!("rg")),
                ("server_name", json!("myserver")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, expected_server());
    assert_get_request(&mock.requests()[0], &url);
}

#[tokio::test]
async fn list_databases_projects_the_upstream_fields() {
    let url = format!(
        "{BASE}/subscriptions/{SUBSCRIPTION}/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver/databases"
    );
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, database_body()));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_list_databases")
        .call(
            args(&[
                ("resource_group", json!("rg")),
                ("server_name", json!("myserver")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"count": 1, "databases": [expected_database()]})
    );
    assert_get_request(&mock.requests()[0], &url);
}

#[tokio::test]
async fn get_database_projects_the_upstream_fields() {
    let url = format!(
        "{BASE}/subscriptions/{SUBSCRIPTION}/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver/databases/mydb"
    );
    let detail = json!({
        "name": "mydb",
        "location": "eastus",
        "sku": {"name": "GP_S_Gen5_2", "tier": "GeneralPurpose"},
        "properties": {
            "status": "Online",
            "maxSizeBytes": 34359738368_i64,
            "collation": "SQL_Latin1_General_CP1_CI_AS",
            "creationDate": "2024-01-15T10:30:00Z",
            "currentServiceObjectiveName": "GP_S_Gen5_2",
            "zoneRedundant": true,
        },
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, detail));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_get_database")
        .call(
            args(&[
                ("resource_group", json!("rg")),
                ("server_name", json!("myserver")),
                ("database_name", json!("mydb")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "id": null,
            "name": "mydb",
            "location": "eastus",
            "status": "Online",
            "sku_name": "GP_S_Gen5_2",
            "sku_tier": "GeneralPurpose",
            "max_size_bytes": 34359738368_i64,
            "collation": "SQL_Latin1_General_CP1_CI_AS",
            "creation_date": "2024-01-15T10:30:00Z",
            "current_service_objective": "GP_S_Gen5_2",
            "zone_redundant": true,
        })
    );
    assert_get_request(&mock.requests()[0], &url);
}

#[tokio::test]
async fn list_firewall_rules_projects_the_upstream_fields() {
    let url = format!(
        "{BASE}/subscriptions/{SUBSCRIPTION}/resourceGroups/rg/providers/Microsoft.Sql/servers/myserver/firewallRules"
    );
    let body = json!({
        "value": [{
            "id": "/subscriptions/sub-123/.../firewallRules/AllowAll",
            "name": "AllowAll",
            "properties": {
                "startIpAddress": "0.0.0.0",
                "endIpAddress": "255.255.255.255",
            },
        }],
    })
    .to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, body));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_list_firewall_rules")
        .call(
            args(&[
                ("resource_group", json!("rg")),
                ("server_name", json!("myserver")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "count": 1,
            "firewall_rules": [{
                "id": "/subscriptions/sub-123/.../firewallRules/AllowAll",
                "name": "AllowAll",
                "start_ip": "0.0.0.0",
                "end_ip": "255.255.255.255",
            }],
        })
    );
    assert_get_request(&mock.requests()[0], &url);
}

#[tokio::test]
async fn path_segments_are_percent_encoded() {
    let url = format!(
        "{BASE}/subscriptions/{SUBSCRIPTION}/resourceGroups/my%20rg/providers/Microsoft.Sql/servers/srv%20name"
    );
    let detail = json!({"name": "srv name"}).to_string();
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, detail));
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let value = tool("azure_sql_get_server")
        .call(
            args(&[
                ("resource_group", json!("my rg")),
                ("server_name", json!("srv name")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value["name"], json!("srv name"));
    assert_eq!(mock.requests()[0].url, url);
}

#[tokio::test]
async fn validation_and_credential_errors_make_no_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN, SUBSCRIPTION);

    let checks = [
        (
            "azure_sql_get_server",
            args(&[("resource_group", json!("")), ("server_name", json!(""))]),
            "resource_group and server_name are required",
        ),
        (
            "azure_sql_list_databases",
            args(&[("resource_group", json!("rg")), ("server_name", json!(""))]),
            "resource_group and server_name are required",
        ),
        (
            "azure_sql_list_firewall_rules",
            args(&[
                ("resource_group", json!("")),
                ("server_name", json!("myserver")),
            ]),
            "resource_group and server_name are required",
        ),
        (
            "azure_sql_get_database",
            args(&[
                ("resource_group", json!("rg")),
                ("server_name", json!("myserver")),
                ("database_name", json!("")),
            ]),
            "resource_group, server_name, and database_name are required",
        ),
    ];
    for (name, arguments, expected) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": expected}), "validation for {name}");
    }

    let no_credentials = context(mock.clone(), "", "");
    let value = tool("azure_sql_list_servers")
        .call(Map::new(), &no_credentials)
        .await;
    assert_eq!(value, config_error());

    let no_subscription = context(mock.clone(), TOKEN, "");
    let value = tool("azure_sql_list_servers")
        .call(Map::new(), &no_subscription)
        .await;
    assert_eq!(value, config_error());

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn http_errors_are_reported_and_success_errors_are_passed_through() {
    let url = format!("{BASE}/subscriptions/{SUBSCRIPTION}/providers/Microsoft.Sql/servers");
    let mock = Arc::new(MockHttpClient::new().with_response(&url, 400, "bad request"));
    let ctx = context(mock, TOKEN, SUBSCRIPTION);
    let value = tool("azure_sql_list_servers").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"error": "HTTP 400: bad request"}));

    let mock = Arc::new(MockHttpClient::new().with_response(
        &url,
        200,
        json!({"error": "inner failure"}).to_string(),
    ));
    let ctx = context(mock, TOKEN, SUBSCRIPTION);
    let value = tool("azure_sql_list_servers").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"error": "inner failure"}));
}

#[tokio::test]
async fn transport_and_decode_failures_match_the_upstream_dictionary() {
    let url = format!("{BASE}/subscriptions/{SUBSCRIPTION}/providers/Microsoft.Sql/servers");

    let mock = Arc::new(MockHttpClient::new().with_timeout(&url));
    let ctx = context(mock, TOKEN, SUBSCRIPTION);
    let value = tool("azure_sql_list_servers").call(Map::new(), &ctx).await;
    assert_eq!(value, json!({"error": "Request to Azure SQL timed out"}));

    let mock = Arc::new(MockHttpClient::new().with_network_error(&url, "connection refused"));
    let ctx = context(mock, TOKEN, SUBSCRIPTION);
    let value = tool("azure_sql_list_servers").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Azure SQL request failed: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response(&url, 200, "not json"));
    let ctx = context(mock, TOKEN, SUBSCRIPTION);
    let value = tool("azure_sql_list_servers").call(Map::new(), &ctx).await;
    assert_eq!(
        value,
        json!({"error": "Azure SQL API error: invalid JSON response"})
    );
}
