//! HubSpot CRM contacts, companies, deals, associations (15 actions).
//!
//! Trace: TOOL-07. Upstream:
//! `tools/src/aden_tools/tools/hubspot_tool/hubspot_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/hubspot.py` (`hubspot` →
//! `HUBSPOT_ACCESS_TOKEN`). Contract: `contracts/integration-tools.json`
//! module `hubspot_tool`.
//!
//! Parity: every action calls `https://api.hubapi.com` with
//! `Authorization: Bearer <token>`, `Content-Type`/`Accept: application/json`,
//! a 30 s timeout, the CRM v3 search/get/create/update/delete paths, the CRM
//! v4 association paths, the upstream bodies (`{"limit", "query",
//! "properties"}` for search, `{"properties": ...}` for writes, the
//! `associationCategory`/`associationTypeId` array for associations) and the
//! upstream defaults (`properties or [defaults]`, `limit` clamped to 100 for
//! search and 500 for associations, comma-joined `properties` query).
//!
//! Errors keep the upstream dictionaries: 401/403/404/429 texts,
//! `HubSpot API error (HTTP <status>): <message|body>` for other
//! `status >= 400`, `Unsupported object_type: '<type>'. Use contacts,
//! companies, or deals.` for delete validation, `{"status": "deleted", ...}`
//! for a 204 delete, and `Request timed out` / `Network error: <message>` for
//! transport failures (the latter redacts the token, R-018).
//!
//! Known differences: the `account` alias is accepted but not routed — the
//! credential adapter exposes only `get(name)`, so the `hubspot` credential is
//! used for every account (as in `email_tool`/`github_tool`); an explicit
//! empty credential value means "not configured" with no environment
//! fallback; missing required arguments return `{"error": "<name> is
//! required"}` rather than FastMCP's validation envelope; an undecodable
//! success body returns `{"error": "..."}` instead of raising.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64};
use crate::http::{HttpError, HttpMethod, HttpRequest, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "hubspot_tool";
/// HubSpot API root.
pub const API_BASE: &str = "https://api.hubapi.com";
/// Upstream request timeout (`httpx.*(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/hubspot.py`.
pub const CREDENTIAL_NAME: &str = "hubspot";
/// Environment variable backing the credential.
pub const ENV_VAR: &str = "HUBSPOT_ACCESS_TOKEN";
/// Upstream association category.
pub const ASSOCIATION_CATEGORY: &str = "HUBSPOT_DEFINED";
/// Object types accepted by `hubspot_delete_object`.
pub const DELETE_OBJECT_TYPES: &[&str] = &["contacts", "companies", "deals"];

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Resolve the access token: credential adapter first, environment fallback.
///
/// `account` is accepted for signature parity; the adapter has no alias
/// lookup, so every account resolves the default `hubspot` credential.
fn access_token(ctx: &ToolContext, _account: &str) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => env_nonempty(ENV_VAR),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "HubSpot credentials not configured",
        "help": "Set HUBSPOT_ACCESS_TOKEN environment variable or configure via credential store",
    })
}

fn headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

fn required_arg(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    match args.get(name) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(Value::Null) | None => Err(error_object(format!("{name} is required"))),
        Some(other) => Ok(other.to_string()),
    }
}

fn required_object(args: &Map<String, Value>, name: &str) -> Result<Value, Value> {
    match args.get(name) {
        Some(value @ Value::Object(_)) => Ok(value.clone()),
        _ => Err(error_object(format!("{name} is required"))),
    }
}

fn optional_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Python `str.join` for a list of strings (`",".join(properties)`).
fn joined_properties(args: &Map<String, Value>) -> Option<String> {
    match args.get("properties") {
        Some(Value::Array(items)) if !items.is_empty() => Some(
            items
                .iter()
                .map(|item| match item {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(","),
        ),
        _ => None,
    }
}

/// `properties or [defaults]` for the search defaults.
fn search_properties(args: &Map<String, Value>, defaults: &[&str]) -> Vec<Value> {
    match args.get("properties") {
        Some(Value::Array(items)) if !items.is_empty() => items.clone(),
        _ => defaults.iter().map(|property| json!(property)).collect(),
    }
}

fn transport_error(error: HttpError, token: &str) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            let mut message = message;
            if !token.is_empty() {
                message = message.replace(token, "[REDACTED]");
            }
            error_object(format!("Network error: {message}"))
        }
    }
}

/// Upstream `_handle_response`.
fn handle_response(response: &HttpResponse) -> Value {
    match response.status {
        401 => error_object("Invalid or expired HubSpot access token"),
        403 => error_object("Insufficient permissions. Check your HubSpot app scopes."),
        404 => error_object("Resource not found"),
        429 => error_object("HubSpot rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let detail = match serde_json::from_str::<Value>(&response.body) {
                Ok(Value::Object(map)) => map.get("message").map_or_else(
                    || response.body.clone(),
                    |message| match message {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    },
                ),
                _ => response.body.clone(),
            };
            error_object(format!("HubSpot API error (HTTP {status}): {detail}"))
        }
        _ => serde_json::from_str(&response.body)
            .unwrap_or_else(|error| error_object(format!("Invalid JSON response: {error}"))),
    }
}

fn build_request(
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> HttpRequest {
    HttpRequest {
        method,
        url: format!("{API_BASE}{path}"),
        query,
        headers: headers(token),
        body: body.map(|value| value.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    }
}

async fn send(
    ctx: &ToolContext,
    token: &str,
    method: HttpMethod,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Value {
    let request = build_request(token, method, path, query, body);
    match ctx.http.send(request).await {
        Ok(response) => handle_response(&response),
        Err(error) => transport_error(error, token),
    }
}

/// Python `repr()` for the delete validation message.
fn python_repr(text: &str) -> String {
    if text.contains('\'') && !text.contains('"') {
        format!("\"{}\"", text.replace('\\', "\\\\"))
    } else {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

// ---------------------------------------------------------------------------
// Shared action implementations
// ---------------------------------------------------------------------------

async fn search_objects(
    ctx: &ToolContext,
    args: &Map<String, Value>,
    object_type: &str,
    defaults: &[&str],
) -> Value {
    let account = optional_string(args, "account").unwrap_or_default();
    let Some(token) = access_token(ctx, &account) else {
        return auth_error();
    };
    let limit = optional_i64(args, "limit", 10).min(100);
    let query = optional_string(args, "query").unwrap_or_default();
    let properties = search_properties(args, defaults);

    let mut body = Map::new();
    body.insert("limit".to_string(), json!(limit));
    if !query.is_empty() {
        body.insert("query".to_string(), json!(query));
    }
    if !properties.is_empty() {
        body.insert("properties".to_string(), json!(properties));
    }

    send(
        ctx,
        &token,
        HttpMethod::Post,
        &format!("/crm/v3/objects/{object_type}/search"),
        Vec::new(),
        Some(Value::Object(body)),
    )
    .await
}

async fn get_object(
    ctx: &ToolContext,
    args: &Map<String, Value>,
    object_type: &str,
    id_name: &str,
) -> Value {
    let account = optional_string(args, "account").unwrap_or_default();
    let Some(token) = access_token(ctx, &account) else {
        return auth_error();
    };
    let object_id = match required_arg(args, id_name) {
        Ok(value) => value,
        Err(error) => return error,
    };
    let mut query = Vec::new();
    if let Some(properties) = joined_properties(args) {
        query.push(("properties".to_string(), properties));
    }
    send(
        ctx,
        &token,
        HttpMethod::Get,
        &format!("/crm/v3/objects/{object_type}/{object_id}"),
        query,
        None,
    )
    .await
}

async fn mutate_object(
    ctx: &ToolContext,
    args: &Map<String, Value>,
    object_type: &str,
    id_name: Option<&str>,
    method: HttpMethod,
) -> Value {
    let account = optional_string(args, "account").unwrap_or_default();
    let Some(token) = access_token(ctx, &account) else {
        return auth_error();
    };
    let object_id = match id_name {
        Some(name) => match required_arg(args, name) {
            Ok(value) => Some(value),
            Err(error) => return error,
        },
        None => None,
    };
    let properties = match required_object(args, "properties") {
        Ok(value) => value,
        Err(error) => return error,
    };
    let path = match object_id {
        Some(object_id) => format!("/crm/v3/objects/{object_type}/{object_id}"),
        None => format!("/crm/v3/objects/{object_type}"),
    };
    send(
        ctx,
        &token,
        method,
        &path,
        Vec::new(),
        Some(json!({"properties": properties})),
    )
    .await
}

// ---------------------------------------------------------------------------
// Contacts, companies, deals
// ---------------------------------------------------------------------------

fn handler_search_contacts(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        search_objects(&ctx, &args, "contacts", &["email", "firstname", "lastname"]).await
    })
}

fn handler_get_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_object(&ctx, &args, "contacts", "contact_id").await })
}

fn handler_create_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { mutate_object(&ctx, &args, "contacts", None, HttpMethod::Post).await })
}

fn handler_update_contact(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        mutate_object(
            &ctx,
            &args,
            "contacts",
            Some("contact_id"),
            HttpMethod::Patch,
        )
        .await
    })
}

fn handler_search_companies(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        search_objects(&ctx, &args, "companies", &["name", "domain", "industry"]).await
    })
}

fn handler_get_company(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_object(&ctx, &args, "companies", "company_id").await })
}

fn handler_create_company(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { mutate_object(&ctx, &args, "companies", None, HttpMethod::Post).await })
}

fn handler_update_company(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        mutate_object(
            &ctx,
            &args,
            "companies",
            Some("company_id"),
            HttpMethod::Patch,
        )
        .await
    })
}

fn handler_search_deals(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        search_objects(&ctx, &args, "deals", &["dealname", "amount", "dealstage"]).await
    })
}

fn handler_get_deal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_object(&ctx, &args, "deals", "deal_id").await })
}

fn handler_create_deal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { mutate_object(&ctx, &args, "deals", None, HttpMethod::Post).await })
}

fn handler_update_deal(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        mutate_object(&ctx, &args, "deals", Some("deal_id"), HttpMethod::Patch).await
    })
}

// ---------------------------------------------------------------------------
// Delete and associations
// ---------------------------------------------------------------------------

fn handler_delete_object(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let object_type = match args.get("object_type") {
            Some(Value::String(value)) => value.clone(),
            Some(Value::Null) | None => return error_object("object_type is required"),
            Some(other) => other.to_string(),
        };
        // Upstream validates the object type before resolving credentials.
        if !DELETE_OBJECT_TYPES.contains(&object_type.as_str()) {
            return error_object(format!(
                "Unsupported object_type: {}. Use contacts, companies, or deals.",
                python_repr(&object_type)
            ));
        }
        let account = optional_string(&args, "account").unwrap_or_default();
        let Some(token) = access_token(&ctx, &account) else {
            return auth_error();
        };
        let object_id = match required_arg(&args, "object_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let request = build_request(
            &token,
            HttpMethod::Delete,
            &format!("/crm/v3/objects/{object_type}/{object_id}"),
            Vec::new(),
            None,
        );
        match ctx.http.send(request).await {
            Ok(response) if response.status == 204 => json!({
                "status": "deleted",
                "object_type": object_type,
                "object_id": object_id,
            }),
            Ok(response) => handle_response(&response),
            Err(error) => transport_error(error, &token),
        }
    })
}

fn handler_list_associations(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_string(&args, "account").unwrap_or_default();
        let Some(token) = access_token(&ctx, &account) else {
            return auth_error();
        };
        let from_object_type = match required_arg(&args, "from_object_type") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let from_object_id = match required_arg(&args, "from_object_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let to_object_type = match required_arg(&args, "to_object_type") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let limit = optional_i64(&args, "limit", 100).min(500);
        send(
            &ctx,
            &token,
            HttpMethod::Get,
            &format!(
                "/crm/v4/objects/{from_object_type}/{from_object_id}/associations/{to_object_type}"
            ),
            vec![("limit".to_string(), limit.to_string())],
            None,
        )
        .await
    })
}

fn handler_create_association(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let account = optional_string(&args, "account").unwrap_or_default();
        let Some(token) = access_token(&ctx, &account) else {
            return auth_error();
        };
        let from_object_type = match required_arg(&args, "from_object_type") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let from_object_id = match required_arg(&args, "from_object_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let to_object_type = match required_arg(&args, "to_object_type") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let to_object_id = match required_arg(&args, "to_object_id") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let association_type_id = optional_i64(&args, "association_type_id", 0);
        send(
            &ctx,
            &token,
            HttpMethod::Put,
            &format!(
                "/crm/v4/objects/{from_object_type}/{from_object_id}/associations/{to_object_type}/{to_object_id}"
            ),
            Vec::new(),
            Some(json!([{
                "associationCategory": ASSOCIATION_CATEGORY,
                "associationTypeId": association_type_id,
            }])),
        )
        .await
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "hubspot_search_contacts",
                "Search HubSpot contacts.",
                vec![
                    optional("query", "string", json!("")),
                    optional("properties", "array", json!(null)),
                    optional("limit", "integer", json!(10)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_search_contacts,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_get_contact",
                "Get a HubSpot contact by ID.",
                vec![
                    ParamDef::required("contact_id", "string"),
                    optional("properties", "array", json!(null)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_get_contact,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_create_contact",
                "Create a new HubSpot contact.",
                vec![
                    ParamDef::required("properties", "object"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_create_contact,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_update_contact",
                "Update an existing HubSpot contact.",
                vec![
                    ParamDef::required("contact_id", "string"),
                    ParamDef::required("properties", "object"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_update_contact,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_search_companies",
                "Search HubSpot companies.",
                vec![
                    optional("query", "string", json!("")),
                    optional("properties", "array", json!(null)),
                    optional("limit", "integer", json!(10)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_search_companies,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_get_company",
                "Get a HubSpot company by ID.",
                vec![
                    ParamDef::required("company_id", "string"),
                    optional("properties", "array", json!(null)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_get_company,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_create_company",
                "Create a new HubSpot company.",
                vec![
                    ParamDef::required("properties", "object"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_create_company,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_update_company",
                "Update an existing HubSpot company.",
                vec![
                    ParamDef::required("company_id", "string"),
                    ParamDef::required("properties", "object"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_update_company,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_search_deals",
                "Search HubSpot deals.",
                vec![
                    optional("query", "string", json!("")),
                    optional("properties", "array", json!(null)),
                    optional("limit", "integer", json!(10)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_search_deals,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_get_deal",
                "Get a HubSpot deal by ID.",
                vec![
                    ParamDef::required("deal_id", "string"),
                    optional("properties", "array", json!(null)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_get_deal,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_create_deal",
                "Create a new HubSpot deal.",
                vec![
                    ParamDef::required("properties", "object"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_create_deal,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_update_deal",
                "Update an existing HubSpot deal.",
                vec![
                    ParamDef::required("deal_id", "string"),
                    ParamDef::required("properties", "object"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_update_deal,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_delete_object",
                "Delete (archive) a HubSpot CRM object.",
                vec![
                    ParamDef::required("object_type", "string"),
                    ParamDef::required("object_id", "string"),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_delete_object,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_list_associations",
                "List associations between HubSpot CRM objects.",
                vec![
                    ParamDef::required("from_object_type", "string"),
                    ParamDef::required("from_object_id", "string"),
                    ParamDef::required("to_object_type", "string"),
                    optional("limit", "integer", json!(100)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_list_associations,
        ),
        RegisteredTool::new(
            definition(
                "hubspot_create_association",
                "Create an association between two HubSpot CRM objects.",
                vec![
                    ParamDef::required("from_object_type", "string"),
                    ParamDef::required("from_object_id", "string"),
                    ParamDef::required("to_object_type", "string"),
                    ParamDef::required("to_object_id", "string"),
                    optional("association_type_id", "integer", json!(0)),
                    optional("account", "string", json!("")),
                ],
            ),
            handler_create_association,
        ),
    ]
}
