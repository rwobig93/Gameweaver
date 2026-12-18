//! TLS towards the Woven listener: the CA pin checked on first contact, the trust bundle and
//! client certificate used afterwards, and the certificate helpers both rely on.
//!
//! Every connection is TLS 1.3 with the aws-lc-rs provider. No system roots are ever loaded:
//! enrollment trusts only a CA whose key matches the pinned fingerprint, and every later
//! connection trusts only the bundle the server returned.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, OtherError, RootCertStore,
    SignatureScheme,
};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use zeroize::Zeroizing;

use super::ServerUrl;

/// A certificate, key or TLS set-up that cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// A certificate or key is malformed or does not fit.
    #[error("{0}")]
    Certificate(String),
    /// The TLS configuration could not be built.
    #[error("TLS set-up failed: {0}")]
    Setup(String),
}

/// Why a TLS connection could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// TCP or TLS did not complete in time.
    #[error("connecting to {0} timed out")]
    Timeout(String),
    /// TCP failed.
    #[error("cannot connect to {target}: {source}")]
    Tcp {
        /// `host:port`.
        target: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The TLS handshake failed, including a server the trust settings refuse.
    #[error("TLS handshake with {target} failed: {detail}")]
    Tls {
        /// `host:port`.
        target: String,
        /// What went wrong, with its causes.
        detail: String,
    },
}

/// The aws-lc-rs crypto provider, the only one in the workspace.
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Lowercase hex SHA-256 of a certificate's `SubjectPublicKeyInfo` DER, the form of
/// `--ca-sha256`.
pub fn spki_sha256(cert: &CertificateDer<'_>) -> Result<String, TlsError> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref())
        .map_err(|_| TlsError::Certificate("a certificate does not parse".into()))?;
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, parsed.public_key().raw);
    Ok(digest.as_ref().iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
        out
    }))
}

/// Every certificate in a PEM text; fails when there is none or one does not decode.
pub fn certs_from_pem(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let certs = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| TlsError::Certificate("a PEM certificate does not decode".into()))?;
    if certs.is_empty() {
        return Err(TlsError::Certificate(
            "no certificate in the PEM text".into(),
        ));
    }
    Ok(certs)
}

/// The private key in a PEM text. Errors never carry key material.
pub fn key_from_pem(pem: &[u8]) -> Result<PrivateKeyDer<'static>, TlsError> {
    PrivateKeyDer::from_pem_slice(pem)
        .map_err(|_| TlsError::Certificate("the private key does not decode".into()))
}

/// Validity window of a certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Validity {
    /// Start of validity.
    pub not_before: SystemTime,
    /// End of validity.
    pub not_after: SystemTime,
}

impl Validity {
    /// The validity window of `cert`.
    pub fn of(cert: &CertificateDer<'_>) -> Result<Self, TlsError> {
        let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref())
            .map_err(|_| TlsError::Certificate("the certificate does not parse".into()))?;
        let at = |secs: i64| {
            u64::try_from(secs)
                .map(|secs| UNIX_EPOCH + Duration::from_secs(secs))
                .map_err(|_| TlsError::Certificate("the certificate dates are before 1970".into()))
        };
        let validity = parsed.validity();
        Ok(Self {
            not_before: at(validity.not_before.timestamp())?,
            not_after: at(validity.not_after.timestamp())?,
        })
    }

    /// The whole lifetime.
    pub fn lifetime(&self) -> Duration {
        self.not_after
            .duration_since(self.not_before)
            .unwrap_or_default()
    }
}

/// Common name of a certificate's subject; the host id for Woven client certificates.
pub fn common_name(cert: &CertificateDer<'_>) -> Option<String> {
    let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref()).ok()?;
    let name = parsed
        .subject()
        .iter_common_name()
        .next()?
        .as_str()
        .ok()?
        .to_owned();
    Some(name)
}

/// Subject common name of every CSR; the server takes only the public key from it.
const CSR_COMMON_NAME: &str = "gameweaver-woven";

/// A fresh ECDSA P-256 key generated on this host and a CSR over it. The key never leaves
/// the host; its PEM is wiped from memory on drop and never shown by `Debug`.
pub struct KeyAndCsr {
    key_pem: Zeroizing<String>,
    csr_pem: String,
}

impl fmt::Debug for KeyAndCsr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyAndCsr([redacted])")
    }
}

impl KeyAndCsr {
    /// Generate the key and sign the CSR.
    pub fn generate() -> Result<Self, TlsError> {
        let failed = |e: rcgen::Error| TlsError::Setup(format!("cannot create a key and CSR: {e}"));
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(failed)?;
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, CSR_COMMON_NAME);
        let csr_pem = params
            .serialize_request(&key)
            .and_then(|csr| csr.pem())
            .map_err(failed)?;
        Ok(Self {
            key_pem: Zeroizing::new(key.serialize_pem()),
            csr_pem,
        })
    }

    /// The private key, PEM.
    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    /// The CSR, PEM.
    pub fn csr_pem(&self) -> &str {
        &self.csr_pem
    }
}

/// Whether `key` is the private key of `cert`.
pub fn keys_match(cert: &CertificateDer<'static>, key: &PrivateKeyDer<'static>) -> bool {
    CertifiedKey::from_der(vec![cert.clone()], key.clone_key(), &provider())
        .and_then(|certified| certified.keys_match())
        .is_ok()
}

/// Check that `key` belongs to `cert` and that `cert` is a client certificate chaining to
/// one of `roots`.
pub fn check_client_cert(
    cert: &CertificateDer<'static>,
    key: &PrivateKeyDer<'static>,
    roots: &[CertificateDer<'static>],
) -> Result<(), TlsError> {
    if !keys_match(cert, key) {
        return Err(TlsError::Certificate(
            "the certificate does not match the key".into(),
        ));
    }
    let provider = provider();
    let verifier = WebPkiClientVerifier::builder_with_provider(root_store(roots)?, provider)
        .build()
        .map_err(|e| TlsError::Setup(e.to_string()))?;
    verifier
        .verify_client_cert(cert, &[], UnixTime::now())
        .map_err(|e| {
            TlsError::Certificate(format!(
                "the certificate is not valid against the CA bundle: {e}"
            ))
        })?;
    Ok(())
}

fn root_store(roots: &[CertificateDer<'static>]) -> Result<Arc<RootCertStore>, TlsError> {
    let mut store = RootCertStore::empty();
    for root in roots {
        store.add(root.clone()).map_err(|e| {
            TlsError::Certificate(format!(
                "a CA certificate is not a usable trust anchor: {e}"
            ))
        })?;
    }
    Ok(Arc::new(store))
}

fn builder() -> Result<rustls::ConfigBuilder<ClientConfig, rustls::WantsVerifier>, TlsError> {
    ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| TlsError::Setup(e.to_string()))
}

fn finish(mut config: ClientConfig) -> ClientConfig {
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

/// The configuration for enrollment: no client certificate, and only a server whose chain
/// carries a CA with the pinned key is accepted.
pub fn enrollment_config(ca_sha256: &str) -> Result<ClientConfig, TlsError> {
    let verifier = Arc::new(PinnedCaVerifier {
        pin: ca_sha256.to_ascii_lowercase(),
        provider: provider(),
    });
    Ok(finish(
        builder()?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth(),
    ))
}

/// The configuration for every connection after enrollment: the stored bundle as the only
/// roots and the client certificate.
pub fn session_config(
    roots: &[CertificateDer<'static>],
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
) -> Result<ClientConfig, TlsError> {
    let config = builder()?
        .with_root_certificates(root_store(roots)?)
        .with_client_auth_cert(vec![cert], key)
        .map_err(|_| TlsError::Certificate("the client certificate or key is unusable".into()))?;
    Ok(finish(config))
}

/// Open TCP and complete the TLS handshake with `server` within `limit`.
pub async fn connect(
    server: &ServerUrl,
    config: Arc<ClientConfig>,
    limit: Duration,
) -> Result<TlsStream<TcpStream>, ConnectError> {
    let target = server.authority();
    let attempt = async {
        let tcp = connect_any(server)
            .await
            .map_err(|source| ConnectError::Tcp {
                target: target.clone(),
                source,
            })?;
        let _ = tcp.set_nodelay(true);
        TlsConnector::from(config)
            .connect(server.server_name(), tcp)
            .await
            .map_err(|e| ConnectError::Tls {
                target: target.clone(),
                detail: error_chain(&e),
            })
    };
    tokio::time::timeout(limit, attempt)
        .await
        .map_err(|_| ConnectError::Timeout(target.clone()))?
}

/// Connect to every address the host resolves to at once and keep the first that answers.
/// Trying them in turn can spend the whole time limit on an address that never answers, for
/// example `::1` for `localhost` on Windows, where a refused connection takes seconds.
async fn connect_any(server: &ServerUrl) -> std::io::Result<TcpStream> {
    let addresses = tokio::net::lookup_host((server.host(), server.port())).await?;
    let mut attempts: FuturesUnordered<_> = addresses.map(TcpStream::connect).collect();
    let mut last = std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "the host resolved to no addresses",
    );
    while let Some(attempt) = attempts.next().await {
        match attempt {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// An error and its causes as one line, skipping causes that repeat their parent.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let part = cause.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = cause.source();
    }
    text
}

/// The server's CA does not carry the pinned key. rustls shows certificate errors of this
/// kind with `Debug`, so `Debug` carries the message too.
struct PinMismatch;

const PIN_MISMATCH: &str =
    "the server's certificate authority does not match the --ca-sha256 fingerprint";

impl fmt::Debug for PinMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(PIN_MISMATCH)
    }
}

impl fmt::Display for PinMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(PIN_MISMATCH)
    }
}

impl std::error::Error for PinMismatch {}

/// Accepts a server only when its presented chain carries a CA certificate whose
/// `SubjectPublicKeyInfo` hashes to the pin, and the leaf verifies against that CA alone
/// (signature, validity, server name). There is no trust on first use: without the pin
/// matching, nothing is sent.
#[derive(Debug)]
struct PinnedCaVerifier {
    pin: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCaVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let pinned = intermediates
            .iter()
            .find(|cert| spki_sha256(cert).is_ok_and(|fp| fp == self.pin))
            .ok_or_else(|| {
                rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
                    PinMismatch,
                ))))
            })?;
        let mut roots = RootCertStore::empty();
        roots.add(pinned.clone().into_owned())?;
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::clone(&self.provider),
        )
        .build()
        .map_err(|e| rustls::Error::General(e.to_string()))?;
        verifier.verify_server_cert(end_entity, &[], server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, PKCS_ECDSA_P256_SHA256,
    };

    use super::*;

    struct Ca {
        der: CertificateDer<'static>,
        issuer: Issuer<'static, KeyPair>,
    }

    fn ca() -> Ca {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params
            .distinguished_name
            .push(DnType::CommonName, "test CA");
        let der = params.self_signed(&key).unwrap().der().clone();
        Ca {
            der,
            issuer: Issuer::new(params, key),
        }
    }

    fn client(ca: &Ca) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "0193f6a4-0000-7000-8000-000000000001");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let cert = params.signed_by(&key, &ca.issuer).unwrap();
        (
            cert.der().clone(),
            key_from_pem(key.serialize_pem().as_bytes()).unwrap(),
        )
    }

    #[test]
    fn fingerprint_is_lowercase_hex_of_the_public_key() {
        let ca = ca();
        let fp = spki_sha256(&ca.der).unwrap();
        assert_eq!(fp.len(), 64);
        assert!(
            fp.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(fp, spki_sha256(&self::ca().der).unwrap());
    }

    #[test]
    fn client_certificates_are_checked_against_key_and_bundle() {
        let ca = ca();
        let (cert, key) = client(&ca);
        check_client_cert(&cert, &key, std::slice::from_ref(&ca.der)).unwrap();
        assert_eq!(
            common_name(&cert).as_deref(),
            Some("0193f6a4-0000-7000-8000-000000000001")
        );

        let (_, other_key) = client(&ca);
        let err = check_client_cert(&cert, &other_key, std::slice::from_ref(&ca.der)).unwrap_err();
        assert!(err.to_string().contains("does not match the key"), "{err}");

        let stranger = self::ca();
        let err = check_client_cert(&cert, &key, &[stranger.der]).unwrap_err();
        assert!(err.to_string().contains("CA bundle"), "{err}");
    }

    #[test]
    fn pem_helpers_refuse_empty_and_broken_input() {
        assert!(certs_from_pem(b"").is_err());
        assert!(
            certs_from_pem(b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n")
                .is_err()
        );
        assert!(key_from_pem(b"not a key").is_err());
        let ca = ca();
        let validity = Validity::of(&ca.der).unwrap();
        assert!(validity.not_after > validity.not_before);
    }
}
