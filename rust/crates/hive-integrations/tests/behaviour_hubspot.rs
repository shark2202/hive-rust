//! Behaviour parity for the HubSpot module (TOOL-07).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The table covers all 15 actions with their real
//! method, URL, query ordering, headers (Bearer auth), timeout, request body
//! and complete returned JSON. Error cases cover missing credentials, the
//! status dictionary, transport failures with token redaction, delete
//! validation, the undeclared `account` alias, search/get defaults and missing
//! arguments.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::hubspot;

const API: &str = "https://api.hubapi.com";
const TOKEN: &str = "hs-test-token";

fn tool(name: &str) -> RegisteredTool {
    hubspot::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>, token: &str) -> ToolContext {
    let credentials = EnvCredentials::for_testing(&[("hubspot", token)]);
    ToolContext::new(mock, Arc::new(credentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn expected_headers() -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {TOKEN}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn auth_error() -> Value {
    json!({
        "error": "HubSpot credentials not configured",
        "help": "Set HUBSPOT_ACCESS_TOKEN environment variable or configure via credential store",
    })
}

fn url(path: &str) -> String {
    format!("{API}{path}")
}

struct Spec {
    method: HttpMethod,
    url: String,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    status: u16,
    response: Value,
}

fn spec(
    method: HttpMethod,
    url: String,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    status: u16,
    response: Value,
) -> Spec {
    Spec {
        method,
        url,
        query,
        body,
        status,
        response,
    }
}

struct Case {
    name: &'static str,
    args: Vec<(&'static str, Value)>,
    requests: Vec<Spec>,
    expected: Value,
}

fn cases() -> Vec<Case> {
    let contact = json!({"id": "1", "properties": {"email": "ada@example.com"}});
    let company = json!({"id": "2", "properties": {"name": "Acme"}});
    let deal = json!({"id": "3", "properties": {"dealname": "Big"}});
    let search_response = json!({"total": 1, "results": [contact]});

    vec![
        Case {
            name: "hubspot_search_contacts",
            args: vec![
                ("query", json!("ada")),
                ("properties", json!(["email", "firstname"])),
                ("limit", json!(500)),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/crm/v3/objects/contacts/search"),
                vec![],
                Some(json!({
                    "limit": 100,
                    "query": "ada",
                    "properties": ["email", "firstname"],
                })),
                200,
                search_response.clone(),
            )],
            expected: search_response.clone(),
        },
        Case {
            name: "hubspot_get_contact",
            args: vec![
                ("contact_id", json!("1")),
                ("properties", json!(["email", "phone"])),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/crm/v3/objects/contacts/1"),
                vec![("properties", "email,phone")],
                None,
                200,
                contact.clone(),
            )],
            expected: contact.clone(),
        },
        Case {
            name: "hubspot_create_contact",
            args: vec![(
                "properties",
                json!({"email": "ada@example.com", "firstname": "Ada"}),
            )],
            requests: vec![spec(
                HttpMethod::Post,
                url("/crm/v3/objects/contacts"),
                vec![],
                Some(json!({"properties": {"email": "ada@example.com", "firstname": "Ada"}})),
                201,
                contact.clone(),
            )],
            expected: contact.clone(),
        },
        Case {
            name: "hubspot_update_contact",
            args: vec![
                ("contact_id", json!("1")),
                ("properties", json!({"phone": "+123"})),
            ],
            requests: vec![spec(
                HttpMethod::Patch,
                url("/crm/v3/objects/contacts/1"),
                vec![],
                Some(json!({"properties": {"phone": "+123"}})),
                200,
                contact.clone(),
            )],
            expected: contact.clone(),
        },
        Case {
            name: "hubspot_search_companies",
            args: vec![],
            requests: vec![spec(
                HttpMethod::Post,
                url("/crm/v3/objects/companies/search"),
                vec![],
                Some(json!({
                    "limit": 10,
                    "properties": ["name", "domain", "industry"],
                })),
                200,
                json!({"total": 1, "results": [company]}),
            )],
            expected: json!({"total": 1, "results": [company]}),
        },
        Case {
            name: "hubspot_get_company",
            args: vec![("company_id", json!("2"))],
            requests: vec![spec(
                HttpMethod::Get,
                url("/crm/v3/objects/companies/2"),
                vec![],
                None,
                200,
                company.clone(),
            )],
            expected: company.clone(),
        },
        Case {
            name: "hubspot_create_company",
            args: vec![("properties", json!({"name": "Acme", "domain": "acme.com"}))],
            requests: vec![spec(
                HttpMethod::Post,
                url("/crm/v3/objects/companies"),
                vec![],
                Some(json!({"properties": {"name": "Acme", "domain": "acme.com"}})),
                201,
                company.clone(),
            )],
            expected: company.clone(),
        },
        Case {
            name: "hubspot_update_company",
            args: vec![
                ("company_id", json!("2")),
                ("properties", json!({"industry": "Finance"})),
            ],
            requests: vec![spec(
                HttpMethod::Patch,
                url("/crm/v3/objects/companies/2"),
                vec![],
                Some(json!({"properties": {"industry": "Finance"}})),
                200,
                company.clone(),
            )],
            expected: company.clone(),
        },
        Case {
            name: "hubspot_search_deals",
            args: vec![
                ("query", json!("big")),
                ("properties", json!([])),
                ("limit", json!(7)),
            ],
            requests: vec![spec(
                HttpMethod::Post,
                url("/crm/v3/objects/deals/search"),
                vec![],
                Some(json!({
                    "limit": 7,
                    "query": "big",
                    "properties": ["dealname", "amount", "dealstage"],
                })),
                200,
                json!({"total": 1, "results": [deal]}),
            )],
            expected: json!({"total": 1, "results": [deal]}),
        },
        Case {
            name: "hubspot_get_deal",
            args: vec![
                ("deal_id", json!("3")),
                ("properties", json!(["dealname", "amount"])),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/crm/v3/objects/deals/3"),
                vec![("properties", "dealname,amount")],
                None,
                200,
                deal.clone(),
            )],
            expected: deal.clone(),
        },
        Case {
            name: "hubspot_create_deal",
            args: vec![("properties", json!({"dealname": "Big", "amount": "10000"}))],
            requests: vec![spec(
                HttpMethod::Post,
                url("/crm/v3/objects/deals"),
                vec![],
                Some(json!({"properties": {"dealname": "Big", "amount": "10000"}})),
                201,
                deal.clone(),
            )],
            expected: deal.clone(),
        },
        Case {
            name: "hubspot_update_deal",
            args: vec![
                ("deal_id", json!("3")),
                ("properties", json!({"amount": "15000"})),
            ],
            requests: vec![spec(
                HttpMethod::Patch,
                url("/crm/v3/objects/deals/3"),
                vec![],
                Some(json!({"properties": {"amount": "15000"}})),
                200,
                deal.clone(),
            )],
            expected: deal.clone(),
        },
        Case {
            name: "hubspot_delete_object",
            args: vec![
                ("object_type", json!("contacts")),
                ("object_id", json!("1")),
            ],
            requests: vec![spec(
                HttpMethod::Delete,
                url("/crm/v3/objects/contacts/1"),
                vec![],
                None,
                204,
                json!(""),
            )],
            expected: json!({
                "status": "deleted",
                "object_type": "contacts",
                "object_id": "1",
            }),
        },
        Case {
            name: "hubspot_list_associations",
            args: vec![
                ("from_object_type", json!("contacts")),
                ("from_object_id", json!("1")),
                ("to_object_type", json!("deals")),
                ("limit", json!(900)),
            ],
            requests: vec![spec(
                HttpMethod::Get,
                url("/crm/v4/objects/contacts/1/associations/deals"),
                vec![("limit", "500")],
                None,
                200,
                json!({"results": [{"toObjectId": 3, "associationTypes": []}]}),
            )],
            expected: json!({"results": [{"toObjectId": 3, "associationTypes": []}]}),
        },
        Case {
            name: "hubspot_create_association",
            args: vec![
                ("from_object_type", json!("contacts")),
                ("from_object_id", json!("1")),
                ("to_object_type", json!("companies")),
                ("to_object_id", json!("2")),
                ("association_type_id", json!(5)),
                ("account", json!("alt")),
            ],
            requests: vec![spec(
                HttpMethod::Put,
                url("/crm/v4/objects/contacts/1/associations/companies/2"),
                vec![],
                Some(json!([{
                    "associationCategory": "HUBSPOT_DEFINED",
                    "associationTypeId": 5,
                }])),
                200,
                json!({"fromObjectId": 1, "toObjectId": 2}),
            )],
            expected: json!({"fromObjectId": 1, "toObjectId": 2}),
        },
    ]
}

fn success_mock(case: &Case) -> Arc<MockHttpClient> {
    let mut mock = MockHttpClient::new();
    for request in &case.requests {
        mock = mock.with_response_for(
            request.method,
            &request.url,
            request.status,
            request.response.to_string(),
        );
    }
    Arc::new(mock)
}

fn first_request_mock(case: &Case, status: u16, body: impl Into<String>) -> Arc<MockHttpClient> {
    let request = &case.requests[0];
    Arc::new(MockHttpClient::new().with_response_for(request.method, &request.url, status, body))
}

fn assert_request(recorded: &hive_integrations::http::RecordedRequest, expected: &Spec) {
    assert_eq!(recorded.method, expected.method);
    assert_eq!(recorded.url, expected.url);
    assert_eq!(recorded.query, q(&expected.query));
    assert_eq!(recorded.headers, expected_headers());
    assert_eq!(recorded.timeout, Duration::from_secs(30));
    assert!(!recorded.follow_redirects);
    match &expected.body {
        Some(body) => {
            let actual: Value = serde_json::from_str(
                recorded
                    .body
                    .as_deref()
                    .unwrap_or_else(|| panic!("missing body for {}", expected.url)),
            )
            .unwrap_or_else(|error| panic!("body JSON for {}: {error}", expected.url));
            assert_eq!(&actual, body, "body for {}", expected.url);
        }
        None => assert!(
            recorded.body.is_none(),
            "unexpected body for {}",
            expected.url
        ),
    }
}

#[test]
fn module_registers_all_15_actions() {
    let tools = hubspot::tools();
    assert_eq!(tools.len(), 15);
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "hubspot_tool")
    );
}

#[tokio::test]
async fn every_action_returns_the_payload_and_sends_the_upstream_request() {
    let cases = cases();
    assert_eq!(cases.len(), 15);

    for case in cases {
        let mock = success_mock(&case);
        let ctx = context(mock.clone(), TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, case.expected, "returned JSON for {}", case.name);

        let requests = mock.requests();
        assert_eq!(
            requests.len(),
            case.requests.len(),
            "request count for {}",
            case.name
        );
        for (recorded, expected) in requests.iter().zip(&case.requests) {
            assert_request(recorded, expected);
        }
    }
}

#[tokio::test]
async fn every_action_reports_missing_credentials_before_any_request() {
    for case in cases() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone(), "");
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(value, auth_error(), "auth error for {}", case.name);
        assert!(mock.requests().is_empty(), "network for {}", case.name);
    }
}

#[tokio::test]
async fn every_action_maps_401_403_404_and_429_to_the_upstream_dictionary() {
    for case in cases() {
        for (status, message) in [
            (401u16, "Invalid or expired HubSpot access token"),
            (
                403,
                "Insufficient permissions. Check your HubSpot app scopes.",
            ),
            (404, "Resource not found"),
            (429, "HubSpot rate limit exceeded. Try again later."),
        ] {
            let mock = first_request_mock(&case, status, "ignored");
            let ctx = context(mock, TOKEN);
            let value = tool(case.name).call(args(&case.args), &ctx).await;
            assert_eq!(
                value,
                json!({"error": message}),
                "status {status} for {}",
                case.name
            );
        }
    }
}

#[tokio::test]
async fn every_action_maps_other_statuses_to_the_message_or_body() {
    for case in cases() {
        let mock = first_request_mock(&case, 500, json!({"message": "boom"}).to_string());
        let ctx = context(mock, TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "HubSpot API error (HTTP 500): boom"}),
            "JSON detail for {}",
            case.name
        );

        let mock = first_request_mock(&case, 400, "plain failure");
        let ctx = context(mock, TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "HubSpot API error (HTTP 400): plain failure"}),
            "text detail for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn every_action_maps_transport_failures_with_the_upstream_text() {
    for case in cases() {
        let request = &case.requests[0];
        let mock = Arc::new(MockHttpClient::new().with_timeout_for(request.method, &request.url));
        let ctx = context(mock, TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Request timed out"}),
            "timeout for {}",
            case.name
        );

        let mock = Arc::new(MockHttpClient::new().with_network_error_for(
            request.method,
            &request.url,
            "connection refused",
        ));
        let ctx = context(mock, TOKEN);
        let value = tool(case.name).call(args(&case.args), &ctx).await;
        assert_eq!(
            value,
            json!({"error": "Network error: connection refused"}),
            "network for {}",
            case.name
        );
    }
}

#[tokio::test]
async fn transport_errors_redact_the_access_token() {
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Get,
        &url("/crm/v3/objects/contacts/1"),
        &format!("failed with {TOKEN}"),
    ));
    let ctx = context(mock, TOKEN);
    let value = tool("hubspot_get_contact")
        .call(args(&[("contact_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "Network error: failed with [REDACTED]"})
    );
}

#[tokio::test]
async fn delete_object_validates_the_object_type_before_credentials() {
    let mock = Arc::new(MockHttpClient::new());
    // No token: the upstream validation runs before `_get_client`.
    let ctx = context(mock.clone(), "");
    let value = tool("hubspot_delete_object")
        .call(
            args(&[("object_type", json!("tickets")), ("object_id", json!("1"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": "Unsupported object_type: 'tickets'. Use contacts, companies, or deals."})
    );
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn search_defaults_and_empty_property_lists_fall_back_to_the_upstream_defaults() {
    for properties in [None, Some(json!([]))] {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            &url("/crm/v3/objects/contacts/search"),
            200,
            json!({"total": 0, "results": []}).to_string(),
        ));
        let ctx = context(mock.clone(), TOKEN);
        let mut arguments = args(&[]);
        if let Some(properties) = properties {
            arguments.insert("properties".to_string(), properties);
        }
        let value = tool("hubspot_search_contacts").call(arguments, &ctx).await;
        assert_eq!(value, json!({"total": 0, "results": []}));
        let body: Value =
            serde_json::from_str(mock.requests()[0].body.as_deref().expect("body")).expect("JSON");
        assert_eq!(
            body,
            json!({
                "limit": 10,
                "properties": ["email", "firstname", "lastname"],
            })
        );
    }
}

#[tokio::test]
async fn get_without_properties_omits_the_query_parameter() {
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Get,
        &url("/crm/v3/objects/contacts/1"),
        200,
        json!({"id": "1"}).to_string(),
    ));
    let ctx = context(mock.clone(), TOKEN);
    let value = tool("hubspot_get_contact")
        .call(
            args(&[("contact_id", json!("1")), ("properties", json!([]))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"id": "1"}));
    assert!(mock.requests()[0].query.is_empty());
}

#[tokio::test]
async fn missing_required_arguments_are_reported_without_a_request() {
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone(), TOKEN);
    let checks = [
        ("hubspot_get_contact", Map::new(), "contact_id is required"),
        (
            "hubspot_create_contact",
            Map::new(),
            "properties is required",
        ),
        (
            "hubspot_update_contact",
            Map::new(),
            "contact_id is required",
        ),
        ("hubspot_get_company", Map::new(), "company_id is required"),
        (
            "hubspot_create_company",
            Map::new(),
            "properties is required",
        ),
        (
            "hubspot_update_company",
            Map::new(),
            "company_id is required",
        ),
        ("hubspot_get_deal", Map::new(), "deal_id is required"),
        ("hubspot_create_deal", Map::new(), "properties is required"),
        ("hubspot_update_deal", Map::new(), "deal_id is required"),
        (
            "hubspot_delete_object",
            Map::new(),
            "object_type is required",
        ),
        (
            "hubspot_list_associations",
            Map::new(),
            "from_object_type is required",
        ),
        (
            "hubspot_create_association",
            Map::new(),
            "from_object_type is required",
        ),
    ];
    for (name, arguments, message) in checks {
        let value = tool(name).call(arguments, &ctx).await;
        assert_eq!(value, json!({"error": message}), "validation for {name}");
    }

    let value = tool("hubspot_update_contact")
        .call(args(&[("contact_id", json!("1"))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "properties is required"}));
    let value = tool("hubspot_list_associations")
        .call(
            args(&[
                ("from_object_type", json!("contacts")),
                ("from_object_id", json!("1")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "to_object_type is required"}));
    let value = tool("hubspot_create_association")
        .call(
            args(&[
                ("from_object_type", json!("contacts")),
                ("from_object_id", json!("1")),
                ("to_object_type", json!("companies")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "to_object_id is required"}));
    assert!(mock.requests().is_empty());
}
