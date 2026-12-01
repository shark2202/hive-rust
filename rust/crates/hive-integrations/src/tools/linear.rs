//! Linear issue tracking (21 actions).
//!
//! Trace: TOOL-05. Upstream:
//! `tools/src/aden_tools/tools/linear_tool/linear_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/linear.py` (`linear` → `LINEAR_API_KEY`).
//! Contract: `contracts/integration-tools.json` module `linear_tool`.
//!
//! Parity: every action POSTs a GraphQL operation to
//! `https://api.linear.app/graphql` with the upstream headers (raw API key in
//! `Authorization`, JSON content type, JSON accept), a 30 s timeout, and the
//! body `{"query": ..., "variables": ...}` where `variables` is omitted when
//! the upstream truthiness check fails (`None`/`{}`). The mutation/query text
//! is byte-identical to the upstream triple-quoted literals, including the
//! leading newline and indentation. Each action then projects the GraphQL
//! payload exactly like upstream (`result.get("<field>", result)`).
//!
//! Errors keep the upstream dictionaries: the missing-key `{"error", "help"}`
//! object, 401/403/429 texts, `Linear API error (HTTP <status>): <detail>` for
//! other `status >= 400`, `GraphQL error: <messages>` when the response body
//! carries `errors`, and `Request timed out` / `Network error: <message>` for
//! transport failures.
//!
//! Known differences: a successful response whose body is not JSON returns
//! `{"error": "Invalid JSON response: ..."}` (upstream raises an uncaught
//! `JSONDecodeError`); a GraphQL error item without a string `message` falls
//! back to its compact JSON text rather than Python's `str(e)` repr
//! (ADR-003 does not treat library messages as a byte contract).

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str, required_str,
};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "linear_tool";
/// Linear GraphQL endpoint.
pub const API_URL: &str = "https://api.linear.app/graphql";
/// Upstream request timeout (`httpx.post(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

// GraphQL operations. Each literal reproduces the upstream triple-quoted
// string byte for byte: leading newline, eight-space indentation, trailing
// newline and eight spaces.
pub const ISSUE_CREATE: &str = r#"
        mutation IssueCreate($input: IssueCreateInput!) {
            issueCreate(input: $input) {
                success
                issue {
                    id
                    identifier
                    title
                    description
                    url
                    priority
                    state { id name }
                    assignee { id name }
                    labels { nodes { id name } }
                    project { id name }
                    createdAt
                }
            }
        }
        "#;

pub const ISSUE_GET: &str = r#"
        query Issue($id: String!) {
            issue(id: $id) {
                id
                identifier
                title
                description
                url
                priority
                priorityLabel
                state { id name color }
                assignee { id name email }
                labels { nodes { id name color } }
                project { id name }
                team { id name key }
                comments { nodes { id body createdAt user { name } } }
                createdAt
                updatedAt
            }
        }
        "#;

pub const ISSUE_UPDATE: &str = r#"
        mutation IssueUpdate($id: String!, $input: IssueUpdateInput!) {
            issueUpdate(id: $id, input: $input) {
                success
                issue {
                    id
                    identifier
                    title
                    description
                    url
                    priority
                    state { id name }
                    assignee { id name }
                    labels { nodes { id name } }
                    updatedAt
                }
            }
        }
        "#;

pub const ISSUE_DELETE: &str = r#"
        mutation IssueDelete($id: String!) {
            issueDelete(id: $id) {
                success
            }
        }
        "#;

pub const ISSUE_SEARCH: &str = r#"
        query Issues($filter: IssueFilter, $first: Int) {
            issues(filter: $filter, first: $first) {
                nodes {
                    id
                    identifier
                    title
                    description
                    url
                    priority
                    priorityLabel
                    state { id name color }
                    assignee { id name }
                    labels { nodes { id name } }
                    project { id name }
                    team { id name key }
                    createdAt
                    updatedAt
                }
                pageInfo {
                    hasNextPage
                    endCursor
                }
            }
        }
        "#;

pub const COMMENT_CREATE: &str = r#"
        mutation CommentCreate($input: CommentCreateInput!) {
            commentCreate(input: $input) {
                success
                comment {
                    id
                    body
                    createdAt
                    user { id name }
                }
            }
        }
        "#;

pub const PROJECT_CREATE: &str = r#"
        mutation ProjectCreate($input: ProjectCreateInput!) {
            projectCreate(input: $input) {
                success
                project {
                    id
                    name
                    description
                    url
                    state
                    progress
                    targetDate
                    lead { id name }
                    teams { nodes { id name } }
                    createdAt
                }
            }
        }
        "#;

pub const PROJECT_GET: &str = r#"
        query Project($id: String!) {
            project(id: $id) {
                id
                name
                description
                url
                state
                progress
                targetDate
                lead { id name email }
                teams { nodes { id name key } }
                issues { nodes { id identifier title state { name } } }
                createdAt
                updatedAt
            }
        }
        "#;

pub const PROJECT_UPDATE: &str = r#"
        mutation ProjectUpdate($id: String!, $input: ProjectUpdateInput!) {
            projectUpdate(id: $id, input: $input) {
                success
                project {
                    id
                    name
                    description
                    url
                    state
                    progress
                    targetDate
                    updatedAt
                }
            }
        }
        "#;

pub const PROJECT_LIST: &str = r#"
        query Projects($filter: ProjectFilter, $first: Int) {
            projects(filter: $filter, first: $first) {
                nodes {
                    id
                    name
                    description
                    url
                    state
                    progress
                    targetDate
                    lead { id name }
                    teams { nodes { id name } }
                }
                pageInfo {
                    hasNextPage
                    endCursor
                }
            }
        }
        "#;

pub const TEAMS_LIST: &str = r#"
        query Teams {
            teams {
                nodes {
                    id
                    name
                    key
                    description
                    private
                    timezone
                }
            }
        }
        "#;

pub const TEAM_GET: &str = r#"
        query Team($id: String!) {
            team(id: $id) {
                id
                name
                key
                description
                private
                timezone
                states { nodes { id name color type position } }
                labels { nodes { id name color } }
                members { nodes { id name email } }
            }
        }
        "#;

pub const WORKFLOW_STATES_GET: &str = r#"
        query WorkflowStates($teamId: ID!) {
            workflowStates(filter: { team: { id: { eq: $teamId } } }) {
                nodes {
                    id
                    name
                    color
                    type
                    position
                    description
                }
            }
        }
        "#;

pub const LABEL_CREATE: &str = r#"
        mutation IssueLabelCreate($input: IssueLabelCreateInput!) {
            issueLabelCreate(input: $input) {
                success
                issueLabel {
                    id
                    name
                    color
                    description
                }
            }
        }
        "#;

pub const LABELS_LIST: &str = r#"
        query IssueLabels($filter: IssueLabelFilter) {
            issueLabels(filter: $filter) {
                nodes {
                    id
                    name
                    color
                    description
                    team { id name }
                }
            }
        }
        "#;

pub const CYCLES_LIST: &str = r#"
        query Cycles($filter: CycleFilter, $first: Int) {
            cycles(filter: $filter, first: $first) {
                nodes {
                    id
                    number
                    name
                    startsAt
                    endsAt
                    completedAt
                    progress
                    scopeHistory
                    issueCountHistory
                }
                pageInfo {
                    hasNextPage
                    endCursor
                }
            }
        }
        "#;

pub const ISSUE_COMMENTS_LIST: &str = r#"
        query Issue($id: String!) {
            issue(id: $id) {
                comments(first: 50) {
                    nodes {
                        id
                        body
                        createdAt
                        updatedAt
                        user { id name email }
                    }
                }
            }
        }
        "#;

pub const ISSUE_RELATION_CREATE: &str = r#"
        mutation IssueRelationCreate($input: IssueRelationCreateInput!) {
            issueRelationCreate(input: $input) {
                success
                issueRelation {
                    id
                    type
                    issue { id identifier title }
                    relatedIssue { id identifier title }
                }
            }
        }
        "#;

pub const USERS_LIST: &str = r#"
        query Users {
            users {
                nodes {
                    id
                    name
                    displayName
                    email
                    active
                    admin
                    avatarUrl
                }
            }
        }
        "#;

pub const USER_GET: &str = r#"
        query User($id: String!) {
            user(id: $id) {
                id
                name
                displayName
                email
                active
                admin
                avatarUrl
                assignedIssues {
                    nodes {
                        id
                        identifier
                        title
                        state { name }
                    }
                }
            }
        }
        "#;

pub const VIEWER: &str = r#"
        query Viewer {
            viewer {
                id
                name
                displayName
                email
                active
                admin
                avatarUrl
                assignedIssues {
                    nodes {
                        id
                        identifier
                        title
                        state { name }
                        priority
                    }
                }
            }
        }
        "#;

/// Resolve the API key: credential adapter first, environment fallback.
///
/// An explicit empty adapter value means "not configured" and does not fall
/// through to the environment (the overwritten key keeps tests hermetic).
fn api_key(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get("linear") {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var("LINEAR_API_KEY")
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "Linear credentials not configured",
        "help": "Set LINEAR_API_KEY environment variable or configure via credential store. Get an API key at https://linear.app/settings/api",
    })
}

fn headers(api_key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", api_key.to_string()),
        ("Content-Type", "application/json".to_string()),
        ("Accept", "application/json".to_string()),
    ]
}

fn required_arg(args: &Map<String, Value>, name: &str) -> Result<String, Value> {
    required_str(args, name).map_err(|_| error_object(format!("{name} is required")))
}

/// Required list argument (JSON array); a missing or non-array value is a
/// validation failure.
fn required_array(args: &Map<String, Value>, name: &str) -> Result<Vec<Value>, Value> {
    match args.get(name) {
        Some(Value::Array(values)) => Ok(values.clone()),
        _ => Err(error_object(format!("{name} is required"))),
    }
}

/// Optional string that distinguishes "absent/null" (`None`) from a present
/// value (including the empty string), mirroring Python's `is not None` checks.
fn optional_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// Optional integer that distinguishes "absent/null" from a present value.
fn optional_integer(args: &Map<String, Value>, name: &str) -> Option<i64> {
    match args.get(name) {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    }
}

/// Optional list of values.
fn optional_array(args: &Map<String, Value>, name: &str) -> Option<Vec<Value>> {
    match args.get(name) {
        Some(Value::Array(values)) => Some(values.clone()),
        _ => None,
    }
}

/// Upstream `if value:` for optional strings — only non-empty values are sent.
fn insert_truthy_string(input: &mut Value, key: &str, value: Option<String>) {
    if let Some(value) = value
        && !value.is_empty()
    {
        input[key] = json!(value);
    }
}

fn graphql_item_message(item: &Value) -> String {
    item.get("message")
        .and_then(Value::as_str)
        .map_or_else(|| item.to_string(), str::to_string)
}

fn json_message_or(body: &str, fallback: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => map
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| fallback.to_string(), str::to_string),
        _ => fallback.to_string(),
    }
}

/// Transport failure dictionary (upstream `except` clauses in `register_tools`).
fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => error_object("Request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            error_object(format!("Network error: {message}"))
        }
    }
}

/// Upstream `_handle_response`: HTTP status mapping, GraphQL `errors`, and the
/// `data` projection.
fn handle_response(response: &crate::http::HttpResponse) -> Value {
    match response.status {
        401 => error_object("Invalid or expired Linear API key"),
        403 => error_object("Insufficient permissions. Check your Linear API key scopes."),
        429 => error_object("Linear rate limit exceeded. Try again later."),
        status if status >= 400 => {
            let detail = json_message_or(&response.body, &response.body);
            error_object(format!("Linear API error (HTTP {status}): {detail}"))
        }
        _ => {
            let data = match serde_json::from_str::<Value>(&response.body) {
                Ok(data) => data,
                Err(error) => return error_object(format!("Invalid JSON response: {error}")),
            };
            if let Some(errors) = data.get("errors") {
                let messages: Vec<String> = match errors.as_array() {
                    Some(items) => items.iter().map(graphql_item_message).collect(),
                    None => vec![errors.to_string()],
                };
                return error_object(format!("GraphQL error: {}", messages.join("; ")));
            }
            data.get("data").cloned().unwrap_or(data)
        }
    }
}

/// Execute one GraphQL operation (upstream `_execute_query`).
async fn execute(ctx: &ToolContext, api_key: &str, query: &str, variables: Option<Value>) -> Value {
    let mut payload = Map::new();
    payload.insert("query".to_string(), json!(query));
    if let Some(variables) = variables {
        // Parity: `if variables:` treats `None` and `{}` as absent.
        let include = match &variables {
            Value::Null => false,
            Value::Object(map) => !map.is_empty(),
            _ => true,
        };
        if include {
            payload.insert("variables".to_string(), variables);
        }
    }
    let body = Value::Object(payload).to_string();
    let request = HttpRequest::post(API_URL, &headers(api_key), body, TIMEOUT);
    match ctx.http.send(request).await {
        Ok(response) => handle_response(&response),
        Err(error) => transport_error(error),
    }
}

/// Project a GraphQL field, falling back to the whole data object upstream
/// (`result.get("<field>", result)`).
fn project(result: Value, field: &str) -> Value {
    if result.get("error").is_some() {
        return result;
    }
    result.get(field).cloned().unwrap_or(result)
}

// --- Issues ---

fn handler_issue_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(title) = required_arg(&args, "title") else {
            return error_object("title is required");
        };
        let Ok(team_id) = required_arg(&args, "team_id") else {
            return error_object("team_id is required");
        };
        let mut input = json!({"title": title, "teamId": team_id});
        insert_truthy_string(
            &mut input,
            "description",
            optional_string(&args, "description"),
        );
        insert_truthy_string(
            &mut input,
            "assigneeId",
            optional_string(&args, "assignee_id"),
        );
        if let Some(priority) = optional_integer(&args, "priority") {
            input["priority"] = json!(priority);
        }
        if let Some(labels) = optional_array(&args, "label_ids")
            && !labels.is_empty()
        {
            input["labelIds"] = json!(labels);
        }
        insert_truthy_string(
            &mut input,
            "projectId",
            optional_string(&args, "project_id"),
        );
        insert_truthy_string(&mut input, "stateId", optional_string(&args, "state_id"));

        let result = execute(&ctx, &api_key, ISSUE_CREATE, Some(json!({"input": input}))).await;
        project(result, "issueCreate")
    })
}

fn handler_issue_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(issue_id) = required_arg(&args, "issue_id") else {
            return error_object("issue_id is required");
        };
        let result = execute(&ctx, &api_key, ISSUE_GET, Some(json!({"id": issue_id}))).await;
        project(result, "issue")
    })
}

fn handler_issue_update(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(issue_id) = required_arg(&args, "issue_id") else {
            return error_object("issue_id is required");
        };
        let mut input = json!({});
        if let Some(title) = optional_string(&args, "title") {
            input["title"] = json!(title);
        }
        if let Some(description) = optional_string(&args, "description") {
            input["description"] = json!(description);
        }
        if let Some(state_id) = optional_string(&args, "state_id") {
            input["stateId"] = json!(state_id);
        }
        if let Some(assignee_id) = optional_string(&args, "assignee_id") {
            input["assigneeId"] = json!(assignee_id);
        }
        if let Some(priority) = optional_integer(&args, "priority") {
            input["priority"] = json!(priority);
        }
        if let Some(labels) = optional_array(&args, "label_ids") {
            input["labelIds"] = json!(labels);
        }

        let result = execute(
            &ctx,
            &api_key,
            ISSUE_UPDATE,
            Some(json!({"id": issue_id, "input": input})),
        )
        .await;
        project(result, "issueUpdate")
    })
}

fn handler_issue_delete(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(issue_id) = required_arg(&args, "issue_id") else {
            return error_object("issue_id is required");
        };
        let result = execute(&ctx, &api_key, ISSUE_DELETE, Some(json!({"id": issue_id}))).await;
        project(result, "issueDelete")
    })
}

fn handler_issue_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let mut filter = json!({});
        if let Some(query) = optional_string(&args, "query")
            && !query.is_empty()
        {
            filter["or"] = json!([
                {"title": {"containsIgnoreCase": query}},
                {"description": {"containsIgnoreCase": query}},
            ]);
        }
        if let Some(team_id) = optional_string(&args, "team_id")
            && !team_id.is_empty()
        {
            filter["team"] = json!({"id": {"eq": team_id}});
        }
        if let Some(assignee_id) = optional_string(&args, "assignee_id")
            && !assignee_id.is_empty()
        {
            filter["assignee"] = json!({"id": {"eq": assignee_id}});
        }
        if let Some(state_id) = optional_string(&args, "state_id")
            && !state_id.is_empty()
        {
            filter["state"] = json!({"id": {"eq": state_id}});
        }
        if let Some(labels) = optional_array(&args, "label_ids")
            && !labels.is_empty()
        {
            filter["labels"] = json!({"id": {"in": labels}});
        }
        if let Some(project_id) = optional_string(&args, "project_id")
            && !project_id.is_empty()
        {
            filter["project"] = json!({"id": {"eq": project_id}});
        }

        let limit = optional_integer(&args, "limit").unwrap_or(50).min(100);
        let variables = if filter.as_object().is_some_and(|map| !map.is_empty()) {
            json!({"first": limit, "filter": filter})
        } else {
            json!({"first": limit})
        };

        let result = execute(&ctx, &api_key, ISSUE_SEARCH, Some(variables)).await;
        if result.get("error").is_some() {
            return result;
        }
        let issues = result.get("issues").cloned().unwrap_or_else(|| json!({}));
        let nodes = issues
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let has_next_page = issues
            .get("pageInfo")
            .and_then(|page| page.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        json!({
            "issues": nodes,
            "total": nodes.len(),
            "hasNextPage": has_next_page,
        })
    })
}

fn handler_issue_add_comment(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(issue_id) = required_arg(&args, "issue_id") else {
            return error_object("issue_id is required");
        };
        let Ok(body) = required_arg(&args, "body") else {
            return error_object("body is required");
        };
        let result = execute(
            &ctx,
            &api_key,
            COMMENT_CREATE,
            Some(json!({"input": {"issueId": issue_id, "body": body}})),
        )
        .await;
        project(result, "commentCreate")
    })
}

// --- Projects ---

fn handler_project_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(name) = required_arg(&args, "name") else {
            return error_object("name is required");
        };
        let Ok(team_ids) = required_array(&args, "team_ids") else {
            return error_object("team_ids is required");
        };
        let mut input = json!({"name": name, "teamIds": team_ids});
        insert_truthy_string(
            &mut input,
            "description",
            optional_string(&args, "description"),
        );
        insert_truthy_string(&mut input, "state", optional_string(&args, "state"));
        insert_truthy_string(
            &mut input,
            "targetDate",
            optional_string(&args, "target_date"),
        );
        insert_truthy_string(&mut input, "leadId", optional_string(&args, "lead_id"));

        let result = execute(
            &ctx,
            &api_key,
            PROJECT_CREATE,
            Some(json!({"input": input})),
        )
        .await;
        project(result, "projectCreate")
    })
}

fn handler_project_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(project_id) = required_arg(&args, "project_id") else {
            return error_object("project_id is required");
        };
        let result = execute(&ctx, &api_key, PROJECT_GET, Some(json!({"id": project_id}))).await;
        project(result, "project")
    })
}

fn handler_project_update(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(project_id) = required_arg(&args, "project_id") else {
            return error_object("project_id is required");
        };
        let mut input = json!({});
        if let Some(name) = optional_string(&args, "name") {
            input["name"] = json!(name);
        }
        if let Some(description) = optional_string(&args, "description") {
            input["description"] = json!(description);
        }
        if let Some(state) = optional_string(&args, "state") {
            input["state"] = json!(state);
        }
        if let Some(target_date) = optional_string(&args, "target_date") {
            input["targetDate"] = json!(target_date);
        }

        let result = execute(
            &ctx,
            &api_key,
            PROJECT_UPDATE,
            Some(json!({"id": project_id, "input": input})),
        )
        .await;
        project(result, "projectUpdate")
    })
}

fn handler_project_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let mut filter = json!({});
        if let Some(team_id) = optional_string(&args, "team_id")
            && !team_id.is_empty()
        {
            filter["accessibleTeams"] = json!({"id": {"eq": team_id}});
        }
        if let Some(state) = optional_string(&args, "state")
            && !state.is_empty()
        {
            filter["state"] = json!({"eq": state});
        }

        let limit = optional_integer(&args, "limit").unwrap_or(50).min(100);
        let variables = if filter.as_object().is_some_and(|map| !map.is_empty()) {
            json!({"first": limit, "filter": filter})
        } else {
            json!({"first": limit})
        };

        let result = execute(&ctx, &api_key, PROJECT_LIST, Some(variables)).await;
        if result.get("error").is_some() {
            return result;
        }
        let projects = result.get("projects").cloned().unwrap_or_else(|| json!({}));
        let nodes = projects
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let has_next_page = projects
            .get("pageInfo")
            .and_then(|page| page.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        json!({
            "projects": nodes,
            "total": nodes.len(),
            "hasNextPage": has_next_page,
        })
    })
}

// --- Teams ---

fn handler_teams_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let _ = args;
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let result = execute(&ctx, &api_key, TEAMS_LIST, None).await;
        if result.get("error").is_some() {
            return result;
        }
        let teams = result.get("teams").cloned().unwrap_or_else(|| json!({}));
        let nodes = teams
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({"teams": nodes, "total": nodes.len()})
    })
}

fn handler_team_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(team_id) = required_arg(&args, "team_id") else {
            return error_object("team_id is required");
        };
        let result = execute(&ctx, &api_key, TEAM_GET, Some(json!({"id": team_id}))).await;
        project(result, "team")
    })
}

fn handler_workflow_states_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(team_id) = required_arg(&args, "team_id") else {
            return error_object("team_id is required");
        };
        let result = execute(
            &ctx,
            &api_key,
            WORKFLOW_STATES_GET,
            Some(json!({"teamId": team_id})),
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let states = result
            .get("workflowStates")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let nodes = states
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({"states": nodes, "total": nodes.len()})
    })
}

// --- Labels ---

fn handler_label_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(name) = required_arg(&args, "name") else {
            return error_object("name is required");
        };
        let Ok(team_id) = required_arg(&args, "team_id") else {
            return error_object("team_id is required");
        };
        let mut input = json!({"name": name, "teamId": team_id});
        insert_truthy_string(&mut input, "color", optional_string(&args, "color"));
        insert_truthy_string(
            &mut input,
            "description",
            optional_string(&args, "description"),
        );

        let result = execute(&ctx, &api_key, LABEL_CREATE, Some(json!({"input": input}))).await;
        project(result, "issueLabelCreate")
    })
}

fn handler_labels_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let mut variables = json!({});
        if let Some(team_id) = optional_string(&args, "team_id")
            && !team_id.is_empty()
        {
            variables["filter"] = json!({"team": {"id": {"eq": team_id}}});
        }

        let result = execute(&ctx, &api_key, LABELS_LIST, Some(variables)).await;
        if result.get("error").is_some() {
            return result;
        }
        let labels = result
            .get("issueLabels")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let nodes = labels
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({"labels": nodes, "total": nodes.len()})
    })
}

// --- Cycles ---

fn handler_cycles_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(team_id) = required_arg(&args, "team_id") else {
            return error_object("team_id is required");
        };
        let limit = optional_integer(&args, "limit").unwrap_or(50).min(100);
        let variables = json!({
            "first": limit,
            "filter": {"team": {"id": {"eq": team_id}}},
        });

        let result = execute(&ctx, &api_key, CYCLES_LIST, Some(variables)).await;
        if result.get("error").is_some() {
            return result;
        }
        let cycles = result.get("cycles").cloned().unwrap_or_else(|| json!({}));
        let nodes = cycles
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let has_next_page = cycles
            .get("pageInfo")
            .and_then(|page| page.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        json!({
            "cycles": nodes,
            "total": nodes.len(),
            "hasNextPage": has_next_page,
        })
    })
}

fn handler_issue_comments_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(issue_id) = required_arg(&args, "issue_id") else {
            return error_object("issue_id is required");
        };
        let result = execute(
            &ctx,
            &api_key,
            ISSUE_COMMENTS_LIST,
            Some(json!({"id": issue_id})),
        )
        .await;
        if result.get("error").is_some() {
            return result;
        }
        let issue = result.get("issue").cloned().unwrap_or_else(|| json!({}));
        let comments = issue.get("comments").cloned().unwrap_or_else(|| json!({}));
        let nodes = comments
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({"comments": nodes, "total": nodes.len()})
    })
}

fn handler_issue_relation_create(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(issue_id) = required_arg(&args, "issue_id") else {
            return error_object("issue_id is required");
        };
        let Ok(related_issue_id) = required_arg(&args, "related_issue_id") else {
            return error_object("related_issue_id is required");
        };
        let relation_type = optional_str(&args, "relation_type", "related");
        let result = execute(
            &ctx,
            &api_key,
            ISSUE_RELATION_CREATE,
            Some(json!({"input": {
                "issueId": issue_id,
                "relatedIssueId": related_issue_id,
                "type": relation_type,
            }})),
        )
        .await;
        project(result, "issueRelationCreate")
    })
}

// --- Users ---

fn handler_users_list(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let _ = args;
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let result = execute(&ctx, &api_key, USERS_LIST, None).await;
        if result.get("error").is_some() {
            return result;
        }
        let users = result.get("users").cloned().unwrap_or_else(|| json!({}));
        let nodes = users
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        json!({"users": nodes, "total": nodes.len()})
    })
}

fn handler_user_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let Ok(user_id) = required_arg(&args, "user_id") else {
            return error_object("user_id is required");
        };
        let result = execute(&ctx, &api_key, USER_GET, Some(json!({"id": user_id}))).await;
        project(result, "user")
    })
}

fn handler_viewer(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let _ = args;
    let ctx = ctx.clone();
    Box::pin(async move {
        let Some(api_key) = api_key(&ctx) else {
            return auth_error();
        };
        let result = execute(&ctx, &api_key, VIEWER, None).await;
        project(result, "viewer")
    })
}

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
                "linear_issue_create",
                "Create a new Linear issue.",
                vec![
                    ParamDef::required("title", "string"),
                    ParamDef::required("team_id", "string"),
                    optional("description", "string", json!(null)),
                    optional("assignee_id", "string", json!(null)),
                    optional("priority", "integer", json!(null)),
                    optional("label_ids", "array", json!(null)),
                    optional("project_id", "string", json!(null)),
                    optional("state_id", "string", json!(null)),
                ],
            ),
            handler_issue_create,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_get",
                "Get a Linear issue by ID or identifier.",
                vec![ParamDef::required("issue_id", "string")],
            ),
            handler_issue_get,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_update",
                "Update an existing Linear issue.",
                vec![
                    ParamDef::required("issue_id", "string"),
                    optional("title", "string", json!(null)),
                    optional("description", "string", json!(null)),
                    optional("state_id", "string", json!(null)),
                    optional("assignee_id", "string", json!(null)),
                    optional("priority", "integer", json!(null)),
                    optional("label_ids", "array", json!(null)),
                ],
            ),
            handler_issue_update,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_delete",
                "Delete a Linear issue.",
                vec![ParamDef::required("issue_id", "string")],
            ),
            handler_issue_delete,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_search",
                "Search Linear issues with filters.",
                vec![
                    optional("query", "string", json!(null)),
                    optional("team_id", "string", json!(null)),
                    optional("assignee_id", "string", json!(null)),
                    optional("state_id", "string", json!(null)),
                    optional("label_ids", "array", json!(null)),
                    optional("project_id", "string", json!(null)),
                    optional("limit", "integer", json!(50)),
                ],
            ),
            handler_issue_search,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_add_comment",
                "Add a comment to a Linear issue.",
                vec![
                    ParamDef::required("issue_id", "string"),
                    ParamDef::required("body", "string"),
                ],
            ),
            handler_issue_add_comment,
        ),
        RegisteredTool::new(
            definition(
                "linear_project_create",
                "Create a new Linear project.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::required("team_ids", "array"),
                    optional("description", "string", json!(null)),
                    optional("state", "string", json!(null)),
                    optional("target_date", "string", json!(null)),
                    optional("lead_id", "string", json!(null)),
                ],
            ),
            handler_project_create,
        ),
        RegisteredTool::new(
            definition(
                "linear_project_get",
                "Get a Linear project by ID.",
                vec![ParamDef::required("project_id", "string")],
            ),
            handler_project_get,
        ),
        RegisteredTool::new(
            definition(
                "linear_project_update",
                "Update a Linear project.",
                vec![
                    ParamDef::required("project_id", "string"),
                    optional("name", "string", json!(null)),
                    optional("description", "string", json!(null)),
                    optional("state", "string", json!(null)),
                    optional("target_date", "string", json!(null)),
                ],
            ),
            handler_project_update,
        ),
        RegisteredTool::new(
            definition(
                "linear_project_list",
                "List Linear projects with optional filters.",
                vec![
                    optional("team_id", "string", json!(null)),
                    optional("state", "string", json!(null)),
                    optional("limit", "integer", json!(50)),
                ],
            ),
            handler_project_list,
        ),
        RegisteredTool::new(
            definition(
                "linear_teams_list",
                "List all teams in the Linear workspace.",
                vec![],
            ),
            handler_teams_list,
        ),
        RegisteredTool::new(
            definition(
                "linear_team_get",
                "Get team details including workflow states and members.",
                vec![ParamDef::required("team_id", "string")],
            ),
            handler_team_get,
        ),
        RegisteredTool::new(
            definition(
                "linear_workflow_states_get",
                "Get workflow states for a team (e.g., Backlog, Todo, In Progress, Done).",
                vec![ParamDef::required("team_id", "string")],
            ),
            handler_workflow_states_get,
        ),
        RegisteredTool::new(
            definition(
                "linear_label_create",
                "Create a new label for a team.",
                vec![
                    ParamDef::required("name", "string"),
                    ParamDef::required("team_id", "string"),
                    optional("color", "string", json!(null)),
                    optional("description", "string", json!(null)),
                ],
            ),
            handler_label_create,
        ),
        RegisteredTool::new(
            definition(
                "linear_labels_list",
                "List all labels, optionally filtered by team.",
                vec![optional("team_id", "string", json!(null))],
            ),
            handler_labels_list,
        ),
        RegisteredTool::new(
            definition(
                "linear_users_list",
                "List all users in the Linear workspace.",
                vec![],
            ),
            handler_users_list,
        ),
        RegisteredTool::new(
            definition(
                "linear_user_get",
                "Get user details and assigned issues.",
                vec![ParamDef::required("user_id", "string")],
            ),
            handler_user_get,
        ),
        RegisteredTool::new(
            definition(
                "linear_viewer",
                "Get details about the authenticated user (viewer).",
                vec![],
            ),
            handler_viewer,
        ),
        RegisteredTool::new(
            definition(
                "linear_cycles_list",
                "List cycles (sprints) for a Linear team.",
                vec![
                    ParamDef::required("team_id", "string"),
                    optional("limit", "integer", json!(50)),
                ],
            ),
            handler_cycles_list,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_comments_list",
                "List comments on a Linear issue.",
                vec![ParamDef::required("issue_id", "string")],
            ),
            handler_issue_comments_list,
        ),
        RegisteredTool::new(
            definition(
                "linear_issue_relation_create",
                "Create a relation between two Linear issues.",
                vec![
                    ParamDef::required("issue_id", "string"),
                    ParamDef::required("related_issue_id", "string"),
                    optional("relation_type", "string", json!("related")),
                ],
            ),
            handler_issue_relation_create,
        ),
    ]
}
