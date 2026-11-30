//! Behaviour parity for the port scanner (TOOL-03) with an injected probe.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use hive_integrations::tools::port_scanner::{self, PortCheck, PortProbe};

struct MockProbe {
    ip: Option<&'static str>,
    open: BTreeMap<u16, &'static str>,
    last_timeout: Mutex<Option<Duration>>,
}

impl MockProbe {
    fn new(ip: Option<&'static str>) -> Self {
        Self {
            ip,
            open: BTreeMap::new(),
            last_timeout: Mutex::new(None),
        }
    }

    fn open(mut self, port: u16, banner: &'static str) -> Self {
        self.open.insert(port, banner);
        self
    }
}

#[async_trait]
impl PortProbe for MockProbe {
    async fn resolve(&self, _hostname: &str) -> Option<String> {
        self.ip.map(str::to_string)
    }

    async fn check(&self, _ip: &str, port: u16, timeout: Duration) -> PortCheck {
        if let Ok(mut guard) = self.last_timeout.lock() {
            *guard = Some(timeout);
        }
        match self.open.get(&port) {
            Some(banner) => PortCheck {
                open: true,
                banner: (*banner).to_string(),
            },
            None => PortCheck {
                open: false,
                banner: String::new(),
            },
        }
    }
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

#[tokio::test]
async fn classifies_open_ports_and_risky_findings() {
    let probe = MockProbe::new(Some("93.184.216.34"))
        .open(21, "")
        .open(80, "HTTP/1.1 200 OK")
        .open(3306, "");
    let value = port_scanner::scan_with(
        &probe,
        &args(&[
            ("hostname", json!("https://Example.com:8443/x")),
            ("ports", json!("80,443,3306,21")),
        ]),
    )
    .await;

    assert_eq!(value["hostname"], "Example.com");
    assert_eq!(value["ip"], "93.184.216.34");
    assert_eq!(value["ports_scanned"], 4);
    assert_eq!(value["closed_ports"], json!([443]));

    let open = value["open_ports"].as_array().expect("open ports");
    assert_eq!(open.len(), 3);
    assert_eq!(open[0]["port"], 21);
    assert_eq!(open[0]["service"], "FTP");
    assert_eq!(open[0]["severity"], "medium");
    assert_eq!(open[0]["finding"], "Legacy protocol FTP (21) still active");
    assert_eq!(open[1]["port"], 80);
    assert_eq!(open[1]["service"], "HTTP");
    assert_eq!(open[1]["banner"], "HTTP/1.1 200 OK");
    assert!(open[1].get("severity").is_none());
    assert_eq!(open[2]["port"], 3306);
    assert_eq!(open[2]["severity"], "high");
    assert_eq!(open[2]["finding"], "MySQL port (3306) exposed to internet");

    assert_eq!(
        value["grade_input"],
        json!({
            "no_database_ports_exposed": false,
            "no_admin_ports_exposed": true,
            "no_legacy_ports_exposed": false,
            "only_web_ports": false,
        })
    );
}

#[tokio::test]
async fn timeout_is_capped_at_ten_seconds() {
    let probe = Arc::new(MockProbe::new(Some("10.0.0.1")));
    let _ = port_scanner::scan_with(
        &*probe,
        &args(&[
            ("hostname", json!("example.com")),
            ("ports", json!("443")),
            ("timeout", json!(99.0)),
        ]),
    )
    .await;
    let captured = probe.last_timeout.lock().expect("timeout lock");
    assert_eq!(*captured, Some(Duration::from_secs(10)));
}

#[tokio::test]
async fn default_top20_and_error_paths() {
    let probe = MockProbe::new(Some("10.0.0.1"));
    let value = port_scanner::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;
    assert_eq!(value["ports_scanned"], 20);
    assert_eq!(value["open_ports"], json!([]));
    assert_eq!(
        value["grade_input"],
        json!({
            "no_database_ports_exposed": true,
            "no_admin_ports_exposed": true,
            "no_legacy_ports_exposed": true,
            "only_web_ports": true,
        })
    );

    let unresolvable = MockProbe::new(None);
    assert_eq!(
        port_scanner::scan_with(&unresolvable, &args(&[("hostname", json!("nope.invalid"))])).await,
        json!({"error": "Could not resolve hostname: nope.invalid"})
    );

    let value = port_scanner::scan_with(
        &probe,
        &args(&[
            ("hostname", json!("example.com")),
            ("ports", json!("80,abc")),
        ]),
    )
    .await;
    assert_eq!(
        value,
        json!({"error": "Invalid port list: 80,abc. Use 'top20', 'top100', or '80,443'"})
    );
}

struct ConcurrencyProbe {
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

#[async_trait]
impl PortProbe for ConcurrencyProbe {
    async fn resolve(&self, _hostname: &str) -> Option<String> {
        Some("10.0.0.1".to_string())
    }

    async fn check(&self, _ip: &str, _port: u16, _timeout: Duration) -> PortCheck {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        PortCheck {
            open: false,
            banner: String::new(),
        }
    }
}

#[tokio::test]
async fn concurrency_is_capped_at_twenty() {
    let probe = ConcurrencyProbe {
        in_flight: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
    };
    let value = port_scanner::scan_with(
        &probe,
        &args(&[
            ("hostname", json!("example.com")),
            ("ports", json!("top100")),
        ]),
    )
    .await;
    assert_eq!(value["ports_scanned"], 95);
    let peak = probe.max_in_flight.load(Ordering::SeqCst);
    assert!(peak <= 20, "peak concurrency {peak} exceeds 20");
    assert!(peak > 1, "expected concurrency, saw {peak}");
}
