//! Throwaway certificate authorities and certificates for TLS tests: a CA that issues client
//! and server certificates, and self-signed certificates that copy a real one's name and
//! serial. Every key is generated at run time; nothing is read from disk.

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_ECDSA_P256_SHA256, SerialNumber,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// Why a test certificate could not be made.
pub type PkiResult<T> = Result<T, rcgen::Error>;

/// A certificate with its private key.
#[derive(Clone)]
pub struct Leaf {
    /// The certificate, DER.
    pub cert: CertificateDer<'static>,
    key: Vec<u8>,
}

impl std::fmt::Debug for Leaf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Leaf").finish_non_exhaustive()
    }
}

impl Leaf {
    /// A certificate over an existing PKCS#8 key.
    pub fn from_parts(cert: CertificateDer<'static>, pkcs8: Vec<u8>) -> Self {
        Self { cert, key: pkcs8 }
    }

    /// The private key, PKCS#8 DER.
    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }

    /// A self-signed client certificate naming `common_name`, with `serial` when given. A
    /// forgery of a real client certificate copies both, so only the chain tells them apart.
    pub fn self_signed_client(common_name: &str, serial: Option<&[u8]>) -> PkiResult<Self> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = leaf_params(common_name, &[], ExtendedKeyUsagePurpose::ClientAuth)?;
        params.serial_number = serial.map(SerialNumber::from_slice);
        let cert = params.self_signed(&key)?;
        Ok(Self {
            cert: cert.der().clone(),
            key: key.serialize_der(),
        })
    }
}

fn leaf_params(
    common_name: &str,
    dns_names: &[&str],
    usage: ExtendedKeyUsagePurpose,
) -> PkiResult<CertificateParams> {
    let mut params = CertificateParams::new(
        dns_names
            .iter()
            .map(|n| (*n).to_owned())
            .collect::<Vec<_>>(),
    )?;
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![usage];
    Ok(params)
}

/// A P-256 certificate authority that only exists for one test.
pub struct TestCa {
    cert: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
}

impl std::fmt::Debug for TestCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestCa").finish_non_exhaustive()
    }
}

impl TestCa {
    /// A new CA named `common_name`, path length 0 like the Woven CA.
    pub fn new(common_name: &str) -> PkiResult<Self> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let cert = params.self_signed(&key)?.der().clone();
        Ok(Self {
            cert,
            issuer: Issuer::new(params, key),
        })
    }

    /// The CA certificate, DER.
    pub fn cert(&self) -> &CertificateDer<'static> {
        &self.cert
    }

    fn issue(
        &self,
        common_name: &str,
        dns_names: &[&str],
        usage: ExtendedKeyUsagePurpose,
    ) -> PkiResult<Leaf> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let cert = leaf_params(common_name, dns_names, usage)?.signed_by(&key, &self.issuer)?;
        Ok(Leaf {
            cert: cert.der().clone(),
            key: key.serialize_der(),
        })
    }

    /// A client certificate naming `common_name`, for client authentication only.
    pub fn client(&self, common_name: &str) -> PkiResult<Leaf> {
        self.issue(common_name, &[], ExtendedKeyUsagePurpose::ClientAuth)
    }

    /// A server certificate for `dns_names`, for server authentication only.
    pub fn server(&self, dns_names: &[&str]) -> PkiResult<Leaf> {
        let name = dns_names.first().copied().unwrap_or("server");
        self.issue(name, dns_names, ExtendedKeyUsagePurpose::ServerAuth)
    }
}
