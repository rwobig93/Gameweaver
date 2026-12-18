//! The internal certificate authority that Woven hosts trust.
//!
//! One ECDSA P-256 CA, valid for ten years, is created on first start. Its private key is
//! sealed through [`SecretStore`] and opened only for signing ([`WovenCa::key`]); the PKCS#8
//! bytes are zeroed as soon as the key is parsed, and the parsed key lives only as long as the
//! returned [`CaKey`]. Woven pins the SHA-256 of the CA's `SubjectPublicKeyInfo`, never a leaf,
//! so leaf certificates can be reissued at any time.
//!
//! Client certificates are built from server-side parameters only: a CSR contributes its
//! public key and nothing else (no subject, names or extensions), and a CSR that asks for more
//! than a client certificate is refused ([`CsrKey`]).

use std::fmt;
use std::sync::Arc;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCaRow, WovenCertRepo};
use gw_db::{Db, DbError};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, PKCS_ED25519, PublicKeyData, SanType,
    SerialNumber, SignatureAlgorithm, SigningKey,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{
    CertificateDer, CertificateSigningRequestDer, PrivateKeyDer, PrivatePkcs8KeyDer,
};
use secrecy::ExposeSecret;
use time::OffsetDateTime;
use x509_parser::certification_request::{X509CertificationRequest, X509CertificationRequestInfo};
use x509_parser::cri_attributes::ParsedCriAttribute;
use x509_parser::extensions::ParsedExtension;
use x509_parser::oid_registry::{
    OID_EC_P256, OID_KEY_TYPE_EC_PUBLIC_KEY, OID_SIG_ECDSA_WITH_SHA256, OID_SIG_ED25519,
};
use x509_parser::prelude::FromDer;
use zeroize::Zeroizing;

use crate::auth::{fill_random, hex, sha256, timestamp};
use crate::crypto::{SecretBinding, SecretStore, SecretStoreError};

/// Validity of the CA certificate.
pub const CA_LIFETIME: time::Duration = time::Duration::days(3650);
/// Validity of a Woven client certificate.
pub const CLIENT_CERT_LIFETIME: time::Duration = time::Duration::days(90);
/// Validity of the Woven listener's certificate; it is reissued long before it ends.
pub const SERVER_CERT_LIFETIME: time::Duration = time::Duration::days(365);
/// Certificates start this long before issue, so hosts with a slightly late clock accept them.
pub const CLOCK_SKEW: time::Duration = time::Duration::minutes(5);
/// Largest CSR accepted, PEM.
pub const MAX_CSR_PEM: usize = 8 * 1024;

const CA_COMMON_NAME: &str = "Gameweaver Woven CA";
const ORGANIZATION: &str = "Gameweaver";
const SERVER_COMMON_NAME: &str = "Gameweaver Woven listener";
const KEY_TABLE: &str = "woven_ca";
const KEY_COLUMN: &str = "key";

/// Failure of a CA operation. Messages never contain key material.
#[derive(Debug, thiserror::Error)]
pub enum CaError {
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// Sealing or opening the CA key failed.
    #[error(transparent)]
    Secrets(#[from] SecretStoreError),
    /// Generating, parsing or signing failed.
    #[error("woven certificate authority: {0}")]
    Crypto(String),
}

impl From<rcgen::Error> for CaError {
    fn from(error: rcgen::Error) -> Self {
        Self::Crypto(error.to_string())
    }
}

impl From<crate::crypto::CryptoError> for CaError {
    fn from(error: crate::crypto::CryptoError) -> Self {
        Self::Secrets(error.into())
    }
}

/// Why a CSR was refused. The messages are safe to return to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CsrError {
    /// Larger than [`MAX_CSR_PEM`].
    #[error("the certificate request is too large")]
    TooLarge,
    /// Not a PEM `CERTIFICATE REQUEST` holding one well-formed CSR.
    #[error("the certificate request is not a valid PEM-encoded CSR")]
    Malformed,
    /// The key is not ECDSA P-256 (signed with SHA-256) or Ed25519.
    #[error("the certificate request must use an ECDSA P-256 or Ed25519 key")]
    KeyType,
    /// The CSR asks for names, a CA certificate or a usage other than client authentication.
    #[error(
        "the certificate request may not ask for names, a CA certificate or a usage other than client authentication"
    )]
    Request,
    /// The CSR is not signed by its own key.
    #[error("the certificate request signature does not verify")]
    Signature,
}

/// The public key of a verified CSR: the only part of a CSR that reaches a certificate.
#[derive(Clone, PartialEq, Eq)]
pub struct CsrKey {
    raw: Vec<u8>,
    alg: &'static SignatureAlgorithm,
    spki: Vec<u8>,
}

impl fmt::Debug for CsrKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CsrKey")
            .field("alg", &self.alg)
            .finish_non_exhaustive()
    }
}

impl CsrKey {
    /// Parse and verify a PEM CSR.
    pub fn from_pem(text: &str) -> Result<Self, CsrError> {
        if text.len() > MAX_CSR_PEM {
            return Err(CsrError::TooLarge);
        }
        let der = CertificateSigningRequestDer::from_pem_slice(text.as_bytes())
            .map_err(|_| CsrError::Malformed)?;
        Self::from_der(der.as_ref())
    }

    /// Parse and verify a DER CSR: one ECDSA P-256 or Ed25519 key, no attributes besides an
    /// extension request limited to non-CA basic constraints, key usage and client
    /// authentication, and a signature by the key itself.
    pub fn from_der(der: &[u8]) -> Result<Self, CsrError> {
        let (rest, csr) =
            X509CertificationRequest::from_der(der).map_err(|_| CsrError::Malformed)?;
        if !rest.is_empty() {
            return Err(CsrError::Malformed);
        }
        let info = &csr.certification_request_info;
        let spki = &info.subject_pki;
        let key: &[u8] = spki.subject_public_key.data.as_ref();
        let key_oid = &spki.algorithm.algorithm;
        let signature_oid = &csr.signature_algorithm.algorithm;
        // The key type is checked on the key itself: the signature algorithm alone does not
        // tell P-256 from other curves.
        let alg = if *key_oid == OID_KEY_TYPE_EC_PUBLIC_KEY {
            let curve = spki
                .algorithm
                .parameters
                .as_ref()
                .and_then(|p| p.as_oid().ok());
            let p256 = curve.is_some_and(|c| c == OID_EC_P256);
            if !p256
                || key.len() != 65
                || key.first() != Some(&4)
                || *signature_oid != OID_SIG_ECDSA_WITH_SHA256
            {
                return Err(CsrError::KeyType);
            }
            &PKCS_ECDSA_P256_SHA256
        } else if *key_oid == OID_SIG_ED25519 {
            if spki.algorithm.parameters.is_some()
                || key.len() != 32
                || *signature_oid != OID_SIG_ED25519
            {
                return Err(CsrError::KeyType);
            }
            &PKCS_ED25519
        } else {
            return Err(CsrError::KeyType);
        };
        check_attributes(info)?;
        csr.verify_signature().map_err(|_| CsrError::Signature)?;
        Ok(Self {
            raw: key.to_vec(),
            alg,
            spki: spki.raw.to_vec(),
        })
    }

    /// The DER `SubjectPublicKeyInfo`.
    pub fn spki_der(&self) -> &[u8] {
        &self.spki
    }

    /// Whether the key is Ed25519 rather than ECDSA P-256.
    pub fn is_ed25519(&self) -> bool {
        self.alg == &PKCS_ED25519
    }
}

impl PublicKeyData for CsrKey {
    fn der_bytes(&self) -> &[u8] {
        &self.raw
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        self.alg
    }
}

fn check_attributes(info: &X509CertificationRequestInfo<'_>) -> Result<(), CsrError> {
    let mut requests = 0;
    for attribute in info.iter_attributes() {
        let ParsedCriAttribute::ExtensionRequest(request) = attribute.parsed_attribute() else {
            return Err(CsrError::Request);
        };
        requests += 1;
        if requests > 1 {
            return Err(CsrError::Request);
        }
        for extension in &request.extensions {
            let allowed = match extension.parsed_extension() {
                ParsedExtension::BasicConstraints(constraints) => !constraints.ca,
                // Ignored: the issued certificate's usages are fixed by the server.
                ParsedExtension::KeyUsage(_) => true,
                ParsedExtension::ExtendedKeyUsage(eku) => {
                    eku.client_auth
                        && !eku.any
                        && !eku.server_auth
                        && !eku.code_signing
                        && !eku.email_protection
                        && !eku.time_stamping
                        && !eku.ocsp_signing
                        && eku.other.is_empty()
                }
                _ => false,
            };
            if !allowed {
                return Err(CsrError::Request);
            }
        }
    }
    Ok(())
}

/// The CA's ECDSA P-256 key, usable by rcgen for signing.
struct CaSigner {
    key: EcdsaKeyPair,
}

impl CaSigner {
    fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, CaError> {
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8)
            .map(|key| Self { key })
            .map_err(|_| CaError::Crypto("the CA key is not a usable P-256 key".into()))
    }

    fn spki_sha256(&self) -> String {
        hex(&sha256(&self.subject_public_key_info()))
    }
}

impl fmt::Debug for CaSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CaSigner([redacted])")
    }
}

impl PublicKeyData for CaSigner {
    fn der_bytes(&self) -> &[u8] {
        self.key.public_key().as_ref()
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

impl SigningKey for CaSigner {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.key
            .sign(&SystemRandom::new(), msg)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|_| rcgen::Error::RingUnspecified)
    }
}

/// One CA certificate of the trust bundle.
#[derive(Debug, Clone)]
pub struct CaCert {
    /// Row id in `woven_ca`.
    pub id: String,
    /// The certificate, DER.
    pub der: CertificateDer<'static>,
    /// The certificate, PEM.
    pub pem: String,
    /// Lowercase hex SHA-256 of the `SubjectPublicKeyInfo`.
    pub spki_sha256: String,
    /// End of validity.
    pub not_after: String,
    key_secret_id: String,
}

impl CaCert {
    fn from_row(row: WovenCaRow) -> Result<Self, CaError> {
        let der = CertificateDer::from_pem_slice(row.cert_pem.as_bytes())
            .map_err(|_| CaError::Crypto(format!("CA {} is not a PEM certificate", row.id)))?;
        let (_, parsed) = x509_parser::parse_x509_certificate(der.as_ref())
            .map_err(|_| CaError::Crypto(format!("CA {} does not parse", row.id)))?;
        if hex(&sha256(parsed.public_key().raw)) != row.spki_sha256 {
            return Err(CaError::Crypto(format!(
                "CA {} does not match its recorded fingerprint",
                row.id
            )));
        }
        Ok(Self {
            id: row.id,
            der,
            pem: row.cert_pem,
            spki_sha256: row.spki_sha256,
            not_after: row.not_after,
            key_secret_id: row.key_secret_id,
        })
    }
}

/// A client certificate issued to a Woven host.
#[derive(Debug, Clone)]
pub struct IssuedCert {
    /// Serial, lowercase hex.
    pub serial: String,
    /// The certificate, DER.
    pub der: CertificateDer<'static>,
    /// The certificate, PEM.
    pub pem: String,
    /// Issue time; the certificate is valid from [`CLOCK_SKEW`] earlier.
    pub issued_at: OffsetDateTime,
    /// End of validity.
    pub not_after: OffsetDateTime,
}

/// The Woven listener's certificate chain and key.
pub struct ServerIdentity {
    /// Leaf first, then the signing CA.
    pub chain: Vec<CertificateDer<'static>>,
    /// The leaf's private key.
    pub key: PrivateKeyDer<'static>,
    /// Names in the leaf.
    pub names: Vec<String>,
    /// Issue time.
    pub issued_at: OffsetDateTime,
    /// End of validity.
    pub not_after: OffsetDateTime,
}

impl ServerIdentity {
    /// Whether two thirds of the validity have passed at `at`.
    pub fn due_for_renewal(&self, at: OffsetDateTime) -> bool {
        renewal_due(self.issued_at, self.not_after, at)
    }
}

impl fmt::Debug for ServerIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerIdentity")
            .field("names", &self.names)
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

/// Whether two thirds of the lifetime from `issued_at` to `not_after` have passed at `at`.
pub fn renewal_due(
    issued_at: OffsetDateTime,
    not_after: OffsetDateTime,
    at: OffsetDateTime,
) -> bool {
    let lifetime = not_after - issued_at;
    let elapsed = at - issued_at;
    elapsed * 3 >= lifetime * 2
}

/// The CA's signing key, open for as long as this value lives.
#[derive(Debug)]
pub struct CaKey {
    issuer: Issuer<'static, CaSigner>,
    ca_der: CertificateDer<'static>,
}

impl CaKey {
    /// Sign a client certificate for `host_id` over `key`: common name the host id, no other
    /// names, client authentication only, valid for [`CLIENT_CERT_LIFETIME`].
    pub fn issue_client(
        &self,
        key: &CsrKey,
        host_id: &str,
        now: OffsetDateTime,
    ) -> Result<IssuedCert, CaError> {
        let now = whole_seconds(now);
        let (serial_number, serial) = random_serial()?;
        let mut params = CertificateParams::default();
        params.serial_number = Some(serial_number);
        params.not_before = now - CLOCK_SKEW;
        params.not_after = now + CLIENT_CERT_LIFETIME;
        params.distinguished_name = common_name(host_id);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.use_authority_key_identifier_extension = true;
        let cert = params.signed_by(key, &self.issuer)?;
        Ok(IssuedCert {
            serial,
            pem: cert.pem(),
            der: cert.der().clone(),
            issued_at: now,
            not_after: params.not_after,
        })
    }

    /// Sign a new listener certificate for `names` (DNS names or IP addresses) with a fresh
    /// P-256 key, valid for [`SERVER_CERT_LIFETIME`].
    pub fn issue_server(
        &self,
        names: &[String],
        now: OffsetDateTime,
    ) -> Result<ServerIdentity, CaError> {
        let now = whole_seconds(now);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let (serial_number, _) = random_serial()?;
        let mut params = CertificateParams::default();
        params.serial_number = Some(serial_number);
        params.not_before = now - CLOCK_SKEW;
        params.not_after = now + SERVER_CERT_LIFETIME;
        params.distinguished_name = common_name(SERVER_COMMON_NAME);
        params.subject_alt_names = names
            .iter()
            .map(|name| match name.parse::<std::net::IpAddr>() {
                Ok(ip) => Ok(SanType::IpAddress(ip)),
                Err(_) => name.as_str().try_into().map(SanType::DnsName),
            })
            .collect::<Result<_, _>>()?;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        let cert = params.signed_by(&key, &self.issuer)?;
        let private = PrivatePkcs8KeyDer::from(key.serialize_der());
        Ok(ServerIdentity {
            chain: vec![cert.der().clone(), self.ca_der.clone()],
            key: PrivateKeyDer::Pkcs8(private),
            names: names.to_vec(),
            issued_at: now,
            not_after: params.not_after,
        })
    }
}

/// The Woven trust bundle and access to the active CA's key.
#[derive(Debug, Clone)]
pub struct WovenCa {
    active: CaCert,
    bundle: Vec<CaCert>,
    store: Arc<SecretStore>,
}

impl WovenCa {
    /// Load the trust bundle, creating the CA when none is active.
    ///
    /// Two servers starting at once may both try to create one; the database admits a single
    /// active CA, so the loser loads the winner's.
    pub async fn load_or_create(db: &Db, store: Arc<SecretStore>) -> Result<Self, CaError> {
        let repo = SqlWovenCertRepo::new(db.clone());
        for _ in 0..2 {
            let rows = repo.trusted_cas().await?;
            if rows.iter().any(|row| row.active) {
                return Self::from_rows(rows, store);
            }
            match create(db, &store).await {
                Ok(()) | Err(CaError::Db(DbError::Conflict)) => {}
                Err(other) => return Err(other),
            }
        }
        Err(CaError::Crypto("no active CA after creating one".into()))
    }

    fn from_rows(rows: Vec<WovenCaRow>, store: Arc<SecretStore>) -> Result<Self, CaError> {
        let bundle = rows
            .into_iter()
            .map(CaCert::from_row)
            .collect::<Result<Vec<_>, _>>()?;
        // Rows come active first.
        let active = bundle
            .first()
            .cloned()
            .ok_or_else(|| CaError::Crypto("no active CA".into()))?;
        Ok(Self {
            active,
            bundle,
            store,
        })
    }

    /// The CA that signs.
    pub fn active(&self) -> &CaCert {
        &self.active
    }

    /// Lowercase hex SHA-256 of the active CA's `SubjectPublicKeyInfo`, the value Woven pins
    /// on first contact (`--ca-sha256`).
    pub fn fingerprint(&self) -> &str {
        &self.active.spki_sha256
    }

    /// Every trusted CA certificate, active first.
    pub fn bundle(&self) -> &[CaCert] {
        &self.bundle
    }

    /// The trust bundle as concatenated PEM, handed to Woven at enrollment and renewal.
    pub fn bundle_pem(&self) -> String {
        self.bundle.iter().map(|ca| ca.pem.as_str()).collect()
    }

    /// The trust bundle as DER roots, for the listener's client certificate verifier.
    pub fn roots(&self) -> Vec<CertificateDer<'static>> {
        self.bundle.iter().map(|ca| ca.der.clone()).collect()
    }

    /// Open the active CA's key for signing; it is dropped with the returned value.
    pub async fn key(&self) -> Result<CaKey, CaError> {
        let opened = self
            .store
            .open(&self.active.key_secret_id, &key_binding(&self.active.id))
            .await?;
        let pkcs8 = decode_hex(opened.expose_secret())
            .ok_or_else(|| CaError::Crypto("the sealed CA key is malformed".into()))?;
        drop(opened);
        let signer = CaSigner::from_pkcs8(&pkcs8)?;
        drop(pkcs8);
        if signer.spki_sha256() != self.active.spki_sha256 {
            return Err(CaError::Crypto(
                "the sealed CA key does not match the CA certificate".into(),
            ));
        }
        let issuer = Issuer::from_ca_cert_der(&self.active.der, signer)?;
        Ok(CaKey {
            issuer,
            ca_der: self.active.der.clone(),
        })
    }
}

fn key_binding(ca_id: &str) -> SecretBinding<'_> {
    SecretBinding::new(KEY_TABLE, ca_id, KEY_COLUMN)
}

async fn create(db: &Db, store: &SecretStore) -> Result<(), CaError> {
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
        .map_err(|_| CaError::Crypto("cannot generate the CA key".into()))?;
    let signer = CaSigner::from_pkcs8(pkcs8.as_ref())?;
    let now = whole_seconds(crate::auth::now());
    let (serial_number, _) = random_serial()?;
    let mut params = CertificateParams::default();
    params.serial_number = Some(serial_number);
    params.not_before = now - CLOCK_SKEW;
    params.not_after = now + CA_LIFETIME;
    let mut name = common_name(CA_COMMON_NAME);
    name.push(DnType::OrganizationName, ORGANIZATION);
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let cert = params.self_signed(&signer)?;
    let id = gw_db::new_id();
    let sealed = {
        let key_hex = Zeroizing::new(hex(pkcs8.as_ref()));
        store.seal_row(&key_binding(&id), &key_hex)?
    };
    drop(pkcs8);
    let row = WovenCaRow {
        id,
        cert_pem: cert.pem(),
        spki_sha256: signer.spki_sha256(),
        key_secret_id: sealed.id.clone(),
        active: true,
        not_after: timestamp(params.not_after),
        created_at: timestamp(now),
        retired_at: None,
    };
    let fingerprint = row.spki_sha256.clone();
    let (repo, store) = (SqlWovenCertRepo::new(db.clone()), store.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            store.insert_in(tx, &sealed).await?;
            repo.insert_ca_in(tx, &row).await
        })
    })
    .await?;
    tracing::info!(
        ca_sha256 = %fingerprint,
        "created the Woven certificate authority"
    );
    Ok(())
}

fn common_name(name: &str) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, name);
    dn
}

/// X.509 times have whole seconds; trimming keeps stored times equal to the certificate's.
fn whole_seconds(at: OffsetDateTime) -> OffsetDateTime {
    at - time::Duration::nanoseconds(i64::from(at.nanosecond()))
}

/// 128 random bits with the top bits fixed so the DER integer is positive, 16 bytes long
/// and printed the same way everywhere.
fn random_serial() -> Result<(SerialNumber, String), CaError> {
    let mut bytes = [0_u8; 16];
    fill_random(&mut bytes).map_err(|e| CaError::Crypto(e.to_string()))?;
    bytes[0] = (bytes[0] & 0x3f) | 0x40;
    Ok((SerialNumber::from_slice(&bytes), hex(&bytes)))
}

fn decode_hex(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let digits = text.as_bytes();
    let (pairs, rest) = digits.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let mut out = Zeroizing::new(Vec::with_capacity(pairs.len()));
    for pair in pairs {
        let value = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        out.push((value(pair[0])? << 4) | value(pair[1])?);
    }
    Some(out)
}

/// Host id and serial of a client certificate, as the listener maps a connection to a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCertId {
    /// The common name: the host id.
    pub host_id: String,
    /// Serial, lowercase hex.
    pub serial: String,
}

impl ClientCertId {
    /// Read the common name and serial of a DER certificate; `None` when it does not parse or
    /// has no single common name.
    pub fn parse(der: &[u8]) -> Option<Self> {
        let (rest, cert) = x509_parser::parse_x509_certificate(der).ok()?;
        if !rest.is_empty() {
            return None;
        }
        let mut names = cert.subject().iter_common_name();
        let host_id = names.next()?.as_str().ok()?.to_owned();
        if names.next().is_some() {
            return None;
        }
        Some(Self {
            host_id,
            serial: hex(cert.raw_serial()),
        })
    }
}

#[cfg(test)]
mod tests {
    use rcgen::CertificateParams;

    use super::*;

    fn csr(params: &CertificateParams, key: &KeyPair) -> String {
        params.serialize_request(key).unwrap().pem().unwrap()
    }

    #[test]
    fn p256_and_ed25519_csrs_are_accepted() {
        let params = CertificateParams::default();
        let p256 = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let key = CsrKey::from_pem(&csr(&params, &p256)).unwrap();
        assert!(!key.is_ed25519());
        assert_eq!(key.der_bytes(), p256.public_key_raw());
        let ed = KeyPair::generate_for(&PKCS_ED25519).unwrap();
        assert!(CsrKey::from_pem(&csr(&params, &ed)).unwrap().is_ed25519());
    }

    #[test]
    fn other_key_types_are_refused() {
        let params = CertificateParams::default();
        for alg in [
            &rcgen::PKCS_ECDSA_P384_SHA384,
            &rcgen::PKCS_ECDSA_P521_SHA512,
        ] {
            let key = KeyPair::generate_for(alg).unwrap();
            assert_eq!(
                CsrKey::from_pem(&csr(&params, &key)),
                Err(CsrError::KeyType),
                "{alg:?}"
            );
        }
        let rsa =
            KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048).unwrap();
        assert_eq!(
            CsrKey::from_pem(&csr(&params, &rsa)),
            Err(CsrError::KeyType)
        );
    }

    #[test]
    fn names_ca_requests_and_server_usage_are_refused() {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let with_names = CertificateParams::new(vec!["panel.example.com".to_owned()]).unwrap();
        assert_eq!(
            CsrKey::from_pem(&csr(&with_names, &key)),
            Err(CsrError::Request)
        );
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        assert_eq!(CsrKey::from_pem(&csr(&ca, &key)), Err(CsrError::Request));
        let mut server = CertificateParams::default();
        server.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        assert_eq!(
            CsrKey::from_pem(&csr(&server, &key)),
            Err(CsrError::Request)
        );
        let mut client = CertificateParams::default();
        client.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        client.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        assert!(CsrKey::from_pem(&csr(&client, &key)).is_ok());
    }

    #[test]
    fn malformed_and_tampered_csrs_are_refused() {
        assert_eq!(CsrKey::from_pem("not a csr"), Err(CsrError::Malformed));
        assert_eq!(
            CsrKey::from_pem(&"A".repeat(MAX_CSR_PEM + 1)),
            Err(CsrError::TooLarge)
        );
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let request = CertificateParams::default()
            .serialize_request(&key)
            .unwrap();
        let mut der = request.der().to_vec();
        // Flip a bit inside the signature at the end of the request.
        let last = der.len() - 3;
        der[last] ^= 0x01;
        assert_eq!(CsrKey::from_der(&der), Err(CsrError::Signature));
        let mut trailing = request.der().to_vec();
        trailing.push(0);
        assert_eq!(CsrKey::from_der(&trailing), Err(CsrError::Malformed));
    }

    #[test]
    fn renewal_is_due_after_two_thirds() {
        let start = crate::auth::now();
        let end = start + time::Duration::days(90);
        assert!(!renewal_due(start, end, start + time::Duration::days(59)));
        assert!(renewal_due(start, end, start + time::Duration::days(60)));
        assert!(renewal_due(start, end, end));
    }

    #[test]
    fn serials_are_positive_fixed_width_hex() {
        for _ in 0..64 {
            let (number, text) = random_serial().unwrap();
            assert_eq!(number.len(), 16);
            assert_eq!(text.len(), 32);
            assert!(matches!(text.as_bytes()[0], b'4'..=b'7'), "{text}");
        }
    }

    #[test]
    fn hex_round_trips() {
        let bytes = [0_u8, 1, 0xab, 0xff];
        assert_eq!(decode_hex(&hex(&bytes)).unwrap().as_slice(), &bytes);
        assert!(decode_hex("abc").is_none());
        assert!(decode_hex("zz").is_none());
    }
}
