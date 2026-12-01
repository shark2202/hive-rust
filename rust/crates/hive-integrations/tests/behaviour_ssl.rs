//! Behaviour parity for the SSL/TLS scanner (TOOL-03) with a fake probe.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use hive_integrations::tools::ssl_tls::{self, TlsCertificate, TlsError, TlsHandshake, TlsProbe};

struct FakeTls {
    result: Result<TlsHandshake, TlsError>,
    calls: Mutex<Vec<(String, u16, Duration)>>,
}

impl FakeTls {
    fn new(result: Result<TlsHandshake, TlsError>) -> Self {
        Self {
            result,
            calls: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl TlsProbe for FakeTls {
    async fn handshake(
        &self,
        hostname: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<TlsHandshake, TlsError> {
        self.calls
            .lock()
            .expect("call log")
            .push((hostname.to_string(), port, timeout));
        self.result.clone()
    }
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn datetime(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value)
        .expect("valid datetime")
        .with_timezone(&Utc)
}

fn certificate() -> TlsCertificate {
    TlsCertificate {
        subject: "commonName=example.com".to_string(),
        issuer: "countryName=US, organizationName=Let's Encrypt, commonName=R3".to_string(),
        not_before: Some(datetime("2025-01-01T00:00:00Z")),
        not_after: Some(datetime("2099-01-01T00:00:00Z")),
        not_before_raw: "Jan  1 00:00:00 2025 GMT".to_string(),
        not_after_raw: "Jan  1 00:00:00 2099 GMT".to_string(),
        san: vec!["example.com".to_string(), "www.example.com".to_string()],
        der: b"hive-test-certificate-der".to_vec(),
    }
}

fn handshake() -> TlsHandshake {
    TlsHandshake {
        tls_version: "TLSv1.3".to_string(),
        cipher_name: "TLS_AES_256_GCM_SHA384".to_string(),
        cipher_bits: 256,
        certificate: certificate(),
        verification_error: None,
    }
}

#[tokio::test]
async fn successful_scan_matches_upstream_shape() {
    let probe = FakeTls::new(Ok(handshake()));
    let value = ssl_tls::scan_with(
        &probe,
        &args(&[("hostname", json!("https://Example.com:8443/path"))]),
    )
    .await;

    assert_eq!(value["hostname"], "Example.com");
    assert_eq!(value["port"], 443);
    assert_eq!(value["tls_version"], "TLSv1.3");
    assert_eq!(value["cipher"], "TLS_AES_256_GCM_SHA384");
    assert_eq!(value["cipher_bits"], 256);
    assert_eq!(
        value["certificate"],
        json!({
            "subject": "commonName=example.com",
            "issuer": "countryName=US, organizationName=Let's Encrypt, commonName=R3",
            "not_before": "2025-01-01T00:00:00+00:00",
            "not_after": "2099-01-01T00:00:00+00:00",
            "days_until_expiry": value["certificate"]["days_until_expiry"],
            "san": ["example.com", "www.example.com"],
            "self_signed": false,
            "sha256_fingerprint": "9572b258b9d676b0d67e520518a26f65984137d3ffe7c0a3100762fc540452f2",
        })
    );
    let expected_days = (datetime("2099-01-01T00:00:00Z") - Utc::now())
        .num_milliseconds()
        .div_euclid(86_400_000);
    assert_eq!(value["certificate"]["days_until_expiry"], expected_days);
    assert_eq!(value["issues"], json!([]));
    assert_eq!(
        value["grade_input"],
        json!({
            "tls_version_ok": true,
            "cert_valid": true,
            "cert_expiring_soon": false,
            "strong_cipher": true,
            "self_signed": false,
        })
    );

    let calls = probe.calls.lock().expect("call log");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "Example.com");
    assert_eq!(calls[0].1, 443);
    assert_eq!(calls[0].2, Duration::from_secs(10));
}

#[tokio::test]
async fn expired_insecure_weak_and_self_signed_findings_are_ordered() {
    let mut handshake = handshake();
    handshake.tls_version = "TLSv1.1".to_string();
    handshake.cipher_name = "RC4-SHA".to_string();
    handshake.cipher_bits = 128;
    handshake.certificate.subject = "commonName=self.example.com".to_string();
    handshake.certificate.issuer = "commonName=self.example.com".to_string();
    handshake.certificate.not_after = Some(datetime("2020-01-01T00:00:00Z"));

    let probe = FakeTls::new(Ok(handshake));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("self.example.com"))])).await;

    let issues = value["issues"].as_array().expect("issues");
    assert_eq!(issues.len(), 4);
    assert_eq!(issues[0]["severity"], "high");
    assert_eq!(issues[0]["finding"], "Insecure TLS version: TLSv1.1");
    assert_eq!(issues[1]["severity"], "high");
    assert_eq!(issues[1]["finding"], "Weak cipher suite: RC4-SHA");
    assert_eq!(issues[2]["severity"], "critical");
    assert_eq!(issues[2]["finding"], "SSL certificate has expired");
    assert_eq!(issues[3]["severity"], "high");
    assert_eq!(issues[3]["finding"], "Self-signed certificate detected");
    assert_eq!(
        issues[3]["remediation"],
        "Replace with a certificate from a trusted CA. Let's Encrypt provides free certificates."
    );
    assert!(
        value["certificate"]["days_until_expiry"]
            .as_i64()
            .expect("days")
            < 0
    );
    assert_eq!(
        value["grade_input"],
        json!({
            "tls_version_ok": false,
            "cert_valid": false,
            "cert_expiring_soon": false,
            "strong_cipher": false,
            "self_signed": true,
        })
    );
}

#[tokio::test]
async fn short_key_and_expiring_soon_boundaries() {
    let mut short = handshake();
    short.cipher_name = "AES128-SHA".to_string();
    short.cipher_bits = 64;
    let probe = FakeTls::new(Ok(short));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;
    assert_eq!(value["issues"].as_array().expect("issues").len(), 1);
    assert_eq!(
        value["issues"][0]["finding"],
        "Cipher key length too short: 64 bits"
    );
    assert_eq!(value["grade_input"]["strong_cipher"], false);
    assert_eq!(value["grade_input"]["cert_valid"], true);

    let now = Utc::now();
    let mut expiring = handshake();
    expiring.certificate.not_before = Some(now - chrono::TimeDelta::days(1));
    expiring.certificate.not_after = Some(now + chrono::TimeDelta::days(10));
    let probe = FakeTls::new(Ok(expiring));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;
    let days = value["certificate"]["days_until_expiry"]
        .as_i64()
        .expect("days");
    assert!((9..=10).contains(&days), "unexpected days: {days}");
    assert_eq!(value["issues"].as_array().expect("issues").len(), 1);
    assert_eq!(value["issues"][0]["severity"], "medium");
    assert_eq!(
        value["issues"][0]["finding"],
        format!("SSL certificate expires in {days} days")
    );
    assert_eq!(value["grade_input"]["cert_expiring_soon"], true);
    assert_eq!(value["grade_input"]["cert_valid"], true);

    // Zero bits are falsy in Python and skip the short-key check.
    let mut unknown = handshake();
    unknown.cipher_name = "UNKNOWN".to_string();
    unknown.cipher_bits = 0;
    let probe = FakeTls::new(Ok(unknown));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;
    assert_eq!(value["issues"], json!([]));
    assert_eq!(value["grade_input"]["strong_cipher"], true);
}

#[tokio::test]
async fn weak_cipher_matching_preserves_the_uppercase_quirk() {
    // Upstream uppercases the cipher before searching a list containing the
    // lowercase entry "anon", so a suite literally named "anon" is not weak.
    let mut handshake = handshake();
    handshake.cipher_name = "anon".to_string();
    handshake.cipher_bits = 128;
    let probe = FakeTls::new(Ok(handshake));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;
    assert_eq!(value["issues"], json!([]));
    assert_eq!(value["grade_input"]["strong_cipher"], true);
}

#[tokio::test]
async fn verification_failure_becomes_a_critical_finding() {
    let mut handshake = handshake();
    handshake.verification_error = Some(
        "[SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: unable to get local issuer certificate".to_string(),
    );
    let probe = FakeTls::new(Ok(handshake));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;

    let issues = value["issues"].as_array().expect("issues");
    // Parity: upstream reports the verification failure and, because the
    // CERT_NONE retry yields an empty DN, the self-signed finding as well.
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0]["severity"], "critical");
    assert_eq!(
        issues[0]["finding"],
        "SSL certificate verification failed: [SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: unable to get local issuer certificate"
    );
    assert_eq!(
        issues[0]["remediation"],
        "Obtain a valid certificate from a trusted CA. Let's Encrypt provides free certificates."
    );
    assert_eq!(issues[1]["severity"], "high");
    assert_eq!(issues[1]["finding"], "Self-signed certificate detected");

    let certificate = &value["certificate"];
    assert_eq!(certificate["subject"], "");
    assert_eq!(certificate["issuer"], "");
    assert_eq!(certificate["not_before"], "");
    assert_eq!(certificate["not_after"], "");
    assert_eq!(certificate["days_until_expiry"], Value::Null);
    assert_eq!(certificate["san"], json!([]));
    assert_eq!(certificate["self_signed"], true);
    // The DER bytes are still available, so the fingerprint is present.
    assert!(
        certificate["sha256_fingerprint"]
            .as_str()
            .is_some_and(|fingerprint| !fingerprint.is_empty())
    );
    assert_eq!(value["grade_input"]["cert_valid"], false);
    assert_eq!(value["grade_input"]["self_signed"], true);
}

#[tokio::test]
async fn unparsable_dates_fall_back_to_raw_strings() {
    let mut handshake = handshake();
    handshake.certificate.not_before = None;
    handshake.certificate.not_after = None;
    handshake.certificate.not_before_raw = "not-a-date".to_string();
    handshake.certificate.not_after_raw = "also-not-a-date".to_string();
    let probe = FakeTls::new(Ok(handshake));
    let value = ssl_tls::scan_with(&probe, &args(&[("hostname", json!("example.com"))])).await;

    assert_eq!(value["certificate"]["not_before"], "not-a-date");
    assert_eq!(value["certificate"]["not_after"], "also-not-a-date");
    assert_eq!(value["certificate"]["days_until_expiry"], Value::Null);
    assert_eq!(value["issues"], json!([]));
    assert_eq!(value["grade_input"]["cert_valid"], true);
    assert_eq!(value["grade_input"]["cert_expiring_soon"], false);
}

#[tokio::test]
async fn error_paths_match_upstream_messages() {
    let value = ssl_tls::scan_with(
        &FakeTls::new(Err(TlsError::Timeout)),
        &args(&[("hostname", json!("example.com"))]),
    )
    .await;
    assert_eq!(
        value,
        json!({"error": "Connection to example.com:443 timed out"})
    );

    let value = ssl_tls::scan_with(
        &FakeTls::new(Err(TlsError::Refused)),
        &args(&[("hostname", json!("example.com")), ("port", json!(8443))]),
    )
    .await;
    assert_eq!(
        value,
        json!({"error": "Connection to example.com:8443 refused. Port may be closed."})
    );

    let value = ssl_tls::scan_with(
        &FakeTls::new(Err(TlsError::Other("[Errno 8] nodename".to_string()))),
        &args(&[("hostname", json!("example.com"))]),
    )
    .await;
    assert_eq!(
        value,
        json!({"error": "Connection failed: [Errno 8] nodename"})
    );
}

#[tokio::test]
async fn argument_validation_and_port_bounds() {
    let probe = FakeTls::new(Ok(handshake()));
    let value = ssl_tls::scan_with(&probe, &args(&[])).await;
    assert_eq!(value, json!({"error": "hostname is required"}));

    for port in [70_000, -1] {
        let value = ssl_tls::scan_with(
            &FakeTls::new(Ok(handshake())),
            &args(&[("hostname", json!("example.com")), ("port", json!(port))]),
        )
        .await;
        assert_eq!(value, json!({"error": "port must be 0-65535"}));
    }

    // Explicit ports override the default and are forwarded unchanged.
    let probe = FakeTls::new(Ok(handshake()));
    let _ = ssl_tls::scan_with(
        &probe,
        &args(&[("hostname", json!("example.com")), ("port", json!(8443))]),
    )
    .await;
    let calls = probe.calls.lock().expect("call log");
    assert_eq!(calls[0].1, 8443);
}

#[test]
fn parses_a_built_in_der_certificate() {
    // Self-signed certificate generated offline with:
    //   openssl req -x509 -newkey rsa:2048 -days 3650 -nodes \
    //     -subj "/C=US/O=Hive Test/CN=hive-test.example" \
    //     -addext "subjectAltName=DNS:hive-test.example,DNS:www.hive-test.example"
    // The DER file is checked in so the test never touches the network.
    let der = include_bytes!("fixtures/hive_test_cert.der");
    let certificate = ssl_tls::parse_certificate(der).expect("parse test certificate");

    assert_eq!(
        certificate.subject,
        "countryName=US, organizationName=Hive Test, commonName=hive-test.example"
    );
    assert_eq!(certificate.issuer, certificate.subject);
    assert_eq!(
        certificate.san,
        vec![
            "hive-test.example".to_string(),
            "www.hive-test.example".to_string()
        ]
    );
    let not_before = certificate.not_before.expect("notBefore");
    let not_after = certificate.not_after.expect("notAfter");
    assert!(not_after > not_before);
    assert_eq!(certificate.der, der);
}
