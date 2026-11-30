//! Port scanner (TCP connect probes).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/port_scanner/port_scanner.py` (`port_scan`).
//!
//! Parity: hostname normalisation, `top20`/`top100`/comma lists, 20-way
//! concurrency, per-port timeout (capped at 10 s), 256-byte/2 s banner grab,
//! risky-port findings and `grade_input`. Probes are injected through
//! [`PortProbe`] so tests never touch the network (R-020).

use std::time::Duration;

use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_str, required_str,
};
use crate::tools::ToolFuture;

/// Upstream module name.
pub mod module_name {
    /// Module name.
    pub const NAME: &str = "port_scanner";
}

const PORT_SERVICE_MAP: &[(i64, &str)] = &[
    (21, "FTP"),
    (22, "SSH"),
    (23, "Telnet"),
    (25, "SMTP"),
    (53, "DNS"),
    (80, "HTTP"),
    (110, "POP3"),
    (143, "IMAP"),
    (443, "HTTPS"),
    (445, "SMB"),
    (993, "IMAPS"),
    (995, "POP3S"),
    (1433, "MSSQL"),
    (3306, "MySQL"),
    (3389, "RDP"),
    (5432, "PostgreSQL"),
    (5900, "VNC"),
    (6379, "Redis"),
    (8080, "HTTP-Alt"),
    (8443, "HTTPS-Alt"),
];

const TOP20_PORTS: &[i64] = &[
    21, 22, 23, 25, 53, 80, 110, 143, 443, 445, 993, 995, 1433, 3306, 3389, 5432, 5900, 6379, 8080,
    8443,
];

const TOP100_PORTS: &[i64] = &[
    8, 20, 21, 22, 23, 25, 53, 69, 80, 110, 111, 119, 123, 135, 137, 138, 139, 143, 161, 162, 179,
    389, 443, 445, 465, 514, 515, 520, 587, 631, 636, 873, 902, 989, 990, 993, 995, 1080, 1194,
    1433, 1443, 1521, 1723, 2049, 2082, 2083, 2086, 2087, 2096, 2181, 2222, 3000, 3128, 3306, 3389,
    4443, 5000, 5001, 5060, 5222, 5432, 5601, 5900, 5984, 6379, 6443, 6660, 6661, 6662, 6663, 6664,
    6665, 6666, 6667, 7001, 7002, 7443, 8000, 8008, 8080, 8081, 8082, 8083, 8088, 8443, 8888, 9000,
    9090, 9200, 9300, 9443, 10000, 11211, 27017, 27018,
];

const DATABASE_PORTS: &[i64] = &[
    1433, 3306, 5432, 6379, 27017, 27018, 9200, 9300, 5984, 11211,
];
const ADMIN_PORTS: &[i64] = &[3389, 5900, 2082, 2083, 2086, 2087, 10000];
const LEGACY_PORTS: &[i64] = &[21, 23, 110, 143, 445];

const DB_REMEDIATION: &str =
    "Restrict database ports to localhost or VPN only. Use firewall rules to block public access.";
const ADMIN_REMEDIATION: &str = "Restrict remote admin ports to VPN or trusted IP ranges. Never expose RDP/VNC directly to the internet.";
const LEGACY_REMEDIATION: &str = "Replace legacy protocols with secure alternatives. Use SFTP instead of FTP, SSH instead of Telnet, IMAPS/POP3S instead of IMAP/POP3.";

/// One port probe result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortCheck {
    /// Whether the connection was accepted.
    pub open: bool,
    /// Captured service banner (empty when none).
    pub banner: String,
}

/// Injectable TCP probe (production: [`TcpPortProbe`]; tests: a mock).
#[async_trait]
pub trait PortProbe: Send + Sync {
    /// Resolve `hostname` to an IPv4 address (`gethostbyname` semantics).
    async fn resolve(&self, hostname: &str) -> Option<String>;
    /// Try to connect to `ip:port`, capturing a banner.
    async fn check(&self, ip: &str, port: u16, timeout: Duration) -> PortCheck;
}

/// Production probe backed by `tokio::net`.
pub struct TcpPortProbe;

#[async_trait]
impl PortProbe for TcpPortProbe {
    async fn resolve(&self, hostname: &str) -> Option<String> {
        let mut addrs = tokio::net::lookup_host((hostname, 0)).await.ok()?;
        addrs.find_map(|addr| match addr {
            std::net::SocketAddr::V4(addr) => Some(addr.ip().to_string()),
            std::net::SocketAddr::V6(_) => None,
        })
    }

    async fn check(&self, ip: &str, port: u16, timeout: Duration) -> PortCheck {
        let Ok(Ok(mut stream)) =
            tokio::time::timeout(timeout, tokio::net::TcpStream::connect((ip, port))).await
        else {
            return PortCheck {
                open: false,
                banner: String::new(),
            };
        };
        let mut buffer = [0_u8; 256];
        let banner =
            match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await {
                Ok(Ok(read)) => String::from_utf8_lossy(&buffer[..read]).trim().to_string(),
                _ => String::new(),
            };
        PortCheck { open: true, banner }
    }
}

fn service_for(port: i64) -> &'static str {
    PORT_SERVICE_MAP
        .iter()
        .find(|(known, _)| *known == port)
        .map_or("unknown", |(_, service)| *service)
}

/// Upstream normalisation: strip scheme, path and embedded port.
pub fn normalize_hostname(hostname: &str) -> String {
    let hostname = hostname.replace("https://", "").replace("http://", "");
    let hostname = hostname.trim_matches('/');
    let hostname = hostname.split('/').next().unwrap_or("");
    hostname.split(':').next().unwrap_or("").to_string()
}

/// Parse the `ports` argument; `None` when the list is invalid.
pub fn parse_ports(ports: &str) -> Option<Vec<i64>> {
    if ports == "top20" {
        return Some(TOP20_PORTS.to_vec());
    }
    if ports == "top100" {
        return Some(TOP100_PORTS.to_vec());
    }
    let mut parsed = std::collections::BTreeSet::new();
    for part in ports.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        parsed.insert(part.parse::<i64>().ok()?);
    }
    // Python: `sorted({int(p.strip()) for p in ports.split(",") if p.strip()})`.
    Some(parsed.into_iter().collect())
}

fn definition() -> ToolDef {
    ToolDef::new(
        module_name::NAME,
        "port_scan",
        "Scan a host for open ports using TCP connect probes.",
        vec![
            ParamDef::required("hostname", "string"),
            ParamDef::optional("ports", "string", json!("top20")),
            ParamDef::optional("timeout", "number", json!(3.0)),
        ],
    )
}

fn handler(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move {
        let probe = TcpPortProbe;
        scan_with(&probe, &args).await
    })
}

/// Float argument with a default.
fn float_arg(args: &Map<String, Value>, name: &str, default: f64) -> f64 {
    match args.get(name) {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(default),
        Some(Value::String(text)) => text.parse().unwrap_or(default),
        _ => default,
    }
}

/// Implementation behind the handler; `probe` is injected for tests.
pub async fn scan_with(probe: &dyn PortProbe, args: &Map<String, Value>) -> Value {
    let Ok(raw_hostname) = required_str(args, "hostname") else {
        return error_object("hostname is required");
    };
    let hostname = normalize_hostname(&raw_hostname);
    let timeout = float_arg(args, "timeout", 3.0).min(10.0);
    let ports = optional_str(args, "ports", "top20");
    let Some(port_list) = parse_ports(&ports) else {
        return error_object(format!(
            "Invalid port list: {ports}. Use 'top20', 'top100', or '80,443'"
        ));
    };
    let Some(ip) = probe.resolve(&hostname).await else {
        return error_object(format!("Could not resolve hostname: {hostname}"));
    };

    let timeout = Duration::from_secs_f64(timeout.max(0.0));
    // Parity: `asyncio.Semaphore(20)` — at most 20 probes in flight.
    let probes = port_list
        .iter()
        .copied()
        .map(|port| {
            let ip = ip.clone();
            async move {
                let check = match u16::try_from(port) {
                    Ok(port) => probe.check(&ip, port, timeout).await,
                    // Out-of-range ports cannot be dialed (upstream raises
                    // OverflowError before connecting).
                    Err(_) => PortCheck {
                        open: false,
                        banner: String::new(),
                    },
                };
                (port, check)
            }
        })
        .collect::<Vec<_>>();
    let results: Vec<(i64, PortCheck)> = stream::iter(probes).buffer_unordered(20).collect().await;

    let mut open_ports = Vec::new();
    let mut closed_ports = Vec::new();
    for (port, check) in results {
        if !check.open {
            closed_ports.push(port);
            continue;
        }
        let service = service_for(port);
        let mut entry = Map::new();
        entry.insert("port".into(), json!(port));
        entry.insert("service".into(), json!(service));
        entry.insert("banner".into(), json!(check.banner));
        if DATABASE_PORTS.contains(&port) {
            entry.insert("severity".into(), json!("high"));
            entry.insert(
                "finding".into(),
                json!(format!("{service} port ({port}) exposed to internet")),
            );
            entry.insert("remediation".into(), json!(DB_REMEDIATION));
        } else if ADMIN_PORTS.contains(&port) {
            entry.insert("severity".into(), json!("high"));
            entry.insert(
                "finding".into(),
                json!(format!("{service} admin port ({port}) exposed to internet")),
            );
            entry.insert("remediation".into(), json!(ADMIN_REMEDIATION));
        } else if LEGACY_PORTS.contains(&port) {
            entry.insert("severity".into(), json!("medium"));
            entry.insert(
                "finding".into(),
                json!(format!("Legacy protocol {service} ({port}) still active")),
            );
            entry.insert("remediation".into(), json!(LEGACY_REMEDIATION));
        }
        open_ports.push(Value::Object(entry));
    }
    open_ports.sort_by_key(|entry| entry["port"].as_i64().unwrap_or_default());
    closed_ports.sort_unstable();

    let open_numbers: std::collections::BTreeSet<i64> = open_ports
        .iter()
        .filter_map(|entry| entry["port"].as_i64())
        .collect();
    let no_database = !open_numbers
        .iter()
        .any(|port| DATABASE_PORTS.contains(port));
    let no_admin = !open_numbers.iter().any(|port| ADMIN_PORTS.contains(port));
    let no_legacy = !open_numbers.iter().any(|port| LEGACY_PORTS.contains(port));
    let only_web = open_numbers
        .iter()
        .all(|port| matches!(port, 80 | 443 | 8080 | 8443));

    json!({
        "hostname": hostname,
        "ip": ip,
        "ports_scanned": port_list.len(),
        "open_ports": open_ports,
        "closed_ports": closed_ports,
        "grade_input": {
            "no_database_ports_exposed": no_database,
            "no_admin_ports_exposed": no_admin,
            "no_legacy_ports_exposed": no_legacy,
            "only_web_ports": only_web,
        },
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
        assert_eq!(normalize_hostname("https://example.com/x"), "example.com");
        assert_eq!(normalize_hostname("example.com:8443"), "example.com");
    }

    #[test]
    fn parses_port_lists() {
        assert_eq!(parse_ports("top20").map(|ports| ports.len()), Some(20));
        assert_eq!(parse_ports("443,80, 8080"), Some(vec![80, 443, 8080]));
        assert_eq!(parse_ports("80,abc"), None);
    }
}
