//! Behaviour parity for the DNS security scanner (TOOL-03) with a fake probe.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use hive_integrations::tools::dns_security::{self, DKIM_SELECTORS, DnsProbe, NsLookup};

#[derive(Default)]
struct FakeDns {
    txt: BTreeMap<String, Vec<String>>,
    mx: BTreeMap<String, Vec<(u16, String)>>,
    caa: BTreeMap<String, Vec<String>>,
    dnskey: BTreeSet<String>,
    ns: BTreeMap<String, NsLookup>,
    axfr: BTreeMap<String, Option<usize>>,
}

impl FakeDns {
    fn txt(mut self, name: &str, answers: &[&str]) -> Self {
        self.txt.insert(
            name.to_string(),
            answers.iter().map(|a| (*a).to_string()).collect(),
        );
        self
    }

    fn mx(mut self, name: &str, answers: &[(u16, &str)]) -> Self {
        self.mx.insert(
            name.to_string(),
            answers
                .iter()
                .map(|(preference, exchange)| (*preference, (*exchange).to_string()))
                .collect(),
        );
        self
    }

    fn caa(mut self, name: &str, answers: &[&str]) -> Self {
        self.caa.insert(
            name.to_string(),
            answers.iter().map(|a| (*a).to_string()).collect(),
        );
        self
    }

    fn dnskey(mut self, name: &str) -> Self {
        self.dnskey.insert(name.to_string());
        self
    }

    fn ns(mut self, name: &str, answers: &[&str]) -> Self {
        self.ns.insert(
            name.to_string(),
            NsLookup::Answers(answers.iter().map(|a| (*a).to_string()).collect()),
        );
        self
    }

    fn ns_error(mut self, name: &str) -> Self {
        self.ns.insert(name.to_string(), NsLookup::Error);
        self
    }

    fn axfr(mut self, name: &str, record_count: Option<usize>) -> Self {
        self.axfr.insert(name.to_string(), record_count);
        self
    }
}

#[async_trait]
impl DnsProbe for FakeDns {
    async fn txt(&self, name: &str) -> Vec<String> {
        self.txt.get(name).cloned().unwrap_or_default()
    }

    async fn mx(&self, name: &str) -> Vec<(u16, String)> {
        self.mx.get(name).cloned().unwrap_or_default()
    }

    async fn caa(&self, name: &str) -> Vec<String> {
        self.caa.get(name).cloned().unwrap_or_default()
    }

    async fn has_dnskey(&self, name: &str) -> bool {
        self.dnskey.contains(name)
    }

    async fn ns(&self, name: &str) -> NsLookup {
        self.ns
            .get(name)
            .cloned()
            .unwrap_or(NsLookup::Answers(Vec::new()))
    }

    async fn try_zone_transfer(
        &self,
        nameserver: &str,
        _domain: &str,
        _timeout: Duration,
    ) -> Option<usize> {
        self.axfr.get(nameserver).copied().flatten()
    }
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

#[tokio::test]
async fn full_scan_matches_upstream_shape() {
    let probe = FakeDns::default()
        .txt(
            "Example.COM",
            &[
                "\"v=spf1 include:_spf.example.com -all\"",
                "\"unrelated=1\"",
            ],
        )
        .txt(
            "_dmarc.Example.COM",
            &["\"v=DMARC1; p=reject; rua=mailto:dmarc@example.com\""],
        )
        .txt("default._domainkey.Example.COM", &["\"v=DKIM1; k=rsa\""])
        .txt("google._domainkey.Example.COM", &["\"v=DKIM1; k=rsa\""])
        .dnskey("Example.COM")
        .mx(
            "Example.COM",
            &[(10, "mail.example.com."), (20, "backup.example.com.")],
        )
        .caa(
            "Example.COM",
            &[
                "0 issue \"letsencrypt.org\"",
                "0 iodef \"mailto:sec@example.com\"",
            ],
        )
        .ns("Example.COM", &["ns1.example.com.", "ns2.example.com."])
        .axfr("ns1.example.com.", Some(7));

    let value = dns_security::scan_with(
        &probe,
        &args(&[("domain", json!("https://Example.COM:8443/status"))]),
    )
    .await;

    assert_eq!(value["domain"], "Example.COM");
    assert_eq!(
        value["spf"],
        json!({
            "present": true,
            "record": "v=spf1 include:_spf.example.com -all",
            "policy": "hardfail",
            "issues": [],
        })
    );
    assert_eq!(
        value["dmarc"],
        json!({
            "present": true,
            "record": "v=DMARC1; p=reject; rua=mailto:dmarc@example.com",
            "policy": "reject",
            "issues": [],
        })
    );

    let found = value["dkim"]["selectors_found"]
        .as_array()
        .expect("selectors_found");
    assert_eq!(found, &vec![json!("default"), json!("google")]);
    let missing: Vec<&str> = value["dkim"]["selectors_missing"]
        .as_array()
        .expect("selectors_missing")
        .iter()
        .map(|selector| selector.as_str().expect("selector"))
        .collect();
    let expected_missing: Vec<&str> = DKIM_SELECTORS
        .iter()
        .copied()
        .filter(|selector| !matches!(*selector, "default" | "google"))
        .collect();
    assert_eq!(missing, expected_missing);

    assert_eq!(value["dnssec"], json!({"enabled": true, "issues": []}));
    assert_eq!(
        value["mx_records"],
        json!(["10 mail.example.com.", "20 backup.example.com."])
    );
    assert_eq!(
        value["caa_records"],
        json!([
            "0 issue \"letsencrypt.org\"",
            "0 iodef \"mailto:sec@example.com\""
        ])
    );
    assert_eq!(
        value["zone_transfer"],
        json!({
            "vulnerable": true,
            "nameserver": "ns1.example.com.",
            "record_count": 7,
            "severity": "critical",
            "finding": "Zone transfer allowed on ns1.example.com.",
            "remediation": "Disable AXFR for public-facing nameservers. Restrict zone transfers to authorized secondary DNS servers only.",
        })
    );
    assert_eq!(
        value["grade_input"],
        json!({
            "spf_present": true,
            "spf_strict": true,
            "dmarc_present": true,
            "dmarc_enforcing": true,
            "dkim_found": true,
            "dnssec_enabled": true,
            "zone_transfer_blocked": false,
        })
    );
}

#[tokio::test]
async fn spf_policy_variants_match_upstream_issue_texts() {
    let cases = [
        (
            "\"v=spf1 ~all\"",
            "softfail",
            "Uses ~all (softfail) instead of -all (hardfail). Spoofed emails may still be delivered.",
        ),
        ("\"v=spf1 -all\"", "hardfail", ""),
        (
            "\"v=spf1 +all\"",
            "pass_all",
            "Uses +all which allows ANY server to send email for this domain. This effectively disables SPF protection.",
        ),
        (
            "\"v=spf1 ?all\"",
            "neutral",
            "Uses ?all (neutral). SPF results are not used for filtering.",
        ),
        (
            "\"v=spf1 include:example.com\"",
            "unknown",
            "No 'all' mechanism found in SPF record.",
        ),
    ];

    for (record, policy, issue) in cases {
        let probe = FakeDns::default().txt("example.com", &[record]);
        let value =
            dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
        assert_eq!(value["spf"]["present"], true);
        assert_eq!(value["spf"]["policy"], policy);
        let issues = value["spf"]["issues"].as_array().expect("spf issues");
        if issue.is_empty() {
            assert!(issues.is_empty(), "expected no issues for {policy}");
        } else {
            assert_eq!(issues, &vec![json!(issue)]);
        }
        assert_eq!(value["grade_input"]["spf_strict"], policy == "hardfail");
    }

    // The first non-SPF TXT record is skipped, not treated as "no record".
    let probe = FakeDns::default().txt("example.com", &["\"verification=abc\"", "\"v=spf1 -all\""]);
    let value = dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
    assert_eq!(value["spf"]["policy"], "hardfail");
}

#[tokio::test]
async fn dmarc_policy_variants_and_missing_records() {
    let none_issue = "DMARC policy is 'none' — spoofed emails are not blocked. Upgrade to p=quarantine or p=reject.";
    for (record, policy, issue) in [
        (
            "\"v=DMARC1; p=none; rua=mailto:x@example.com\"",
            "none",
            Some(none_issue),
        ),
        ("\"v=DMARC1; p=quarantine\"", "quarantine", None),
        ("\"v=DMARC1; p=reject\"", "reject", None),
        ("\"v=DMARC1\"", "none", Some(none_issue)),
    ] {
        let probe = FakeDns::default().txt("_dmarc.example.com", &[record]);
        let value =
            dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
        assert_eq!(value["dmarc"]["present"], true);
        assert_eq!(value["dmarc"]["policy"], policy);
        let issues = value["dmarc"]["issues"].as_array().expect("dmarc issues");
        match issue {
            Some(issue) => assert_eq!(issues, &vec![json!(issue)]),
            None => assert!(issues.is_empty()),
        }
        assert_eq!(
            value["grade_input"]["dmarc_enforcing"],
            matches!(policy, "quarantine" | "reject")
        );
    }

    let probe = FakeDns::default();
    let value = dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
    assert_eq!(
        value["spf"],
        json!({
            "present": false,
            "record": null,
            "policy": null,
            "issues": ["No SPF record found. Any server can send email as this domain."],
        })
    );
    assert_eq!(
        value["dmarc"],
        json!({
            "present": false,
            "record": null,
            "policy": null,
            "issues": ["No DMARC record found. Email spoofing is not actively monitored or blocked."],
        })
    );
}

#[tokio::test]
async fn zone_transfer_boundaries_and_error_paths() {
    // NS resolution failed: upstream adds an `error` key.
    let probe = FakeDns::default().ns_error("example.com");
    let value = dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
    assert_eq!(
        value["zone_transfer"],
        json!({"vulnerable": false, "error": "Could not resolve NS records"})
    );
    assert_eq!(value["grade_input"]["zone_transfer_blocked"], true);

    // NS resolved but returned nothing: no `error` key.
    let probe = FakeDns::default().ns("example.com", &[]);
    let value = dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
    assert_eq!(value["zone_transfer"], json!({"vulnerable": false}));

    // Parity: `dns.zone.Zone` has no `__len__`, so a zero-node zone is still
    // truthy upstream and the transfer is reported as vulnerable.
    let probe = FakeDns::default()
        .ns("example.com", &["ns1.example.com."])
        .axfr("ns1.example.com.", Some(0));
    let value = dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
    assert_eq!(value["zone_transfer"]["vulnerable"], true);
    assert_eq!(value["zone_transfer"]["record_count"], 0);

    // The first nameserver fails, the second accepts AXFR.
    let probe = FakeDns::default()
        .ns("example.com", &["ns1.example.com.", "ns2.example.com."])
        .axfr("ns1.example.com.", None)
        .axfr("ns2.example.com.", Some(3));
    let value = dns_security::scan_with(&probe, &args(&[("domain", json!("example.com"))])).await;
    assert_eq!(value["zone_transfer"]["nameserver"], "ns2.example.com.");
    assert_eq!(value["zone_transfer"]["record_count"], 3);

    // No DNSSEC and no DKIM produce the upstream issues.
    assert_eq!(
        value["dnssec"],
        json!({
            "enabled": false,
            "issues": ["DNSSEC not enabled. The domain is vulnerable to DNS spoofing and cache poisoning."],
        })
    );
    assert_eq!(value["dkim"]["selectors_found"], json!([]));
    assert_eq!(value["grade_input"]["dkim_found"], false);
    assert_eq!(value["grade_input"]["dnssec_enabled"], false);
    assert_eq!(value["mx_records"], json!([]));
    assert_eq!(value["caa_records"], json!([]));
}

#[tokio::test]
async fn missing_domain_argument_returns_an_error_object() {
    let probe = FakeDns::default();
    let value = dns_security::scan_with(&probe, &args(&[])).await;
    assert_eq!(value, json!({"error": "domain is required"}));
}
