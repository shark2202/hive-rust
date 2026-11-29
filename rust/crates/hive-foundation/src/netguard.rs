//! Outbound-request policy (SSRF guard) shared by HTTP tools.
//!
//! Trace: FND-12. Reference: `go_hive/go-hive/internal/netguard` (Go-only
//! dial-time guard); upstream web tools enforce the same deny-list.
//!
//! A caller asks [`Policy::block_reason`] before every request and redirect
//! hop; the reason text is model-facing and must stay stable. DNS is injected
//! through [`Resolver`] so tests never touch the network.

use std::net::{IpAddr, Ipv4Addr};

/// Resolves a hostname to addresses.
pub trait Resolver {
    /// Resolve `host` to its address strings.
    fn resolve(&self, host: &str) -> Result<Vec<String>, String>;
}

/// One immutable outbound policy.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Disable the private/loopback/link-local/CGNAT/ULA deny-list.
    pub allow_private_hosts: bool,
    /// When non-empty, only these hosts are allowed (`example.com`,
    /// `.example.com`, `*.example.com`).
    pub allowed_hosts: Vec<String>,
    /// Always wins over the allow-list and the private-IP rule.
    pub denied_hosts: Vec<String>,
}

impl Policy {
    /// A model-facing refusal, or `""` when allowed.
    pub fn block_reason<R: Resolver>(&self, resolver: &R, raw_url: &str) -> String {
        let (scheme, host) = match parse_url(raw_url) {
            Ok(parts) => parts,
            Err(reason) => return reason,
        };
        if !matches!(scheme.as_str(), "http" | "https") {
            return "Blocked: only http and https are allowed".into();
        }
        if matches_host(&host, &self.denied_hosts) {
            return format!("Blocked: host {host} is denied by policy");
        }
        if !self.allowed_hosts.is_empty() && !matches_host(&host, &self.allowed_hosts) {
            return format!("Blocked: host {host} is not in allowed_hosts");
        }
        if self.allow_private_hosts {
            return String::new();
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            if is_internal_ip(ip) {
                return format!("Blocked: direct request to internal address ({host})");
            }
            return String::new();
        }
        if metadata_host(&host) {
            return format!("Blocked: metadata host {host}");
        }
        let addresses = match resolver.resolve(&host) {
            Ok(addresses) => addresses,
            Err(_) => return format!("DNS resolution failed for host: {host}"),
        };
        if addresses.is_empty() {
            return format!("No DNS records found for host: {host}");
        }
        for address in &addresses {
            let candidate = strip_zone(address);
            match candidate.parse::<IpAddr>() {
                Ok(ip) if !is_internal_ip(ip) => {}
                _ => return format!("Blocked: {host} resolves to internal address"),
            }
        }
        String::new()
    }
}

/// Parse `scheme://host` with userinfo, port and IPv6 brackets.
fn parse_url(raw: &str) -> Result<(String, String), String> {
    let text = raw.trim();
    let Some((scheme, rest)) = text.split_once("://") else {
        return Err("Invalid URL: missing hostname".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        match stripped.split_once(']') {
            Some((inside, _)) => inside,
            None => return Err("Invalid URL: missing hostname".into()),
        }
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let host = canonical_host(host);
    if host.is_empty() {
        return Err("Invalid URL: missing hostname".into());
    }
    Ok((scheme.to_ascii_lowercase(), host))
}

fn canonical_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn strip_zone(address: &str) -> &str {
    address.split('%').next().unwrap_or(address)
}

fn matches_host(host: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|raw| {
        let pattern = canonical_host(raw);
        let pattern = pattern.trim_start_matches('.');
        let pattern = pattern.trim_start_matches("*.");
        if pattern.is_empty() {
            return false;
        }
        host == pattern || host.ends_with(&format!(".{pattern}"))
    })
}

fn metadata_host(host: &str) -> bool {
    if matches!(
        host,
        "metadata" | "metadata.google.internal" | "instance-data" | "kubernetes.default.svc"
    ) {
        return true;
    }
    [".local", ".internal", ".svc.cluster.local"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

/// Whether an address is non-public.
///
/// Covers loopback, RFC 1918, ULA, link-local, CGNAT, multicast, unspecified,
/// documentation/benchmark ranges, IPv4-mapped IPv6 and NAT64 local-use.
pub fn is_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_internal_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_internal_v4(v4);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7
                || (v6.segments()[0] == 0x64
                    && v6.segments()[1] == 0xff9b
                    && v6.segments()[2] == 0x0001) // 64:ff9b:1::/48
        }
    }
}

fn is_internal_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_loopback() || ip.is_private() || ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    if ip.is_link_local() {
        return true;
    }
    // 0.0.0.0/8
    if octets[0] == 0 {
        return true;
    }
    // 100.64.0.0/10
    if octets[0] == 100 && (64..=127).contains(&octets[1]) {
        return true;
    }
    // 192.0.0.0/24, 192.0.2.0/24, 198.18.0.0/15, 198.51.100.0/24,
    // 203.0.113.0/24, 240.0.0.0/4
    match octets {
        [192, 0, 0, _] | [192, 0, 2, _] | [198, 51, 100, _] | [203, 0, 113, _] => true,
        [198, second, _, _] if (18..=19).contains(&second) => true,
        [first, _, _, _] if first >= 240 => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeResolver;

    impl Resolver for FakeResolver {
        fn resolve(&self, host: &str) -> Result<Vec<String>, String> {
            match host {
                "public.example" => Ok(vec!["93.184.216.34".into()]),
                "private.example" => Ok(vec!["10.0.0.5".into()]),
                "mixed.example" => Ok(vec!["93.184.216.34".into(), "192.168.1.9".into()]),
                _ => Ok(vec!["93.184.216.34".into()]),
            }
        }
    }

    fn reason(url: &str) -> String {
        Policy::default().block_reason(&FakeResolver, url)
    }

    #[test]
    fn public_literals_and_dns_are_allowed() {
        assert_eq!(reason("https://93.184.216.34/x"), "");
        assert_eq!(reason("https://public.example/x"), "");
    }

    #[test]
    fn internal_ranges_are_blocked() {
        for url in [
            "http://127.0.0.1/",
            "http://10.1.2.3/",
            "http://100.64.0.1/",
            "http://203.0.113.9/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[64:ff9b:1::1]/",
            "http://169.254.169.254/latest",
        ] {
            let got = reason(url);
            assert!(
                got.to_lowercase().contains("internal address"),
                "{url} -> {got:?}"
            );
        }
    }

    #[test]
    fn private_and_mixed_dns_are_blocked() {
        assert!(reason("https://private.example/").contains("resolves to internal"));
        assert!(reason("https://mixed.example/").contains("resolves to internal"));
    }

    #[test]
    fn metadata_and_internal_suffixes_are_blocked() {
        for url in [
            "http://metadata.google.internal/",
            "http://printer.local/",
            "http://db.internal/",
            "http://svc.svc.cluster.local/",
        ] {
            assert!(reason(url).contains("metadata host"), "{url}");
        }
    }

    #[test]
    fn scheme_and_missing_host_are_blocked() {
        assert!(reason("ftp://public.example/").contains("only http and https"));
        assert!(reason("https:///path").contains("missing hostname"));
        assert!(reason("not a url").contains("missing hostname"));
    }

    #[test]
    fn host_lists_win_in_order() {
        let policy = Policy {
            allowed_hosts: vec!["api.example.com".into(), "*.trusted.test".into()],
            denied_hosts: vec!["evil.example.com".into()],
            ..Policy::default()
        };
        assert_eq!(
            policy.block_reason(&FakeResolver, "https://api.example.com/x"),
            ""
        );
        assert_eq!(
            policy.block_reason(&FakeResolver, "https://a.trusted.test/x"),
            ""
        );
        assert!(
            policy
                .block_reason(&FakeResolver, "https://other.example.com/x")
                .contains("not in allowed_hosts")
        );
        assert!(
            policy
                .block_reason(&FakeResolver, "https://evil.example.com/x")
                .contains("denied by policy")
        );
    }

    #[test]
    fn allow_private_hosts_does_not_override_deny_list() {
        let policy = Policy {
            allow_private_hosts: true,
            denied_hosts: vec!["private.example".into()],
            ..Policy::default()
        };
        assert_eq!(policy.block_reason(&FakeResolver, "http://127.0.0.1/"), "");
        assert!(
            !policy
                .block_reason(&FakeResolver, "http://private.example/")
                .is_empty()
        );
    }

    #[test]
    fn internal_ip_classification() {
        let internal = [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "240.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "64:ff9b:1::1",
        ];
        for raw in internal {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(is_internal_ip(ip), "{raw} should be internal");
        }
        for raw in [
            "93.184.216.34",
            "8.8.8.8",
            "2606:2800:220:1:248:1893:25c8:1946",
        ] {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(!is_internal_ip(ip), "{raw} should be public");
        }
    }
}
