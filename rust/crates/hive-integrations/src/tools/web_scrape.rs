//! Web scraping (HTML → text extraction).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/web_scrape_tool/web_scrape_tool.py`
//! (`web_scrape`). Contract: `contracts/integration-tools.json` module
//! `web_scrape_tool`.
//!
//! Parity: URL normalisation (`https://` prefix), the SSRF block dictionaries,
//! the optional `robots.txt` check (5 s timeout, `RobotFileParser` prefix
//! rules), the 30 s page fetch, the 200/HTML-content checks and their hints,
//! JSON-LD + Open Graph extraction, noise removal (script/style/nav/footer/
//! header/aside/noscript/iframe), title/description/heading/page-type
//! derivation, content auto-detection, `[text](url)` link inlining, the
//! paragraph/line normalisation, the artifact file (`web_scrape_<ms>_<host>.txt`)
//! and the metadata-only response object.
//!
//! Approximations (upstream uses Playwright + BeautifulSoup):
//! - JavaScript rendering is not performed; the fetched HTML is parsed as-is;
//! - HTML parsing, CSS-selector support and entity decoding use regexes and
//!   cover the common forms (tag / `.class` / `#id` / `tag.class` /
//!   `[attr=value]` selectors, the standard named entities); nested
//!   same-name elements and exotic markup may differ;
//! - SSRF resolution checks IP literals and obvious local hostnames but does
//!   not perform DNS lookups (that would require network access in tests,
//!   R-020), so DNS-rebinding protection is weaker than upstream;
//! - transport failures are reported as `Browser error: <message>` (Playwright
//!   error text), and redirects are followed by the HTTP client.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "web_scrape_tool";
/// Browser-like User-Agent used for page and robots.txt requests.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// Upstream page timeout (`page.goto(..., timeout=30000)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Upstream robots.txt timeout (`httpx.AsyncClient(timeout=5.0)`).
pub const ROBOTS_TIMEOUT: Duration = Duration::from_secs(5);
/// Upstream caps the heading outline at 100 entries.
const MAX_HEADINGS: usize = 100;
/// Upstream caps collected links at 50.
const MAX_LINKS: usize = 50;

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn option_string(args: &Map<String, Value>, name: &str) -> Option<String> {
    match args.get(name) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => Some(other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// HTML helpers (regex approximation of BeautifulSoup)
// ---------------------------------------------------------------------------

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let regex =
        Regex::new(r"&(#x?[0-9A-Fa-f]+|[a-zA-Z][a-zA-Z0-9]+);").expect("constant entity regex");
    regex
        .replace_all(input, |captures: &regex::Captures| {
            let entity = captures
                .get(1)
                .map(|matched| matched.as_str())
                .unwrap_or("");
            entity_value(entity).unwrap_or_else(|| {
                captures
                    .get(0)
                    .map(|matched| matched.as_str().to_string())
                    .unwrap_or_default()
            })
        })
        .into_owned()
}

fn entity_value(entity: &str) -> Option<String> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .map(String::from);
    }
    if let Some(decimal) = entity.strip_prefix('#') {
        return decimal
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(String::from);
    }
    let value = match entity.to_ascii_lowercase().as_str() {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "ndash" => "–",
        "mdash" => "—",
        "hellip" => "…",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        _ => return None,
    };
    Some(value.to_string())
}

/// BeautifulSoup `get_text(strip=True)` for one element's inner HTML.
fn text_content(fragment: &str) -> String {
    let without_tags = Regex::new(r"(?is)<[^>]*>")
        .expect("constant tag regex")
        .replace_all(fragment, "")
        .into_owned();
    decode_entities(&without_tags).trim().to_string()
}

/// Parse the attributes of one opening tag.
fn parse_attributes(source: &str) -> Vec<(String, String)> {
    let regex = Regex::new(
        r#"(?is)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#,
    )
    .expect("constant attribute regex");
    regex
        .captures_iter(source)
        .map(|captures| {
            let name = captures
                .get(1)
                .map(|matched| matched.as_str().to_ascii_lowercase())
                .unwrap_or_default();
            let value = captures
                .get(2)
                .or_else(|| captures.get(3))
                .or_else(|| captures.get(4))
                .map(|matched| matched.as_str())
                .unwrap_or("");
            (name, decode_entities(value))
        })
        .collect()
}

fn attribute<'a>(attributes: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn has_class(attributes: &[(String, String)], class: &str) -> bool {
    attribute(attributes, "class").is_some_and(|value| {
        value
            .split_whitespace()
            .any(|token| token.eq_ignore_ascii_case(class))
    })
}

/// Return the inner HTML of the first element named `tag` at or after
/// `search_from`, balancing nested occurrences of the same tag.
fn find_element_inner(html: &str, tag: &str, search_from: usize) -> Option<String> {
    let open = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>")).ok()?;
    let found = open.find(html.get(search_from..)?)?;
    let open_end = search_from + found.end();
    if found.as_str().trim_end().ends_with("/>") {
        return Some(String::new());
    }
    let close = Regex::new(&format!(r"(?is)</{tag}\s*>")).ok()?;
    let mut depth = 1usize;
    let mut position = open_end;
    loop {
        let next_open = open
            .find(html.get(position..)?)
            .map(|matched| (position + matched.start(), position + matched.end()));
        let next_close = close
            .find(html.get(position..)?)
            .map(|matched| (position + matched.start(), position + matched.end()));
        match (next_open, next_close) {
            (Some((open_at, open_after)), Some((close_at, _))) if open_at < close_at => {
                depth += 1;
                position = open_after;
            }
            (_, Some((close_at, close_after))) => {
                depth -= 1;
                if depth == 0 {
                    return Some(html.get(open_end..close_at)?.to_string());
                }
                position = close_after;
            }
            (Some((_, open_after)), None) => {
                depth += 1;
                position = open_after;
            }
            (None, None) => return Some(html.get(open_end..)?.to_string()),
        }
    }
}

/// First element whose tag/attributes satisfy `predicate`, returning its inner
/// HTML (BeautifulSoup `find`).
fn find_element<F>(html: &str, predicate: F) -> Option<String>
where
    F: Fn(&str, &[(String, String)]) -> bool,
{
    let regex =
        Regex::new(r"(?is)<([a-zA-Z][a-zA-Z0-9]*)\b([^>]*)>").expect("constant opening-tag regex");
    for captures in regex.captures_iter(html) {
        let Some(tag_match) = captures.get(1) else {
            continue;
        };
        let tag = tag_match.as_str().to_ascii_lowercase();
        let attributes = parse_attributes(captures.get(2).map_or("", |matched| matched.as_str()));
        if predicate(&tag, &attributes) {
            // Start at the opening `<`, not at the tag-name group.
            let start = captures.get(0).map_or(0, |matched| matched.start());
            return find_element_inner(html, &tag, start);
        }
    }
    None
}

/// Remove noise elements (script/style/nav/footer/header/aside/noscript/iframe).
fn remove_noise(html: &str) -> String {
    let mut current = html.to_string();
    for tag in [
        "script", "style", "nav", "footer", "header", "aside", "noscript", "iframe",
    ] {
        if let Ok(regex) = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")) {
            current = regex.replace_all(&current, "").into_owned();
        }
        if let Ok(regex) = Regex::new(&format!(r"(?is)<{tag}\b[^>]*/>")) {
            current = regex.replace_all(&current, "").into_owned();
        }
    }
    current
}

fn extract_json_ld(html: &str) -> Vec<Value> {
    let regex = Regex::new(
        r#"(?is)<script\b[^>]*\btype\s*=\s*(?:"application/ld\+json"|'application/ld\+json')[^>]*>(.*?)</script\s*>"#,
    )
    .expect("constant JSON-LD regex");
    regex
        .captures_iter(html)
        .filter_map(|captures| {
            let raw = captures.get(1)?.as_str();
            if raw.trim().is_empty() {
                return None;
            }
            serde_json::from_str(raw).ok()
        })
        .collect()
}

fn extract_open_graph(html: &str) -> Map<String, Value> {
    let regex = Regex::new(r"(?is)<meta\b([^>]*)>").expect("constant meta regex");
    let mut graph = Map::new();
    for captures in regex.captures_iter(html) {
        let attributes = parse_attributes(captures.get(1).map_or("", |matched| matched.as_str()));
        let Some(key) = attribute(&attributes, "property")
            .unwrap_or("")
            .trim()
            .strip_prefix("og:")
        else {
            continue;
        };
        let value = attribute(&attributes, "content").unwrap_or("").trim();
        if !value.is_empty() {
            graph.insert(key.to_string(), json!(value));
        }
    }
    graph
}

fn meta_description(html: &str) -> Option<String> {
    let regex = Regex::new(r"(?is)<meta\b([^>]*)>").expect("constant meta regex");
    for captures in regex.captures_iter(html) {
        let attributes = parse_attributes(captures.get(1).map_or("", |matched| matched.as_str()));
        let name = attribute(&attributes, "name").unwrap_or("").trim();
        if name.eq_ignore_ascii_case("description") {
            return Some(attribute(&attributes, "content").unwrap_or("").to_string());
        }
    }
    None
}

fn extract_title(html: &str) -> String {
    find_element_inner(html, "title", 0)
        .map(|inner| text_content(&inner))
        .unwrap_or_default()
}

fn extract_headings(html: &str) -> Vec<Value> {
    let regex = Regex::new(r"(?is)<h([1-6])\b[^>]*>").expect("constant heading regex");
    let mut headings = Vec::new();
    for captures in regex.captures_iter(html) {
        let Some(level) = captures
            .get(1)
            .and_then(|matched| matched.as_str().parse::<u32>().ok())
        else {
            continue;
        };
        let start = captures.get(0).map_or(0, |matched| matched.start());
        let Some(inner) = find_element_inner(html, &format!("h{level}"), start) else {
            continue;
        };
        let text = text_content(&inner);
        if !text.is_empty() {
            headings.push(json!({"level": level, "text": text}));
        }
        if headings.len() >= MAX_HEADINGS {
            break;
        }
    }
    headings
}

fn count_opening_tags(html: &str, tag: &str) -> usize {
    Regex::new(&format!(r"(?is)<{tag}\b"))
        .map(|regex| regex.find_iter(html).count())
        .unwrap_or(0)
}

fn select_one(html: &str, selector: &str) -> Option<String> {
    let selector = selector.trim();
    if selector.is_empty() {
        return None;
    }
    if let Some(rest) = selector
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        let (name, value) = rest.split_once('=')?;
        let value = value
            .trim()
            .trim_matches(|character| character == '"' || character == '\'');
        return find_element(html, |_, attributes| {
            attribute(attributes, name.trim()) == Some(value)
        });
    }
    if let Some(class) = selector.strip_prefix('.') {
        return find_element(html, |_, attributes| has_class(attributes, class));
    }
    if let Some(id) = selector.strip_prefix('#') {
        return find_element(html, |_, attributes| {
            attribute(attributes, "id") == Some(id)
        });
    }
    if let Some((tag, id)) = selector.split_once('#') {
        return find_element(html, |candidate, attributes| {
            candidate.eq_ignore_ascii_case(tag) && attribute(attributes, "id") == Some(id)
        });
    }
    if let Some((tag, class)) = selector.split_once('.') {
        return find_element(html, |candidate, attributes| {
            candidate.eq_ignore_ascii_case(tag) && has_class(attributes, class)
        });
    }
    find_element(html, |candidate, _| {
        candidate.eq_ignore_ascii_case(selector)
    })
}

/// Locate the content subtree (`select_one` or the upstream auto-detection).
fn select_content(html: &str, selector: Option<&str>) -> Result<Option<String>, String> {
    if let Some(selector) = selector {
        return select_one(html, selector)
            .map(Some)
            .ok_or_else(|| selector.to_string());
    }
    if let Some(inner) = find_element(html, |tag, _| tag == "main") {
        return Ok(Some(inner));
    }
    if let Some(inner) = find_element(html, |_, attributes| {
        attribute(attributes, "role") == Some("main")
    }) {
        return Ok(Some(inner));
    }
    if let Some(inner) = find_element(html, |tag, _| tag == "article") {
        return Ok(Some(inner));
    }
    const CLASSES: [&str; 4] = ["content", "post", "entry", "article-body"];
    if let Some(inner) = find_element(html, |_, attributes| {
        CLASSES.iter().any(|class| has_class(attributes, class))
    }) {
        return Ok(Some(inner));
    }
    Ok(find_element(html, |tag, _| tag == "body"))
}

// ---------------------------------------------------------------------------
// Links and URL joining
// ---------------------------------------------------------------------------

fn has_scheme(value: &str) -> bool {
    let Some((scheme, _)) = value.split_once(':') else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
}

fn normalize_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let trailing = path.ends_with('/') && !segments.is_empty();
    let mut normalized = format!("/{}", segments.join("/"));
    if trailing {
        normalized.push('/');
    }
    normalized
}

/// `urllib.parse.urljoin` for the forms produced by page anchors.
fn join_url(base: &str, href: &str) -> String {
    if href.is_empty() {
        return base.to_string();
    }
    if has_scheme(href) {
        return href.to_string();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    if let Some(protocol_relative) = href.strip_prefix("//") {
        return format!("{scheme}://{protocol_relative}");
    }
    let base_no_fragment = base.split('#').next().unwrap_or(base);
    if href.starts_with('#') {
        return format!("{base_no_fragment}{href}");
    }
    if href.starts_with('/') {
        return format!("{scheme}://{authority}{href}");
    }
    let base_path = tail.split(['?', '#']).next().unwrap_or("");
    if href.starts_with('?') {
        return format!("{scheme}://{authority}{base_path}{href}");
    }
    let base_directory = match base_path.rfind('/') {
        Some(index) => &base_path[..=index],
        None => "/",
    };
    let resolved = normalize_path(&format!("{base_directory}{href}"));
    format!("{scheme}://{authority}{resolved}")
}

fn collect_links(content: &str, base_url: &str) -> Vec<Value> {
    let regex = Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a>").expect("constant anchor regex");
    let mut links = Vec::new();
    let mut anchors = 0usize;
    for captures in regex.captures_iter(content) {
        let attributes = parse_attributes(captures.get(1).map_or("", |matched| matched.as_str()));
        let Some(href) = attribute(&attributes, "href") else {
            continue;
        };
        // Parity: upstream slices `find_all("a", href=True)` to the first 50
        // anchors, then drops entries without text.
        if anchors >= MAX_LINKS {
            break;
        }
        anchors += 1;
        let text = text_content(captures.get(2).map_or("", |matched| matched.as_str()));
        let joined = join_url(base_url, href);
        if !text.is_empty() && !joined.is_empty() {
            links.push(json!({"text": text, "href": joined}));
        }
    }
    links
}

fn rewrite_anchors(content: &str, base_url: &str) -> String {
    let regex = Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a>").expect("constant anchor regex");
    regex
        .replace_all(content, |captures: &regex::Captures| {
            let attributes =
                parse_attributes(captures.get(1).map_or("", |matched| matched.as_str()));
            if let Some(href) = attribute(&attributes, "href") {
                let text = text_content(captures.get(2).map_or("", |matched| matched.as_str()));
                if !text.is_empty() {
                    return format!("[{}]({})", text, join_url(base_url, href));
                }
            }
            captures
                .get(0)
                .map(|matched| matched.as_str().to_string())
                .unwrap_or_default()
        })
        .into_owned()
}

/// Convert one content subtree to the upstream normalised text.
fn html_to_text(content: &str) -> String {
    let mut text = content.to_string();
    text = Regex::new(r"(?is)<br\s*/?>")
        .expect("constant br regex")
        .replace_all(&text, "\n")
        .into_owned();
    for tag in [
        "p",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "li",
        "tr",
        "div",
        "section",
        "article",
        "blockquote",
    ] {
        if let Ok(open) = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>")) {
            text = open.replace_all(&text, "\n").into_owned();
        }
        if let Ok(close) = Regex::new(&format!(r"(?is)</{tag}\s*>")) {
            text = close.replace_all(&text, "\n").into_owned();
        }
    }
    text = Regex::new(r"(?is)<[^>]*>")
        .expect("constant tag regex")
        .replace_all(&text, " ")
        .into_owned();
    text = decode_entities(&text);

    let spaces = Regex::new(r"[ \t]+").expect("constant whitespace regex");
    let mut cleaned: Vec<String> = Vec::new();
    let mut blank = true;
    for line in text.split('\n') {
        let collapsed = spaces.replace_all(line, " ");
        let line = collapsed.trim();
        if !line.is_empty() {
            cleaned.push(line.to_string());
            blank = false;
        } else if !blank {
            cleaned.push(String::new());
            blank = true;
        }
    }
    cleaned.join("\n").trim().to_string()
}

// ---------------------------------------------------------------------------
// URL, SSRF and robots.txt
// ---------------------------------------------------------------------------

struct UrlParts {
    scheme: String,
    authority: String,
    host: String,
    path: String,
    query: String,
}

fn parse_url(url: &str) -> Option<UrlParts> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(inner) = host_port.strip_prefix('[') {
        inner
            .split_once(']')
            .map_or("", |(address, _)| address)
            .to_string()
    } else {
        host_port.split(':').next().unwrap_or("").to_string()
    };
    let (path_part, query) = match tail.split_once('?') {
        Some((path, query)) => (path, query),
        None => (tail, ""),
    };
    let path_part = path_part.split('#').next().unwrap_or("");
    let path = if path_part.is_empty() {
        "/".to_string()
    } else {
        path_part.to_string()
    };
    Some(UrlParts {
        scheme: scheme.to_ascii_lowercase(),
        authority: authority.to_string(),
        host: host.to_ascii_lowercase(),
        path,
        query: query.to_string(),
    })
}

fn is_v4_internal(address: Ipv4Addr) -> bool {
    let octets = address.octets();
    address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_documentation()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0 && (octets[2] == 0 || octets[2] == 2))
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || octets[0] >= 240
}

fn is_v6_internal(address: Ipv6Addr) -> bool {
    if address.is_loopback() || address.is_unspecified() || address.is_multicast() {
        return true;
    }
    let segments = address.segments();
    (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
}

fn is_internal(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_v4_internal(address),
        IpAddr::V6(address) => address
            .to_ipv4_mapped()
            .map_or_else(|| is_v6_internal(address), is_v4_internal),
    }
}

/// `_check_url_target` without the DNS lookup (see the module note).
fn ssrf_block(url: &str) -> Option<String> {
    let Some(parts) = parse_url(url) else {
        return Some("Invalid URL: missing hostname".to_string());
    };
    if parts.host.is_empty() {
        return Some("Invalid URL: missing hostname".to_string());
    }
    if let Ok(address) = parts.host.parse::<IpAddr>() {
        if is_internal(address) {
            return Some(format!(
                "Blocked: direct request to internal address ({})",
                parts.host
            ));
        }
        return None;
    }
    if parts.host == "localhost"
        || parts.host.ends_with(".localhost")
        || parts.host.ends_with(".local")
        || parts.host.ends_with(".internal")
    {
        return Some(format!(
            "Blocked: {} resolves to internal address",
            parts.host
        ));
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = String::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            && let Some(character) = char::from_u32(((high << 4) | low) as u32)
        {
            output.push(character);
            index += 3;
            continue;
        }
        let Some(character) = input.get(index..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        output.push(character);
        index += character.len_utf8();
    }
    output
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

struct RobotsGroup {
    agents: Vec<String>,
    rules: Vec<(bool, String)>,
}

fn robots_allowance(group: &RobotsGroup, filename: &str) -> bool {
    for (allowance, path) in &group.rules {
        if path == "*" || filename.starts_with(path) {
            return *allowance;
        }
    }
    true
}

/// `urllib.robotparser.RobotFileParser` prefix-rule semantics.
fn robots_allows(text: &str, user_agent: &str, filename: &str) -> bool {
    let agent = user_agent
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut groups: Vec<RobotsGroup> = Vec::new();
    let mut state = 0u8;
    let mut current: Option<RobotsGroup> = None;
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            if state == 1 {
                current = Some(RobotsGroup {
                    agents: Vec::new(),
                    rules: Vec::new(),
                });
                state = 0;
            } else if state == 2 {
                if let Some(group) = current.take() {
                    groups.push(group);
                }
                state = 0;
            }
        }
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((directive, value)) = line.split_once(':') else {
            continue;
        };
        let directive = directive.trim().to_ascii_lowercase();
        let value = percent_decode(value.trim());
        match directive.as_str() {
            "user-agent" => {
                if state == 2
                    && let Some(group) = current.take()
                {
                    groups.push(group);
                }
                let group = current.get_or_insert_with(|| RobotsGroup {
                    agents: Vec::new(),
                    rules: Vec::new(),
                });
                group.agents.push(value);
                state = 1;
            }
            "disallow" | "allow" => {
                if state != 0 {
                    let allow = directive == "allow";
                    // An empty `Disallow:` means allow all.
                    let allowance = allow || value.is_empty();
                    if let Some(group) = current.as_mut() {
                        group.rules.push((allowance, value));
                    }
                }
                state = 2;
            }
            _ => {
                if state != 0 {
                    state = 2;
                }
            }
        }
    }
    if state == 2
        && let Some(group) = current.take()
    {
        groups.push(group);
    }

    // Parity: CPython `RobotFileParser.can_fetch` tries specific user-agent
    // entries in file order first; a `*` group is only the default entry, used
    // when no specific entry applies.
    let mut default_entry: Option<&RobotsGroup> = None;
    for group in &groups {
        let applies = group.agents.iter().any(|group_agent| {
            group_agent == "*" || agent.contains(&group_agent.to_ascii_lowercase())
        });
        if !applies {
            continue;
        }
        if group.agents.iter().any(|group_agent| group_agent == "*") {
            if default_entry.is_none() {
                default_entry = Some(group);
            }
        } else {
            return robots_allowance(group, filename);
        }
    }
    default_entry.is_none_or(|group| robots_allowance(group, filename))
}

async fn robots_block(ctx: &ToolContext, url: &str) -> Option<Value> {
    let parts = parse_url(url)?;
    let robots_url = format!("{}://{}/robots.txt", parts.scheme, parts.authority);
    let response = ctx
        .http
        .get_with_redirects(
            &robots_url,
            &[],
            &[("User-Agent", BROWSER_USER_AGENT.to_string())],
            ROBOTS_TIMEOUT,
            true,
        )
        .await
        .ok()?;
    if response.status >= 400 {
        return None;
    }
    let mut filename = parts.path;
    if !parts.query.is_empty() {
        filename.push('?');
        filename.push_str(&parts.query);
    }
    if robots_allows(&response.body, BROWSER_USER_AGENT, &filename) {
        None
    } else {
        Some(json!({
            "error": format!("Blocked by robots.txt: {url}"),
            "url": url,
            "skipped": true,
            "hint": "Pass respect_robots_txt=False if you have authorization to scrape this site.",
        }))
    }
}

// ---------------------------------------------------------------------------
// Artifact file
// ---------------------------------------------------------------------------

fn artifact_dir() -> PathBuf {
    if let Some(storage) = std::env::var_os("HIVE_STORAGE_PATH") {
        return PathBuf::from(storage).join("data");
    }
    let base = std::env::var_os("HIVE_HOME").map_or_else(
        || crate::security::home_dir().join(".hive"),
        |home| PathBuf::from(crate::security::expand_user(&home.to_string_lossy())),
    );
    base.join("tool-artifacts")
}

/// `_write_scrape_artifact`: `web_scrape_<unix_ms>_<safe_host>.txt`.
fn write_artifact(host: &str, raw_text: &str) -> Result<String, String> {
    let directory = artifact_dir();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let safe_host: String = host
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    let path = directory.join(format!("web_scrape_{timestamp}_{safe_host}.txt"));
    std::fs::write(&path, raw_text).map_err(|error| error.to_string())?;
    Ok(path
        .canonicalize()
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned())
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "web_scrape",
        "Scrape and extract text content from a webpage.",
        vec![
            ParamDef::required("url", "string"),
            ParamDef::optional("selector", "string", json!(null)),
            ParamDef::optional("include_links", "boolean", json!(false)),
            ParamDef::optional("respect_robots_txt", "boolean", json!(false)),
        ],
    )
}

fn handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { scrape(&args, &ctx).await })
}

/// Implementation behind the handler (public for the parity tests).
pub async fn scrape(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(raw_url) = required_str(args, "url") else {
        return error_object("url is required");
    };
    let selector = option_string(args, "selector").filter(|value| !value.is_empty());
    let include_links = optional_bool(args, "include_links", false);
    let respect_robots_txt = optional_bool(args, "respect_robots_txt", false);

    let url = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        raw_url
    } else {
        format!("https://{raw_url}")
    };

    if let Some(reason) = ssrf_block(&url) {
        return json!({
            "error": reason,
            "blocked_by_ssrf_protection": true,
            "url": url,
        });
    }

    if respect_robots_txt && let Some(blocked) = robots_block(ctx, &url).await {
        return blocked;
    }

    let response = match ctx
        .http
        .get_with_redirects(
            &url,
            &[],
            &[("User-Agent", BROWSER_USER_AGENT.to_string())],
            TIMEOUT,
            true,
        )
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => return error_object("Request timed out"),
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return error_object(format!("Browser error: {message}"));
        }
    };

    if response.status != 200 {
        let hint = if matches!(response.status, 401 | 403 | 429) {
            "Site likely requires auth, blocks bots, or is rate-limiting."
        } else {
            "Resource may not exist or server may be down."
        };
        return json!({
            "error": format!("HTTP {}: Failed to fetch URL", response.status),
            "url": url,
            "status": response.status,
            "hint": hint,
        });
    }

    let content_type = header(&response.headers, "content-type")
        .unwrap_or("")
        .to_lowercase();
    if !content_type.contains("text/html") && !content_type.contains("application/xhtml+xml") {
        return json!({
            "error": format!("Skipping non-HTML content (Content-Type: {content_type})"),
            "url": url,
            "skipped": true,
        });
    }

    let base_url = response.url;
    let json_ld = extract_json_ld(&response.body);
    let open_graph = extract_open_graph(&response.body);
    let body = remove_noise(&response.body);

    let title = extract_title(&body);
    let description = meta_description(&body)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            open_graph
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        });
    let headings = extract_headings(&body);

    let article_count = count_opening_tags(&body, "article");
    let page_type = if article_count >= 3 {
        "listing"
    } else if article_count == 1 || count_opening_tags(&body, "main") > 0 {
        "article"
    } else {
        "page"
    };

    let mut content = match select_content(&body, selector.as_deref()) {
        Ok(content) => content,
        Err(selector) => {
            return json!({
                "error": format!("No elements found matching selector: {selector}"),
                "url": url,
                "hint": "Try a broader selector or omit selector to use auto-detection.",
            });
        }
    };

    let mut links = Vec::new();
    if let Some(fragment) = content.as_mut()
        && include_links
    {
        links = collect_links(fragment, &base_url);
        *fragment = rewrite_anchors(fragment, &base_url);
    }
    let text = content.as_deref().map(html_to_text).unwrap_or_default();
    let total_length = text.chars().count();

    let saved_to = if total_length > 0 {
        let host = parse_url(&base_url)
            .map(|parts| parts.host)
            .filter(|host| !host.is_empty())
            .or_else(|| {
                parse_url(&url)
                    .map(|parts| parts.host)
                    .filter(|host| !host.is_empty())
            })
            .unwrap_or_else(|| "unknown".to_string());
        match write_artifact(&host, &text) {
            Ok(path) => json!(path),
            Err(message) => {
                return json!({
                    "error": format!("Failed to write scrape artifact: {message}"),
                    "url": url,
                });
            }
        }
    } else {
        Value::Null
    };

    let mut structured_data = Map::new();
    if !json_ld.is_empty() {
        structured_data.insert("json_ld".into(), Value::Array(json_ld));
    }
    if !open_graph.is_empty() {
        structured_data.insert("open_graph".into(), Value::Object(open_graph));
    }

    let mut result = Map::new();
    result.insert("url".into(), json!(url));
    result.insert("final_url".into(), json!(base_url));
    result.insert("title".into(), json!(title));
    result.insert("description".into(), json!(description));
    result.insert("page_type".into(), json!(page_type));
    result.insert("total_length".into(), json!(total_length));
    result.insert("saved_to".into(), saved_to);
    result.insert("headings".into(), Value::Array(headings));
    if !structured_data.is_empty() {
        result.insert("structured_data".into(), Value::Object(structured_data));
    }
    if include_links {
        result.insert("links".into(), Value::Array(links));
    }
    Value::Object(result)
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}

#[cfg(test)]
mod tests {
    use super::robots_allows;

    #[test]
    fn robots_specific_agent_wins_over_the_default_group() {
        // CPython: specific entries first; `*` is only the default entry.
        let text = "User-agent: *\nDisallow: /private\n\nUser-agent: HiveScaper\nAllow: /private\n";
        assert!(robots_allows(text, "HiveScaper/1.0", "/private/x"));
        let text = "User-agent: HiveScaper\nDisallow: /private\n\nUser-agent: *\nAllow: /private\n";
        assert!(!robots_allows(text, "HiveScaper/1.0", "/private/x"));
        // No specific entry: the default group applies.
        assert!(!robots_allows(
            "User-agent: *\nDisallow: /private\n",
            "HiveScaper/1.0",
            "/private/x"
        ));
        // No matching rule: allowed.
        assert!(robots_allows(
            "User-agent: HiveScaper\nAllow: /public\n",
            "HiveScaper/1.0",
            "/private/x"
        ));
    }
}
