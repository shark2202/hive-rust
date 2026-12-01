//! Ported integration modules.
//!
//! Trace: TOOL-02/TOOL-03. Each module ports one upstream package directory
//! (`tools/src/aden_tools/tools/<module>/`) and exposes its `@mcp.tool()`
//! functions as [`RegisteredTool`]s. The registry is explicit (ADR-006): a new
//! module is added here and nowhere else.

pub mod airtable;
pub mod arxiv;
pub mod asana;
pub mod attach_file;
pub mod attio;
pub mod aws_s3;
pub mod azure_sql;
pub mod bigquery;
pub mod brevo;
pub mod calcom;
pub mod calendar;
pub mod calendly;
pub mod cloudflare;
pub mod confluence;
pub mod csv;
pub mod dns_security;
pub mod docker_hub;
pub mod duckduckgo;
pub mod email;
pub mod freshdesk;
pub mod github;
pub mod gitlab;
pub mod gmail;
pub mod google_docs;
pub mod google_sheets;
pub mod greenhouse;
pub mod http_headers;
pub mod hubspot;
pub mod huggingface;
pub mod image_gen;
pub mod intercom;
pub mod jira;
pub mod linear;
pub mod microsoft_graph;
pub mod news;
pub mod notion;
pub mod openmeteo;
pub mod pinecone;
pub mod pipedrive;
pub mod port_scanner;
pub mod prometheus;
pub mod redis;
pub mod redshift;
pub mod risk_scorer;
pub mod shopify;
pub mod similarweb;
pub mod slack;
pub mod snowflake;
pub mod ssl_tls;
pub mod stripe;
pub mod subdomain;
pub mod tech_stack;
pub mod telegram;
pub mod time;
pub mod trello;
pub mod vision;
pub mod web_scrape;
pub mod web_search;
pub mod wikipedia;
pub mod youtube_transcript;
pub mod zoom;

mod pyjson;

use crate::catalog::RegisteredTool;

pub use crate::catalog::ToolFuture;

/// Every ported tool, in upstream module order.
pub fn registry() -> Vec<RegisteredTool> {
    let mut tools = Vec::new();
    tools.extend(time::tools());
    tools.extend(wikipedia::tools());
    tools.extend(openmeteo::tools());
    tools.extend(risk_scorer::tools());
    tools.extend(subdomain::tools());
    tools.extend(csv::tools());
    tools.extend(docker_hub::tools());
    tools.extend(http_headers::tools());
    tools.extend(tech_stack::tools());
    tools.extend(port_scanner::tools());
    tools.extend(huggingface::tools());
    tools.extend(web_search::tools());
    tools.extend(arxiv::tools());
    tools.extend(similarweb::tools());
    tools.extend(news::tools());
    tools.extend(web_scrape::tools());
    tools.extend(dns_security::tools());
    tools.extend(ssl_tls::tools());
    tools.extend(bigquery::tools());
    tools.extend(snowflake::tools());
    tools.extend(azure_sql::tools());
    tools.extend(redshift::tools());
    tools.extend(prometheus::tools());
    tools.extend(duckduckgo::tools());
    tools.extend(youtube_transcript::tools());
    tools.extend(attach_file::tools());
    tools.extend(image_gen::tools());
    tools.extend(email::tools());
    tools.extend(linear::tools());
    tools.extend(github::tools());
    tools.extend(notion::tools());
    tools.extend(jira::tools());
    tools.extend(confluence::tools());
    tools.extend(trello::tools());
    tools.extend(stripe::tools());
    tools.extend(slack::tools());
    tools.extend(cloudflare::tools());
    tools.extend(freshdesk::tools());
    tools.extend(attio::tools());
    tools.extend(hubspot::tools());
    tools.extend(telegram::tools());
    tools.extend(google_docs::tools());
    tools.extend(intercom::tools());
    tools.extend(microsoft_graph::tools());
    tools.extend(airtable::tools());
    tools.extend(gmail::tools());
    tools.extend(google_sheets::tools());
    tools.extend(pipedrive::tools());
    tools.extend(redis::tools());
    tools.extend(asana::tools());
    tools.extend(brevo::tools());
    tools.extend(calcom::tools());
    tools.extend(gitlab::tools());
    tools.extend(greenhouse::tools());
    tools.extend(pinecone::tools());
    tools.extend(aws_s3::tools());
    tools.extend(calendar::tools());
    tools.extend(calendly::tools());
    tools.extend(shopify::tools());
    tools.extend(vision::tools());
    tools.extend(zoom::tools());
    tools
}

/// Names of the upstream modules ported so far (used by the coverage check to
/// distinguish "not ported yet" from "ported but incomplete").
pub const PORTED_MODULES: &[&str] = &[
    "time_tool",
    "wikipedia_tool",
    "openmeteo_tool",
    "risk_scorer",
    "subdomain_enumerator",
    "csv_tool",
    "docker_hub_tool",
    "http_headers_scanner",
    "tech_stack_detector",
    "port_scanner",
    "huggingface_tool",
    "web_search_tool",
    "arxiv_tool",
    "similarweb_tool",
    "news_tool",
    "web_scrape_tool",
    "dns_security_scanner",
    "ssl_tls_scanner",
    "bigquery_tool",
    "snowflake_tool",
    "azure_sql_tool",
    "redshift_tool",
    "prometheus_tool",
    "duckduckgo_tool",
    "youtube_transcript_tool",
    "attach_file_tool",
    "image_gen_tool",
    "email_tool",
    "linear_tool",
    "github_tool",
    "notion_tool",
    "jira_tool",
    "confluence_tool",
    "trello_tool",
    "stripe_tool",
    "slack_tool",
    "cloudflare_tool",
    "freshdesk_tool",
    "attio_tool",
    "hubspot_tool",
    "telegram_tool",
    "google_docs_tool",
    "intercom_tool",
    "microsoft_graph_tool",
    "airtable_tool",
    "gmail_tool",
    "google_sheets_tool",
    "pipedrive_tool",
    "redis_tool",
    "asana_tool",
    "brevo_tool",
    "calcom_tool",
    "gitlab_tool",
    "greenhouse_tool",
    "pinecone_tool",
    "aws_s3_tool",
    "calendar_tool",
    "calendly_tool",
    "shopify_tool",
    "vision_tool",
    "zoom_tool",
];
