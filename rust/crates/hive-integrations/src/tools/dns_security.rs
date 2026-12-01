//! DNS security scanner (SPF, DMARC, DKIM, DNSSEC, MX, CAA, AXFR).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/dns_security_scanner/dns_security_scanner.py`
//! (`dns_security_scan`). Structural reference (not a runtime dependency):
//! `go_hive/go-hive/internal/tools/integrations/dns_security_scanner`.
//! Contract: `contracts/integration-tools.json` (module `dns_security_scanner`).
//!
//! Parity: Python `str.strip("/")`/`split` normalisation, TXT quote stripping,
//! SPF/DMARC policy classification and issue texts, the eight DKIM selectors,
//! DNSSEC via a DNSKEY query, MX/CAA presentation formats, the AXFR attempt
//! against every NS (5 s each) and `grade_input`. DNS I/O is injected through
//! [`DnsProbe`] so tests never touch the network (R-020); production uses
//! `hickory-resolver` (ADR-021).

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::op::{Message, MessageType, OpCode, Query, ResponseCode};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, required_str};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "dns_security_scanner";

/// Upstream resolver timeout (`resolver.timeout = 10`, `lifetime = 10`).
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Upstream AXFR timeout (`dns.query.xfr(..., timeout=5)`).
pub const AXFR_TIMEOUT: Duration = Duration::from_secs(5);

/// Common DKIM selectors probed by upstream.
pub const DKIM_SELECTORS: &[&str] = &[
    "default",
    "google",
    "selector1",
    "selector2",
    "k1",
    "mail",
    "dkim",
    "s1",
];

/// DNS record lookup result used by the scanner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsLookup {
    /// The query raised a DNS exception (upstream `NoAnswer`/`NXDOMAIN`/
    /// `DNSException`).
    Error,
    /// The query succeeded with zero or more NS names.
    Answers(Vec<String>),
}

/// Injectable DNS probe (production: [`HickoryDnsProbe`]; tests: a fake).
#[async_trait]
pub trait DnsProbe: Send + Sync {
    /// TXT records in dnspython `rdata.to_text()` presentation form.
    async fn txt(&self, name: &str) -> Vec<String>;
    /// MX records as `(preference, exchange)` pairs.
    async fn mx(&self, name: &str) -> Vec<(u16, String)>;
    /// CAA records in dnspython `rdata.to_text()` presentation form.
    async fn caa(&self, name: &str) -> Vec<String>;
    /// Whether a DNSKEY query returns at least one answer.
    async fn has_dnskey(&self, name: &str) -> bool;
    /// NS records, preserving the difference between "query failed" and
    /// "query succeeded but returned nothing" (upstream returns an `error`
    /// only for the former).
    async fn ns(&self, name: &str) -> NsLookup;
    /// Attempt AXFR against `nameserver`; `Some(record_count)` when a
    /// non-empty zone was transferred.
    async fn try_zone_transfer(
        &self,
        nameserver: &str,
        domain: &str,
        timeout: Duration,
    ) -> Option<usize>;
}

/// Production probe backed by `hickory-resolver` (lookups) and a minimal
/// AXFR client built on the re-exported `hickory-proto` codec.
pub struct HickoryDnsProbe {
    resolver: Option<TokioResolver>,
}

impl HickoryDnsProbe {
    /// Build a resolver from the host configuration, with upstream timeouts.
    pub fn new() -> Self {
        Self {
            resolver: system_resolver(),
        }
    }
}

impl Default for HickoryDnsProbe {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(unix, target_os = "windows"))]
fn system_resolver() -> Option<TokioResolver> {
    let mut builder = TokioResolver::builder_tokio().ok()?;
    builder.options_mut().timeout = LOOKUP_TIMEOUT;
    // dnspython's `lifetime = 10` is an overall budget; a single attempt keeps
    // the worst case close to it.
    builder.options_mut().attempts = 1;
    builder.build().ok()
}

#[cfg(not(any(unix, target_os = "windows")))]
fn system_resolver() -> Option<TokioResolver> {
    use hickory_resolver::Resolver;
    use hickory_resolver::config::ResolverConfig;
    use hickory_resolver::net::runtime::TokioRuntimeProvider;

    let mut builder =
        Resolver::builder_with_config(ResolverConfig::default(), TokioRuntimeProvider::default());
    builder.options_mut().timeout = LOOKUP_TIMEOUT;
    builder.options_mut().attempts = 1;
    builder.build().ok()
}

/// Absolute name (dnspython's `resolve()` does not apply search domains).
fn fqdn(name: &str) -> String {
    if name.ends_with('.') {
        name.to_string()
    } else {
        format!("{name}.")
    }
}

/// dnspython `dns.rdata._escapify`: escape quotes/backslashes and render
/// non-printable bytes as `\DDD` (R-015 presentation parity).
fn escapify(bytes: &[u8]) -> String {
    let mut text = String::new();
    for &byte in bytes {
        match byte {
            b'"' | b'\\' => {
                text.push('\\');
                text.push(char::from(byte));
            }
            0x20..=0x7e => text.push(char::from(byte)),
            _ => text.push_str(&format!("\\{byte:03}")),
        }
    }
    text
}

fn txt_text(rdata: &RData) -> Option<String> {
    let RData::TXT(txt) = rdata else {
        return None;
    };
    // dnspython renders each character-string quoted, joined by spaces.
    Some(
        txt.txt_data
            .iter()
            .map(|part| format!("\"{}\"", escapify(part)))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn caa_text(rdata: &RData) -> Option<String> {
    let RData::CAA(caa) = rdata else {
        return None;
    };
    let flags = u8::from(caa.issuer_critical) * 128 + caa.reserved_flags;
    Some(format!(
        "{flags} {} \"{}\"",
        escapify(caa.tag.as_bytes()),
        escapify(&caa.value)
    ))
}

#[async_trait]
impl DnsProbe for HickoryDnsProbe {
    async fn txt(&self, name: &str) -> Vec<String> {
        let Some(resolver) = &self.resolver else {
            return Vec::new();
        };
        match resolver.txt_lookup(fqdn(name)).await {
            Ok(lookup) => lookup
                .answers()
                .iter()
                .filter_map(|record| txt_text(&record.data))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    async fn mx(&self, name: &str) -> Vec<(u16, String)> {
        let Some(resolver) = &self.resolver else {
            return Vec::new();
        };
        match resolver.mx_lookup(fqdn(name)).await {
            Ok(lookup) => lookup
                .answers()
                .iter()
                .filter_map(|record| match &record.data {
                    RData::MX(mx) => Some((mx.preference, mx.exchange.to_string())),
                    _ => None,
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    async fn caa(&self, name: &str) -> Vec<String> {
        let Some(resolver) = &self.resolver else {
            return Vec::new();
        };
        match resolver.lookup(fqdn(name), RecordType::CAA).await {
            Ok(lookup) => lookup
                .answers()
                .iter()
                .filter_map(|record| caa_text(&record.data))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    async fn has_dnskey(&self, name: &str) -> bool {
        let Some(resolver) = &self.resolver else {
            return false;
        };
        resolver
            .lookup(fqdn(name), RecordType::DNSKEY)
            .await
            .is_ok_and(|lookup| lookup.answers().iter().next().is_some())
    }

    async fn ns(&self, name: &str) -> NsLookup {
        let Some(resolver) = &self.resolver else {
            return NsLookup::Error;
        };
        match resolver.ns_lookup(fqdn(name)).await {
            Ok(lookup) => NsLookup::Answers(
                lookup
                    .answers()
                    .iter()
                    .filter_map(|record| match &record.data {
                        RData::NS(ns) => Some(ns.0.to_string()),
                        _ => None,
                    })
                    .collect(),
            ),
            Err(_) => NsLookup::Error,
        }
    }

    async fn try_zone_transfer(
        &self,
        nameserver: &str,
        domain: &str,
        timeout: Duration,
    ) -> Option<usize> {
        axfr(nameserver, domain, timeout).await
    }
}

/// Minimal AXFR client: send one AXFR query over TCP and count the unique
/// owner names in the answer (equivalent to `len(zone.nodes)`).
async fn axfr(nameserver: &str, domain: &str, timeout: Duration) -> Option<usize> {
    let target = nameserver.trim_end_matches('.');
    if target.is_empty() {
        return None;
    }
    let name = Name::from_utf8(fqdn(domain)).ok()?;
    let query = Query::query(name, RecordType::AXFR);
    let mut message = Message::new(0, MessageType::Query, OpCode::Query);
    message.add_query(query);
    let wire = message.to_vec().ok()?;

    let exchange = async {
        let mut stream = TcpStream::connect((target, 53)).await.ok()?;
        let length = u16::try_from(wire.len()).ok()?;
        stream.write_all(&length.to_be_bytes()).await.ok()?;
        stream.write_all(&wire).await.ok()?;

        let mut names: BTreeSet<String> = BTreeSet::new();
        let mut soa_count = 0_usize;
        loop {
            let mut length = [0_u8; 2];
            stream.read_exact(&mut length).await.ok()?;
            let size = usize::from(u16::from_be_bytes(length));
            let mut bytes = vec![0_u8; size];
            stream.read_exact(&mut bytes).await.ok()?;
            let response = Message::from_vec(&bytes).ok()?;
            if response.metadata.response_code != ResponseCode::NoError {
                return None;
            }
            for record in &response.answers {
                if matches!(&record.data, RData::SOA(_)) {
                    soa_count += 1;
                }
                names.insert(record.name.to_ascii());
            }
            if soa_count >= 2 {
                break;
            }
        }
        Some(names.len())
    };

    tokio::time::timeout(timeout, exchange).await.ok().flatten()
}

/// Upstream normalisation: strip scheme, surrounding slashes, path and port.
pub fn normalize_domain(domain: &str) -> String {
    let domain = domain.replace("https://", "").replace("http://", "");
    let domain = domain.trim_matches('/');
    let domain = domain.split('/').next().unwrap_or_default();
    domain.split(':').next().unwrap_or_default().to_string()
}

/// Python `str.strip('"')`: drop every leading/trailing double quote.
fn strip_quotes(text: &str) -> &str {
    text.trim_matches('"')
}

async fn check_spf(resolver: &dyn DnsProbe, domain: &str) -> Value {
    for text in resolver.txt(domain).await {
        let txt = strip_quotes(&text);
        if !txt.starts_with("v=spf1") {
            continue;
        }
        let mut issues = Vec::new();
        let policy = if txt.contains("~all") {
            issues.push(json!(
                "Uses ~all (softfail) instead of -all (hardfail). Spoofed emails may still be delivered."
            ));
            "softfail"
        } else if txt.contains("-all") {
            "hardfail"
        } else if txt.contains("+all") {
            issues.push(json!(
                "Uses +all which allows ANY server to send email for this domain. This effectively disables SPF protection."
            ));
            "pass_all"
        } else if txt.contains("?all") {
            issues.push(json!(
                "Uses ?all (neutral). SPF results are not used for filtering."
            ));
            "neutral"
        } else {
            issues.push(json!("No 'all' mechanism found in SPF record."));
            "unknown"
        };
        return json!({
            "present": true,
            "record": txt,
            "policy": policy,
            "issues": issues,
        });
    }
    json!({
        "present": false,
        "record": Value::Null,
        "policy": Value::Null,
        "issues": ["No SPF record found. Any server can send email as this domain."],
    })
}

async fn check_dmarc(resolver: &dyn DnsProbe, domain: &str) -> Value {
    let name = format!("_dmarc.{domain}");
    for text in resolver.txt(&name).await {
        let txt = strip_quotes(&text);
        if !txt.starts_with("v=DMARC1") {
            continue;
        }
        let mut issues = Vec::new();
        let mut policy = "none";
        for part in txt.split(';') {
            let part = part.trim();
            if let Some(value) = part.strip_prefix("p=") {
                policy = value.trim();
            }
        }
        if policy == "none" {
            issues.push(json!(
                "DMARC policy is 'none' — spoofed emails are not blocked. Upgrade to p=quarantine or p=reject."
            ));
        }
        return json!({
            "present": true,
            "record": txt,
            "policy": policy,
            "issues": issues,
        });
    }
    json!({
        "present": false,
        "record": Value::Null,
        "policy": Value::Null,
        "issues": ["No DMARC record found. Email spoofing is not actively monitored or blocked."],
    })
}

async fn check_dkim(resolver: &dyn DnsProbe, domain: &str) -> Value {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for selector in DKIM_SELECTORS {
        let name = format!("{selector}._domainkey.{domain}");
        if resolver.txt(&name).await.is_empty() {
            missing.push(json!(selector));
        } else {
            found.push(json!(selector));
        }
    }
    json!({
        "selectors_found": found,
        "selectors_missing": missing,
    })
}

async fn check_dnssec(resolver: &dyn DnsProbe, domain: &str) -> Value {
    if resolver.has_dnskey(domain).await {
        return json!({"enabled": true, "issues": []});
    }
    json!({
        "enabled": false,
        "issues": ["DNSSEC not enabled. The domain is vulnerable to DNS spoofing and cache poisoning."],
    })
}

async fn check_mx(resolver: &dyn DnsProbe, domain: &str) -> Value {
    let records: Vec<Value> = resolver
        .mx(domain)
        .await
        .into_iter()
        .map(|(preference, exchange)| json!(format!("{preference} {exchange}")))
        .collect();
    Value::Array(records)
}

async fn check_caa(resolver: &dyn DnsProbe, domain: &str) -> Value {
    let records: Vec<Value> = resolver
        .caa(domain)
        .await
        .into_iter()
        .map(|record| json!(record))
        .collect();
    Value::Array(records)
}

async fn check_zone_transfer(resolver: &dyn DnsProbe, domain: &str) -> Value {
    let nameservers = match resolver.ns(domain).await {
        NsLookup::Error => {
            return json!({"vulnerable": false, "error": "Could not resolve NS records"});
        }
        NsLookup::Answers(nameservers) => nameservers,
    };
    for nameserver in nameservers {
        // Parity: an empty upstream `dns.zone.Zone` is still truthy (no
        // `__len__`), so a successful transfer with zero nodes is vulnerable.
        if let Some(record_count) = resolver
            .try_zone_transfer(&nameserver, domain, AXFR_TIMEOUT)
            .await
        {
            return json!({
                "vulnerable": true,
                "nameserver": nameserver,
                "record_count": record_count,
                "severity": "critical",
                "finding": format!("Zone transfer allowed on {nameserver}"),
                "remediation": "Disable AXFR for public-facing nameservers. Restrict zone transfers to authorized secondary DNS servers only.",
            });
        }
    }
    json!({"vulnerable": false})
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "dns_security_scan",
        "Scan a domain's DNS records for email security and infrastructure hardening.",
        vec![ParamDef::required("domain", "string")],
    )
}

fn handler(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move {
        let probe = HickoryDnsProbe::new();
        scan_with(&probe, &args).await
    })
}

/// Implementation behind the handler; `probe` is injected for tests.
pub async fn scan_with(probe: &dyn DnsProbe, args: &Map<String, Value>) -> Value {
    let Ok(raw_domain) = required_str(args, "domain") else {
        return error_object("domain is required");
    };
    let domain = normalize_domain(&raw_domain);

    let spf = check_spf(probe, &domain).await;
    let dmarc = check_dmarc(probe, &domain).await;
    let dkim = check_dkim(probe, &domain).await;
    let dnssec = check_dnssec(probe, &domain).await;
    let mx = check_mx(probe, &domain).await;
    let caa = check_caa(probe, &domain).await;
    let zone_transfer = check_zone_transfer(probe, &domain).await;

    let grade_input = json!({
        "spf_present": spf["present"],
        "spf_strict": spf.get("policy").and_then(Value::as_str) == Some("hardfail"),
        "dmarc_present": dmarc["present"],
        "dmarc_enforcing": matches!(
            dmarc.get("policy").and_then(Value::as_str),
            Some("quarantine" | "reject")
        ),
        "dkim_found": dkim["selectors_found"]
            .as_array()
            .is_some_and(|selectors| !selectors.is_empty()),
        "dnssec_enabled": dnssec["enabled"],
        "zone_transfer_blocked": !zone_transfer["vulnerable"].as_bool().unwrap_or(false),
    });

    json!({
        "domain": domain,
        "spf": spf,
        "dmarc": dmarc,
        "dkim": dkim,
        "dnssec": dnssec,
        "mx_records": mx,
        "caa_records": caa,
        "zone_transfer": zone_transfer,
        "grade_input": grade_input,
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_scheme_path_and_port() {
        assert_eq!(normalize_domain("https://example.com/x"), "example.com");
        assert_eq!(normalize_domain("http://example.com:8443/"), "example.com");
        assert_eq!(normalize_domain("/example.com/"), "example.com");
    }

    #[test]
    fn strips_every_outer_quote() {
        assert_eq!(strip_quotes("\"v=spf1 -all\""), "v=spf1 -all");
        assert_eq!(strip_quotes("\"chunk1\" \"chunk2\""), "chunk1\" \"chunk2");
    }

    #[test]
    fn escapes_like_dnspython() {
        assert_eq!(escapify(b"a\"b\\c\n"), "a\\\"b\\\\c\\010");
        assert_eq!(escapify(b"v=spf1 -all"), "v=spf1 -all");
    }
}
