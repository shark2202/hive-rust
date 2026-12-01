//! SSL/TLS scanner (protocol, cipher, certificate and misconfiguration checks).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/ssl_tls_scanner/ssl_tls_scanner.py`
//! (`ssl_tls_scan`). Structural reference (not a runtime dependency):
//! `go_hive/go-hive/internal/tools/integrations/ssl_tls_scanner`.
//! Contract: `contracts/integration-tools.json` (module `ssl_tls_scanner`).
//!
//! Parity: hostname normalisation, 10 s connect/handshake timeout, verification
//! failure degraded to "inspect anyway + critical finding" (ADR-021), insecure
//! protocol/weak-cipher/key-length checks, certificate validity/expiry window,
//! self-signed detection, SAN filtering, SHA-256 fingerprint and `grade_input`.
//! TLS I/O is injected through [`TlsProbe`] so tests never touch the network
//! (R-020); production uses `rustls` + `webpki-roots` + `x509-parser`.

use std::io::{self};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, ProtocolVersion, RootCertStore,
    SignatureScheme,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate, X509Name};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, required_str,
};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "ssl_tls_scanner";

/// Upstream socket timeout (`conn.settimeout(10)`).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Ciphers that should be flagged (upstream compares against `cipher.upper()`).
const WEAK_CIPHERS: &[&str] = &["RC4", "DES", "3DES", "MD5", "NULL", "EXPORT", "anon"];

/// TLS versions considered insecure (upstream `INSECURE_TLS_VERSIONS`).
const INSECURE_TLS_VERSIONS: &[&str] = &["TLSv1", "TLSv1.0", "TLSv1.1", "SSLv2", "SSLv3"];

/// Certificate fields captured by a probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsCertificate {
    /// Formatted subject DN (`_format_dn` presentation).
    pub subject: String,
    /// Formatted issuer DN.
    pub issuer: String,
    /// Parsed `notBefore`, when the probe could parse it.
    pub not_before: Option<DateTime<Utc>>,
    /// Parsed `notAfter`, when the probe could parse it.
    pub not_after: Option<DateTime<Utc>>,
    /// Raw `notBefore` text (fallback when parsing fails).
    pub not_before_raw: String,
    /// Raw `notAfter` text (fallback when parsing fails).
    pub not_after_raw: String,
    /// DNS subject alternative names, in certificate order.
    pub san: Vec<String>,
    /// DER-encoded leaf certificate (for the SHA-256 fingerprint).
    pub der: Vec<u8>,
}

/// One successful TLS handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsHandshake {
    /// Protocol version in Python `ssl` naming (`TLSv1.3`, `TLSv1.2`, ...).
    pub tls_version: String,
    /// Negotiated cipher suite name.
    pub cipher_name: String,
    /// Cipher key length in bits (`ssl.SSLSocket.cipher()[2]`).
    pub cipher_bits: u32,
    /// Peer certificate.
    pub certificate: TlsCertificate,
    /// Certificate verification error, when the scanner had to fall back to a
    /// non-verifying handshake (upstream `SSLCertVerificationError` text).
    pub verification_error: Option<String>,
}

/// Upstream connection failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TlsError {
    /// `TimeoutError`.
    Timeout,
    /// `ConnectionRefusedError`.
    Refused,
    /// Any other `OSError`.
    Other(String),
}

/// Injectable TLS probe (production: [`RustlsTlsProbe`]; tests: a fake).
#[async_trait]
pub trait TlsProbe: Send + Sync {
    /// Connect to `hostname:port`, verify when possible and capture the
    /// handshake and certificate.
    async fn handshake(
        &self,
        hostname: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<TlsHandshake, TlsError>;
}

/// Production probe backed by `rustls`, `webpki-roots` and `x509-parser`.
pub struct RustlsTlsProbe;

#[async_trait]
impl TlsProbe for RustlsTlsProbe {
    async fn handshake(
        &self,
        hostname: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<TlsHandshake, TlsError> {
        let hostname = hostname.to_string();
        let blocking =
            tokio::task::spawn_blocking(move || handshake_blocking(&hostname, port, timeout));
        match tokio::time::timeout(timeout, blocking).await {
            Err(_) => Err(TlsError::Timeout),
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(TlsError::Other(error.to_string())),
        }
    }
}

enum AttemptError {
    /// Certificate verification failed (retry without verification).
    Certificate(String),
    /// Any other failure is reported as-is.
    Other(TlsError),
}

fn handshake_blocking(
    hostname: &str,
    port: u16,
    timeout: Duration,
) -> Result<TlsHandshake, TlsError> {
    let server_name = ServerName::try_from(hostname.to_string())
        .map_err(|error| TlsError::Other(error.to_string()))?;

    let tcp = connect(hostname, port, timeout)?;
    let first = handshake_once(tcp, &server_name, true, timeout);
    match first {
        Ok(session) => Ok(session.into_handshake(None)),
        Err(AttemptError::Certificate(message)) => {
            let tcp = connect(hostname, port, timeout)?;
            match handshake_once(tcp, &server_name, false, timeout) {
                Ok(session) => Ok(session.into_handshake(Some(format!(
                    "[SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: {message}"
                )))),
                Err(
                    AttemptError::Certificate(message)
                    | AttemptError::Other(TlsError::Other(message)),
                ) => Err(TlsError::Other(message)),
                Err(AttemptError::Other(error)) => Err(error),
            }
        }
        Err(AttemptError::Other(error)) => Err(error),
    }
}

fn connect(hostname: &str, port: u16, timeout: Duration) -> Result<TcpStream, TlsError> {
    let addrs = (hostname, port)
        .to_socket_addrs()
        .map_err(|error| TlsError::Other(error.to_string()))?;
    let mut last_error = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                // Upstream sets `settimeout(10)` after wrapping, before connect.
                stream.set_read_timeout(Some(timeout)).map_err(map_io)?;
                stream.set_write_timeout(Some(timeout)).map_err(map_io)?;
                return Ok(stream);
            }
            Err(error) => last_error = Some(error),
        }
    }
    match last_error {
        Some(error) => Err(map_io(error)),
        None => Err(TlsError::Other(
            "nodename nor servname provided, or not known".to_string(),
        )),
    }
}

fn map_io(error: io::Error) -> TlsError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => TlsError::Timeout,
        io::ErrorKind::ConnectionRefused => TlsError::Refused,
        _ => TlsError::Other(error.to_string()),
    }
}

fn attempt_io(error: io::Error) -> AttemptError {
    AttemptError::Other(map_io(error))
}

fn attempt_rustls(error: rustls::Error) -> AttemptError {
    match error {
        rustls::Error::InvalidCertificate(_) => AttemptError::Certificate(error.to_string()),
        other => AttemptError::Other(TlsError::Other(other.to_string())),
    }
}

struct TlsSession {
    protocol: Option<ProtocolVersion>,
    cipher: Option<rustls::SupportedCipherSuite>,
    certificate: TlsCertificate,
}

impl TlsSession {
    fn into_handshake(self, verification_error: Option<String>) -> TlsHandshake {
        let tls_version = self
            .protocol
            .map_or_else(|| "unknown".to_string(), protocol_version_name);
        let (cipher_name, cipher_bits) = match self.cipher {
            Some(suite) => {
                let name = cipher_suite_name(suite.suite());
                let bits = cipher_bits(&name);
                (name, bits)
            }
            None => ("unknown".to_string(), 0),
        };
        TlsHandshake {
            tls_version,
            cipher_name,
            cipher_bits,
            certificate: self.certificate,
            verification_error,
        }
    }
}

fn handshake_once(
    mut tcp: TcpStream,
    server_name: &ServerName<'static>,
    verify: bool,
    _timeout: Duration,
) -> Result<TlsSession, AttemptError> {
    let config = client_config(verify)?;
    let mut conn = ClientConnection::new(Arc::new(config), server_name.clone())
        .map_err(|error| AttemptError::Other(TlsError::Other(error.to_string())))?;

    loop {
        while conn.wants_write() {
            conn.write_tls(&mut tcp).map_err(attempt_io)?;
        }
        if !conn.is_handshaking() {
            break;
        }
        match conn.read_tls(&mut tcp) {
            Ok(0) => {
                return Err(AttemptError::Other(TlsError::Other(
                    "TLS handshake failed: unexpected EOF".to_string(),
                )));
            }
            Ok(_) => {
                conn.process_new_packets().map_err(attempt_rustls)?;
            }
            Err(error) => return Err(attempt_io(error)),
        }
    }

    let der = conn
        .peer_certificates()
        .and_then(|certificates| certificates.first())
        .map(|certificate| certificate.to_vec())
        .ok_or_else(|| {
            AttemptError::Other(TlsError::Other(
                "peer did not present a certificate".to_string(),
            ))
        })?;
    let certificate = parse_certificate(&der).ok_or_else(|| {
        AttemptError::Other(TlsError::Other(
            "could not parse peer certificate".to_string(),
        ))
    })?;

    Ok(TlsSession {
        protocol: conn.protocol_version(),
        cipher: conn.negotiated_cipher_suite(),
        certificate,
    })
}

fn client_config(verify: bool) -> Result<ClientConfig, AttemptError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| AttemptError::Other(TlsError::Other(error.to_string())))?;
    let config = if verify {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert::new()))
            .with_no_client_auth()
    };
    Ok(config)
}

/// Verifier used for the upstream "inspect anyway" fallback.
#[derive(Debug)]
struct AcceptAnyServerCert {
    supported: WebPkiSupportedAlgorithms,
}

impl AcceptAnyServerCert {
    fn new() -> Self {
        Self {
            supported: rustls::crypto::ring::default_provider().signature_verification_algorithms,
        }
    }
}

impl ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

fn protocol_version_name(version: ProtocolVersion) -> String {
    match version {
        ProtocolVersion::SSLv2 => "SSLv2".to_string(),
        ProtocolVersion::SSLv3 => "SSLv3".to_string(),
        ProtocolVersion::TLSv1_0 => "TLSv1".to_string(),
        ProtocolVersion::TLSv1_1 => "TLSv1.1".to_string(),
        ProtocolVersion::TLSv1_2 => "TLSv1.2".to_string(),
        ProtocolVersion::TLSv1_3 => "TLSv1.3".to_string(),
        other => format!("{other:?}"),
    }
}

/// Map rustls suite names to the OpenSSL-style names Python reports.
fn cipher_suite_name(suite: rustls::CipherSuite) -> String {
    let raw = format!("{suite:?}");
    if let Some(rest) = raw.strip_prefix("TLS13_") {
        return format!("TLS_{rest}");
    }
    if let Some(rest) = raw.strip_prefix("TLS_")
        && let Some((key_exchange, cipher)) = rest.split_once("_WITH_")
    {
        let key_exchange = key_exchange.replace('_', "-");
        let cipher = cipher.replace("AES_", "AES").replace('_', "-");
        return format!("{key_exchange}-{cipher}");
    }
    raw
}

fn cipher_bits(name: &str) -> u32 {
    let name = name.to_uppercase();
    // The suite name also carries a hash size (AES128-GCM-SHA256), so look at
    // the cipher before falling back to a bare "256"/"128" match.
    if name.contains("CHACHA20") || name.contains("AES256") || name.contains("AES_256") {
        256
    } else if name.contains("AES128") || name.contains("AES_128") {
        128
    } else if name.contains("256") {
        256
    } else if name.contains("128") {
        128
    } else {
        0
    }
}

fn to_datetime(time: &x509_parser::time::ASN1Time) -> Option<DateTime<Utc>> {
    let datetime = time.to_datetime();
    DateTime::from_timestamp(datetime.unix_timestamp(), datetime.nanosecond())
}

/// Parse the leaf certificate into the fields the upstream tool exposes.
pub fn parse_certificate(der: &[u8]) -> Option<TlsCertificate> {
    let (_, certificate) = X509Certificate::from_der(der).ok()?;
    let validity = certificate.validity();
    let san = certificate
        .subject_alternative_name()
        .ok()
        .flatten()
        .map(|extension| {
            extension
                .value
                .general_names
                .iter()
                .filter_map(|name| match name {
                    GeneralName::DNSName(domain) => Some((*domain).to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    Some(TlsCertificate {
        subject: format_dn(certificate.subject()),
        issuer: format_dn(certificate.issuer()),
        not_before: to_datetime(&validity.not_before),
        not_after: to_datetime(&validity.not_after),
        not_before_raw: validity.not_before.to_string(),
        not_after_raw: validity.not_after.to_string(),
        san,
        der: der.to_vec(),
    })
}

fn format_dn(name: &X509Name<'_>) -> String {
    name.iter_attributes()
        .map(|attribute| {
            let oid = attribute.attr_type().to_id_string();
            let value = attribute.as_str().map_or_else(
                |_| String::from_utf8_lossy(attribute.as_slice()).into_owned(),
                str::to_string,
            );
            format!("{}={value}", attribute_name(&oid))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// OpenSSL long attribute names Python's `getpeercert()` reports.
fn attribute_name(oid: &str) -> &str {
    match oid {
        "2.5.4.3" => "commonName",
        "2.5.4.4" => "surname",
        "2.5.4.5" => "serialNumber",
        "2.5.4.6" => "countryName",
        "2.5.4.7" => "localityName",
        "2.5.4.8" => "stateOrProvinceName",
        "2.5.4.9" => "streetAddress",
        "2.5.4.10" => "organizationName",
        "2.5.4.11" => "organizationalUnitName",
        "2.5.4.12" => "title",
        "2.5.4.42" => "givenName",
        "1.2.840.113549.1.9.1" => "emailAddress",
        "0.9.2342.19200300.100.1.25" => "domainComponent",
        "0.9.2342.19200300.100.1.1" => "userId",
        other => other,
    }
}

/// Upstream normalisation: strip scheme, surrounding slashes, path and port.
pub fn normalize_hostname(hostname: &str) -> String {
    let hostname = hostname.replace("https://", "").replace("http://", "");
    let hostname = hostname.trim_matches('/');
    let hostname = hostname.split('/').next().unwrap_or_default();
    hostname.split(':').next().unwrap_or_default().to_string()
}

fn python_days(delta: chrono::TimeDelta) -> i64 {
    // Python `timedelta.days` floors toward negative infinity.
    delta.num_milliseconds().div_euclid(86_400_000)
}

fn isoformat(time: Option<DateTime<Utc>>, raw: &str) -> String {
    time.map_or_else(
        || raw.to_string(),
        |time| time.to_rfc3339_opts(SecondsFormat::AutoSi, false),
    )
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "ssl_tls_scan",
        "Scan a host's SSL/TLS configuration and certificate.",
        vec![
            ParamDef::required("hostname", "string"),
            ParamDef::optional("port", "integer", json!(443)),
        ],
    )
}

fn handler(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move {
        let probe = RustlsTlsProbe;
        scan_with(&probe, &args).await
    })
}

/// Implementation behind the handler; `probe` is injected for tests.
pub async fn scan_with(probe: &dyn TlsProbe, args: &Map<String, Value>) -> Value {
    let Ok(raw_hostname) = required_str(args, "hostname") else {
        return error_object("hostname is required");
    };
    let hostname = normalize_hostname(&raw_hostname);
    let port = optional_i64(args, "port", 443);
    let Ok(port_number) = u16::try_from(port) else {
        return error_object("port must be 0-65535");
    };

    let handshake = match probe
        .handshake(&hostname, port_number, CONNECT_TIMEOUT)
        .await
    {
        Ok(handshake) => handshake,
        Err(TlsError::Timeout) => {
            return error_object(format!("Connection to {hostname}:{port} timed out"));
        }
        Err(TlsError::Refused) => {
            return error_object(format!(
                "Connection to {hostname}:{port} refused. Port may be closed."
            ));
        }
        Err(TlsError::Other(message)) => {
            return error_object(format!("Connection failed: {message}"));
        }
    };

    let certificate = handshake.certificate;
    // Parity: after `SSLCertVerificationError` the upstream reconnects with
    // CERT_NONE, where `getpeercert()` returns `{}` — the parsed certificate
    // fields are empty, so the DN compares equal and the report is self-signed.
    let verification_failed = handshake.verification_error.is_some();
    let subject = if verification_failed {
        String::new()
    } else {
        certificate.subject.clone()
    };
    let issuer = if verification_failed {
        String::new()
    } else {
        certificate.issuer.clone()
    };
    let not_before = if verification_failed {
        None
    } else {
        certificate.not_before
    };
    let not_after = if verification_failed {
        None
    } else {
        certificate.not_after
    };
    let not_before_raw = if verification_failed {
        String::new()
    } else {
        certificate.not_before_raw.clone()
    };
    let not_after_raw = if verification_failed {
        String::new()
    } else {
        certificate.not_after_raw.clone()
    };
    let san = if verification_failed {
        Vec::new()
    } else {
        certificate.san.clone()
    };
    let der = certificate.der.clone();
    let now = Utc::now();
    let days_until_expiry = not_after.map(|not_after| python_days(not_after - now));
    let self_signed = if verification_failed {
        // `"" == ""` upstream.
        true
    } else {
        subject == issuer
    };

    let mut issues = Vec::new();
    if let Some(error) = handshake.verification_error {
        issues.push(json!({
            "severity": "critical",
            "finding": format!("SSL certificate verification failed: {error}"),
            "remediation": "Obtain a valid certificate from a trusted CA. Let's Encrypt provides free certificates.",
        }));
    }

    let tls_version = handshake.tls_version;
    let tls_version_ok = !INSECURE_TLS_VERSIONS.contains(&tls_version.as_str());
    if !tls_version_ok {
        issues.push(json!({
            "severity": "high",
            "finding": format!("Insecure TLS version: {tls_version}"),
            "remediation": "Disable TLS 1.0 and 1.1 in your server configuration. Use TLS 1.2 or 1.3 only.",
        }));
    }

    let cipher_name = handshake.cipher_name;
    let cipher_bits = handshake.cipher_bits;
    let mut strong_cipher = true;
    let upper_cipher = cipher_name.to_uppercase();
    if WEAK_CIPHERS.iter().any(|weak| upper_cipher.contains(weak)) {
        strong_cipher = false;
        issues.push(json!({
            "severity": "high",
            "finding": format!("Weak cipher suite: {cipher_name}"),
            "remediation": "Configure your server to use strong cipher suites only. Prefer AES-GCM and ChaCha20-Poly1305.",
        }));
    }
    if cipher_bits != 0 && cipher_bits < 128 {
        strong_cipher = false;
        issues.push(json!({
            "severity": "high",
            "finding": format!("Cipher key length too short: {cipher_bits} bits"),
            "remediation": "Use cipher suites with at least 128-bit keys.",
        }));
    }

    let mut cert_valid = true;
    let mut cert_expiring_soon = false;
    if not_after.is_some_and(|not_after| now > not_after) {
        cert_valid = false;
        issues.push(json!({
            "severity": "critical",
            "finding": "SSL certificate has expired",
            "remediation": "Renew the SSL certificate immediately.",
        }));
    } else if let Some(days) = days_until_expiry
        && days <= 30
    {
        cert_expiring_soon = true;
        issues.push(json!({
            "severity": "medium",
            "finding": format!("SSL certificate expires in {days} days"),
            "remediation": "Renew the SSL certificate before it expires.",
        }));
    }

    if self_signed {
        cert_valid = false;
        issues.push(json!({
            "severity": "high",
            "finding": "Self-signed certificate detected",
            "remediation": "Replace with a certificate from a trusted CA. Let's Encrypt provides free certificates.",
        }));
    }

    // Upstream: `hexdigest() if cert_der else ""`.
    let fingerprint = if der.is_empty() {
        String::new()
    } else {
        format!("{:x}", Sha256::digest(&der))
    };

    json!({
        "hostname": hostname,
        "port": port,
        "tls_version": tls_version,
        "cipher": cipher_name,
        "cipher_bits": cipher_bits,
        "certificate": {
            "subject": subject,
            "issuer": issuer,
            "not_before": isoformat(not_before, &not_before_raw),
            "not_after": isoformat(not_after, &not_after_raw),
            "days_until_expiry": days_until_expiry,
            "san": san,
            "self_signed": self_signed,
            "sha256_fingerprint": fingerprint,
        },
        "issues": issues,
        "grade_input": {
            "tls_version_ok": tls_version_ok,
            "cert_valid": cert_valid,
            "cert_expiring_soon": cert_expiring_soon,
            "strong_cipher": strong_cipher,
            "self_signed": self_signed,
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
        assert_eq!(
            normalize_hostname("https://Example.com:8443/x"),
            "Example.com"
        );
        assert_eq!(normalize_hostname("/example.com/"), "example.com");
    }

    #[test]
    fn maps_cipher_suite_names() {
        assert_eq!(
            cipher_suite_name(rustls::CipherSuite::TLS13_AES_256_GCM_SHA384),
            "TLS_AES_256_GCM_SHA384"
        );
        assert_eq!(
            cipher_suite_name(rustls::CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384),
            "ECDHE-RSA-AES256-GCM-SHA384"
        );
        assert_eq!(cipher_bits("ECDHE-RSA-CHACHA20-POLY1305"), 256);
        assert_eq!(cipher_bits("ECDHE-RSA-AES128-GCM-SHA256"), 128);
    }

    #[test]
    fn python_day_floor_handles_negative_deltas() {
        assert_eq!(python_days(chrono::TimeDelta::hours(47)), 1);
        assert_eq!(python_days(chrono::TimeDelta::hours(-1)), -1);
        assert_eq!(python_days(chrono::TimeDelta::hours(-47)), -2);
    }
}
