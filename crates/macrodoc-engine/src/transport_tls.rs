// SPDX-License-Identifier: MPL-2.0

//! Unified in-process `reqwest` + `rustls` (`aws-lc-rs`) transport with custom `.pem` CA,
//! `SPKI` `sha256//...` pins, OS trust (`rustls-platform-verifier`), `http://` & cross-origin
//! redirect rejection, and pre-connect DNS `SSRF` filtering.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs as rustls_aws_lc;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use rustls_platform_verifier::BuilderVerifierExt;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TransportTlsError {
    #[error("plaintext http:// URL is forbidden ({0})")]
    PlaintextHttpForbidden(String),
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("cross-origin redirect blocked by SSRF policy: {0}")]
    CrossOriginRedirectBlocked(String),
    #[error("SSRF policy blocked resolved IP {ip} for host {host}")]
    SsrfIpBlocked { host: String, ip: IpAddr },
    #[error("TLS configuration error: {0}")]
    TlsConfig(String),
    #[error("invalid PEM certificate or SPKI pin: {0}")]
    InvalidPinOrPem(String),
    #[error("HTTP client error: {0}")]
    Http(#[from] reqwest::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SsrfPolicy {
    pub allow_private_rfc1918: bool,
    pub allow_tailscale_cgnat: bool,
    /// Strictly `false` in production; may be enabled only in explicit localhost test rigs.
    pub allow_loopback_for_test: bool,
}

/// Validates a resolved IP address against Macrodoc's pre-connect SSRF policy.
///
/// Unconditionally blocks `127.0.0.0/8`, `::1`, `169.254.0.0/16`, `fe80::/10`, `0.0.0.0/8`, `::`,
/// and `100.100.100.100` (Tailscale daemon control API). Permits `RFC1918` and `100.64.0.0/10`
/// only when explicitly configured for the target.
pub fn validate_resolved_ip(
    host: &str,
    ip: IpAddr,
    policy: SsrfPolicy,
) -> Result<(), TransportTlsError> {
    let normalized = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };

    match normalized {
        IpAddr::V4(v4) => {
            if v4.is_loopback() && !policy.allow_loopback_for_test {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
            if v4 == Ipv4Addr::new(100, 100, 100, 100) {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
            if v4.is_link_local() || v4.octets()[0] == 0 || v4.is_broadcast() || v4.is_multicast() {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
            if v4.is_private() && !policy.allow_private_rfc1918 {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
            if is_cgnat_100_64(v4) && !policy.allow_tailscale_cgnat {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() && !policy.allow_loopback_for_test {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
            if v6.is_unspecified()
                || v6.is_multicast()
                || is_ipv6_unicast_link_local(v6)
                || (is_ipv6_unique_local(v6) && !policy.allow_private_rfc1918)
            {
                return Err(TransportTlsError::SsrfIpBlocked {
                    host: host.to_owned(),
                    ip,
                });
            }
        }
    }
    Ok(())
}

fn is_cgnat_100_64(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

fn is_ipv6_unicast_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_ipv6_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

/// Validates an outbound target URL against HTTPS-only and IP-literal SSRF rules.
pub fn validate_outbound_https_url(url_str: &str) -> Result<reqwest::Url, TransportTlsError> {
    validate_outbound_https_url_with_policy(url_str, SsrfPolicy::default())
}

/// Validates an outbound target URL against HTTPS-only and explicit [`SsrfPolicy`] for IP literals.
pub fn validate_outbound_https_url_with_policy(
    url_str: &str,
    policy: SsrfPolicy,
) -> Result<reqwest::Url, TransportTlsError> {
    let url =
        reqwest::Url::parse(url_str).map_err(|e| TransportTlsError::InvalidUrl(e.to_string()))?;
    if url.scheme() != "https" {
        return Err(TransportTlsError::PlaintextHttpForbidden(
            url.scheme().to_owned(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| TransportTlsError::InvalidUrl("missing host".into()))?;
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        validate_resolved_ip(host, ip, policy)?;
    }
    Ok(url)
}

/// Pre-connect DNS resolver enforcing [`SsrfPolicy`] before `reqwest` opens a TCP socket.
#[derive(Debug, Clone)]
pub struct SsrfSafeDnsResolver {
    policy: SsrfPolicy,
}

impl SsrfSafeDnsResolver {
    pub fn new(policy: SsrfPolicy) -> Self {
        Self { policy }
    }
}

impl Resolve for SsrfSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = self.policy;
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let resolved: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
                validate_resolved_ip(&host, ip, policy)
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
                vec![SocketAddr::new(ip, 0)]
            } else {
                let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
                let mut valid = Vec::new();
                for addr in addrs {
                    validate_resolved_ip(&host, addr.ip(), policy)
                        .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
                    valid.push(addr);
                }
                valid
            };
            let iter: Addrs = Box::new(resolved.into_iter());
            Ok(iter)
        })
    }
}

#[derive(Clone, Default)]
pub struct HomeServerTlsProfile {
    pub custom_ca_pem: Option<Vec<u8>>,
    pub use_os_platform_trust: bool,
    /// Optional `sha256//<base64>` leaf SPKI pins.
    pub spki_pins_sha256: Vec<String>,
    pub ssrf_policy: SsrfPolicy,
}

/// Builds a `reqwest::Client` configured strictly with `rustls` (`aws-lc-rs`),
/// custom root CA / OS trust, optional `SPKI` pin verification,
/// pre-connect DNS `SSRF` filtering, and cross-origin redirect rejection.
pub fn build_hardened_reqwest_client(
    profile: &HomeServerTlsProfile,
) -> Result<reqwest::Client, TransportTlsError> {
    let provider = Arc::new(rustls_aws_lc::default_provider());
    let base_builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| TransportTlsError::TlsConfig(e.to_string()))?;

    let inner_verifier: Arc<dyn ServerCertVerifier> = if let Some(ca_pem) = &profile.custom_ca_pem {
        let mut store = RootCertStore::empty();
        for cert_res in CertificateDer::pem_slice_iter(ca_pem.as_slice()) {
            let cert = cert_res.map_err(|e| TransportTlsError::InvalidPinOrPem(e.to_string()))?;
            store
                .add(cert)
                .map_err(|e| TransportTlsError::InvalidPinOrPem(e.to_string()))?;
        }
        if store.is_empty() {
            return Err(TransportTlsError::InvalidPinOrPem(
                "custom CA PEM contained zero certificates".into(),
            ));
        }
        WebPkiServerVerifier::builder_with_provider(Arc::new(store), Arc::clone(&provider))
            .build()
            .map_err(|e| TransportTlsError::TlsConfig(e.to_string()))?
    } else {
        if profile.use_os_platform_trust && profile.spki_pins_sha256.is_empty() {
            let cfg = base_builder
                .with_platform_verifier()
                .map_err(|e| TransportTlsError::TlsConfig(e.to_string()))?
                .with_no_client_auth();
            return build_reqwest_from_rustls(cfg, profile.ssrf_policy);
        }
        let verifier = rustls_platform_verifier::Verifier::new(Arc::clone(&provider))
            .map_err(|e| TransportTlsError::TlsConfig(e.to_string()))?;
        Arc::new(verifier)
    };

    let final_verifier: Arc<dyn ServerCertVerifier> = if profile.spki_pins_sha256.is_empty() {
        inner_verifier
    } else {
        let mut expected_hashes = Vec::with_capacity(profile.spki_pins_sha256.len());
        for pin in &profile.spki_pins_sha256 {
            expected_hashes.push(parse_spki_pin_sha256(pin)?);
        }
        Arc::new(SpkiPinnedVerifier {
            inner: inner_verifier,
            expected_spki_sha256: expected_hashes,
        })
    };

    let tls_cfg = base_builder
        .dangerous()
        .with_custom_certificate_verifier(final_verifier)
        .with_no_client_auth();

    build_reqwest_from_rustls(tls_cfg, profile.ssrf_policy)
}

#[expect(
    clippy::disallowed_methods,
    reason = "transport_tls is the sole owner of reqwest::Client construction"
)]
fn raw_reqwest_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
}

/// Builds a non-proxied, redirect-free HTTP client for verified RFC1918/loopback LAN model-pack mirrors.
pub(crate) fn build_lan_http_client() -> Result<reqwest::Client, reqwest::Error> {
    raw_reqwest_builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(300))
        .build()
}

/// Builds a non-proxied HTTP client strictly for explicit localhost/loopback test rigs.
pub fn build_loopback_http_client(
    timeout: Option<std::time::Duration>,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = raw_reqwest_builder().no_proxy();
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    builder.build()
}

fn build_reqwest_from_rustls(
    tls_cfg: ClientConfig,
    ssrf_policy: SsrfPolicy,
) -> Result<reqwest::Client, TransportTlsError> {
    let redirect_policy = redirect::Policy::custom(|attempt| {
        let Some(prev) = attempt.previous().last() else {
            return attempt.follow();
        };
        let next = attempt.url();
        // Reject any HTTP downgrade or cross-origin 301/302/307/308 redirect!
        if next.scheme() != "https"
            || next.host_str() != prev.host_str()
            || next.port_or_known_default() != prev.port_or_known_default()
        {
            let blocked_url = next.to_string();
            return attempt.error(TransportTlsError::CrossOriginRedirectBlocked(blocked_url));
        }
        if attempt.previous().len() > 3 {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });

    Ok(raw_reqwest_builder()
        .use_preconfigured_tls(tls_cfg)
        .https_only(true)
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(120))
        .redirect(redirect_policy)
        .dns_resolver(Arc::new(SsrfSafeDnsResolver::new(ssrf_policy)))
        .no_proxy()
        .build()?)
}

#[derive(Debug)]
struct SpkiPinnedVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    expected_spki_sha256: Vec<[u8; 32]>,
}

impl ServerCertVerifier for SpkiPinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        let spki_der = extract_x509_spki_der(end_entity.as_ref()).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        let actual: [u8; 32] = Sha256::digest(spki_der).into();
        if !self.expected_spki_sha256.iter().any(|p| p == &actual) {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Computes `sha256//<base64>` pin for a DER-encoded X.509 certificate's SPKI.
pub fn compute_cert_spki_pin_sha256(cert_der: &[u8]) -> Result<String, TransportTlsError> {
    let spki = extract_x509_spki_der(cert_der)?;
    let digest: [u8; 32] = Sha256::digest(spki).into();
    Ok(format!("sha256//{}", base64_std_encode(&digest)))
}

fn parse_spki_pin_sha256(pin: &str) -> Result<[u8; 32], TransportTlsError> {
    let b64 = pin
        .strip_prefix("sha256//")
        .ok_or_else(|| TransportTlsError::InvalidPinOrPem("pin must start with sha256//".into()))?;
    let bytes = base64_std_decode(b64)
        .ok_or_else(|| TransportTlsError::InvalidPinOrPem("invalid base64 in SPKI pin".into()))?;
    bytes
        .try_into()
        .map_err(|_| TransportTlsError::InvalidPinOrPem("SPKI pin must decode to 32 bytes".into()))
}

/// Parses an X.509 DER certificate's `tbsCertificate.subjectPublicKeyInfo` TLV bytes.
pub fn extract_x509_spki_der(cert_der: &[u8]) -> Result<&[u8], TransportTlsError> {
    let (_, cert_body, _) = read_der_tlv(cert_der, 0x30)?;
    let (_, tbs_body, _) = read_der_tlv(cert_body, 0x30)?;
    let mut rest = tbs_body;
    if rest.first().copied() == Some(0xA0) {
        let (_, _, next) = read_der_any_tlv(rest)?;
        rest = next;
    }
    // Skip serialNumber, signature, issuer, validity, subject (5 elements)
    for _ in 0..5 {
        let (_, _, next) = read_der_any_tlv(rest)?;
        rest = next;
    }
    let (spki_tlv, _, _) = read_der_any_tlv(rest)?;
    if spki_tlv.first().copied() != Some(0x30) {
        return Err(TransportTlsError::InvalidPinOrPem(
            "missing SPKI SEQUENCE in X.509 certificate".into(),
        ));
    }
    Ok(spki_tlv)
}

type DerTlvSlice<'a> = (&'a [u8], &'a [u8], &'a [u8]);

fn read_der_tlv(input: &[u8], expected_tag: u8) -> Result<DerTlvSlice<'_>, TransportTlsError> {
    if input.first().copied() != Some(expected_tag) {
        return Err(TransportTlsError::InvalidPinOrPem(
            "unexpected DER tag".into(),
        ));
    }
    read_der_any_tlv(input)
}

fn read_der_any_tlv(input: &[u8]) -> Result<DerTlvSlice<'_>, TransportTlsError> {
    if input.len() < 2 {
        return Err(TransportTlsError::InvalidPinOrPem("truncated DER".into()));
    }
    let len_byte = input[1];
    let (hdr_len, val_len) = if (len_byte & 0x80) == 0 {
        (2usize, len_byte as usize)
    } else {
        let n_octets = (len_byte & 0x7F) as usize;
        if n_octets == 0 || n_octets > 4 || input.len() < 2 + n_octets {
            return Err(TransportTlsError::InvalidPinOrPem(
                "invalid DER length".into(),
            ));
        }
        let mut len = 0usize;
        for &b in &input[2..2 + n_octets] {
            len = (len << 8) | (b as usize);
        }
        (2 + n_octets, len)
    };
    let total = hdr_len
        .checked_add(val_len)
        .ok_or_else(|| TransportTlsError::InvalidPinOrPem("DER length overflow".into()))?;
    if input.len() < total {
        return Err(TransportTlsError::InvalidPinOrPem(
            "truncated DER value".into(),
        ));
    }
    Ok((&input[..total], &input[hdr_len..total], &input[total..]))
}

fn base64_std_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn base64_std_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls_test_helper::run_one_shot_tls_server;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn ssrf_ip_filter_blocks_loopback_imds_and_100_100_100_100_and_permits_tailscale_when_configured()
     {
        let strict = SsrfPolicy::default();
        for blocked in [
            "127.0.0.1",
            "::1",
            "169.254.169.254",
            "fe80::1",
            "100.100.100.100",
            "10.0.0.5",
            "192.168.1.10",
            "100.64.10.1",
            "::ffff:127.0.0.1",
            "::ffff:100.100.100.100",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(
                validate_resolved_ip("target.home", ip, strict).is_err(),
                "expected SSRF block for {blocked}"
            );
        }

        let tailscale_rfc1918 = SsrfPolicy {
            allow_private_rfc1918: true,
            allow_tailscale_cgnat: true,
            allow_loopback_for_test: false,
        };
        assert!(
            validate_resolved_ip(
                "nas.ts.net",
                "100.64.10.25".parse().unwrap(),
                tailscale_rfc1918
            )
            .is_ok()
        );
        assert!(
            validate_resolved_ip(
                "nas.lan",
                "192.168.1.50".parse().unwrap(),
                tailscale_rfc1918
            )
            .is_ok()
        );
        // 100.100.100.100 MUST remain blocked even when Tailscale 100.64.0.0/10 is enabled!
        assert!(
            validate_resolved_ip(
                "daemon.ts.net",
                "100.100.100.100".parse().unwrap(),
                tailscale_rfc1918
            )
            .is_err()
        );

        assert!(validate_outbound_https_url("http://paperless.local/api/").is_err());
        assert!(validate_outbound_https_url("https://paperless.local/api/").is_ok());
    }

    #[tokio::test]
    async fn reqwest_rejects_http_and_ssrf_to_wiremock_loopback_when_strict() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        assert!(validate_outbound_https_url(&server.uri()).is_err());

        let https_loopback = server.uri().replace("http://", "https://");
        assert!(matches!(
            validate_outbound_https_url(&https_loopback),
            Err(TransportTlsError::SsrfIpBlocked { .. })
        ));

        let resolver = SsrfSafeDnsResolver::new(SsrfPolicy::default());
        let Err(dns_err) = resolver.resolve("localhost".parse().unwrap()).await else {
            panic!("expected SSRF block for localhost");
        };
        assert!(dns_err.to_string().contains("SSRF"));
    }

    #[tokio::test]
    async fn custom_ca_and_spki_pin_tls_handshake_succeeds() {
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "Macrodoc Test Root CA");
        let ca_kp = KeyPair::generate().unwrap();
        let ca_cert = ca_params.self_signed(&ca_kp).unwrap();
        let ca_issuer = Issuer::new(ca_params, ca_kp);

        // Server leaf cert signed by CA for localhost
        let mut srv_params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        srv_params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        let srv_kp = KeyPair::generate().unwrap();
        let srv_cert = srv_params.signed_by(&srv_kp, &ca_issuer).unwrap();
        let srv_pin = compute_cert_spki_pin_sha256(srv_cert.der().as_ref()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv_handle = tokio::spawn(run_one_shot_tls_server(
            listener,
            srv_cert.der().to_vec(),
            srv_kp.serialize_der(),
        ));

        // 1. Valid custom CA + matching SPKI pin connects cleanly
        let profile = HomeServerTlsProfile {
            custom_ca_pem: Some(ca_cert.pem().into_bytes()),
            use_os_platform_trust: false,
            spki_pins_sha256: vec![srv_pin],
            ssrf_policy: SsrfPolicy {
                allow_loopback_for_test: true,
                ..SsrfPolicy::default()
            },
        };
        let client = build_hardened_reqwest_client(&profile).unwrap();
        let resp = client
            .get(format!("https://localhost:{port}/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        srv_handle.await.unwrap();

        // 2. Wrong SPKI pin fails closed
        let mut bad_pin_profile = profile;
        bad_pin_profile.spki_pins_sha256 =
            vec!["sha256//AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned()];
        let bad_client = build_hardened_reqwest_client(&bad_pin_profile).unwrap();
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let srv2 = tokio::spawn(run_one_shot_tls_server(
            listener2,
            srv_cert.der().to_vec(),
            srv_kp.serialize_der(),
        ));
        assert!(
            bad_client
                .get(format!("https://localhost:{port2}/health"))
                .send()
                .await
                .is_err()
        );
        srv2.await.ok();
    }

    mod tokio_rustls_test_helper {
        use super::*;
        use rustls::ServerConfig;
        use rustls::pki_types::PrivateKeyDer;

        async fn flush_tls_writes(
            conn: &mut rustls::ServerConnection,
            wr: &mut tokio::net::tcp::OwnedWriteHalf,
        ) -> bool {
            while conn.wants_write() {
                let mut out = Vec::new();
                if conn.write_tls(&mut out).is_err() || wr.write_all(&out).await.is_err() {
                    return false;
                }
            }
            true
        }

        fn drain_tls_plaintext(conn: &mut rustls::ServerConnection, req_buf: &mut Vec<u8>) {
            let mut plain = [0u8; 4096];
            while let Ok(rn) = std::io::Read::read(&mut conn.reader(), &mut plain) {
                if rn == 0 {
                    break;
                }
                req_buf.extend_from_slice(&plain[..rn]);
            }
        }

        fn process_tls_chunk(
            conn: &mut rustls::ServerConnection,
            mut slice: &[u8],
            req_buf: &mut Vec<u8>,
        ) -> bool {
            while !slice.is_empty() {
                let Ok(read_n) = conn.read_tls(&mut slice) else {
                    return false;
                };
                if read_n == 0 {
                    break;
                }
                if conn.process_new_packets().is_err() {
                    return false;
                }
                drain_tls_plaintext(conn, req_buf);
            }
            true
        }

        pub(super) async fn run_one_shot_tls_server(
            listener: TcpListener,
            cert_der: Vec<u8>,
            key_der: Vec<u8>,
        ) {
            let provider = Arc::new(rustls_aws_lc::default_provider());
            let cfg = ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(cert_der)],
                    PrivateKeyDer::try_from(key_der).unwrap(),
                )
                .unwrap();

            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut conn) = rustls::ServerConnection::new(Arc::new(cfg)) else {
                return;
            };
            let (mut rd, mut wr) = tcp.into_split();
            // Manual minimal async TLS handshake + HTTP/1.1 200 OK response using tokio IO
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                if !flush_tls_writes(&mut conn, &mut wr).await {
                    return;
                }
                if !conn.is_handshaking() && !req_buf.is_empty() {
                    break;
                }
                if !conn.wants_read() {
                    continue;
                }
                let Ok(n) = rd.read(&mut tmp).await else {
                    return;
                };
                if n == 0 || !process_tls_chunk(&mut conn, &tmp[..n], &mut req_buf) {
                    return;
                }
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    std::io::Write::write_all(
                        &mut conn.writer(),
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .ok();
                    conn.send_close_notify();
                    let _ = flush_tls_writes(&mut conn, &mut wr).await;
                    return;
                }
            }
        }
    }
}
