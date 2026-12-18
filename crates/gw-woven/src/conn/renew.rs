//! Client certificate renewal with key rotation.
//!
//! Once two thirds of the certificate's lifetime have passed (plus [`RENEW_MARGIN`], so the
//! server agrees it is due), Woven generates a new key, sends a CSR over the current mTLS
//! identity to `POST /woven/v1/renew` and stores the new certificate and CA bundle.
//!
//! The key and certificate are two files, so they are staged first (`client.key.new`,
//! `client.crt.new`) and then each moved into place with one rename. A crash between the two
//! renames leaves one new and one old file; [`recover`] finds the pair that belongs together
//! at the next start, so the host never ends up with a key that does not fit its certificate.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use gw_protocol::listener::{RENEW_PATH, RENEWAL_NOT_DUE, RenewRequest, RenewResponse};

use super::tls::{self, Validity};
use super::{ConnError, HttpError, Identity, ListenerHttp};
use crate::keystore::{IdentityFile, Keystore, SecretBytes};

/// Added to the two-thirds point so Woven's clock and the certificate's backdated start never
/// make it ask before the server agrees.
pub const RENEW_MARGIN: Duration = Duration::from_hours(1);

/// Held while identity files are swapped or read together, so a reader in this process never
/// sees a new key beside an old certificate.
static SWAP: Mutex<()> = Mutex::new(());

pub(super) fn swap_lock() -> MutexGuard<'static, ()> {
    SWAP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When the certificate with `validity` should be renewed.
pub fn due_at(validity: &Validity) -> SystemTime {
    validity.not_before + validity.lifetime() * 2 / 3 + RENEW_MARGIN
}

/// How a renewal ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Renewal {
    /// The new certificate and key are in place.
    Renewed {
        /// Validity of the new certificate.
        validity: Validity,
    },
    /// The server says it is too early; nothing changed.
    NotDue,
}

/// A renewal that failed; the current identity is untouched.
#[derive(Debug, thiserror::Error)]
pub enum RenewError {
    /// The identity or a file could not be used.
    #[error(transparent)]
    Conn(#[from] ConnError),
    /// The call to the server failed.
    #[error(transparent)]
    Http(#[from] HttpError),
}

impl From<crate::keystore::KeystoreError> for RenewError {
    fn from(error: crate::keystore::KeystoreError) -> Self {
        Self::Conn(error.into())
    }
}

impl From<tls::TlsError> for RenewError {
    fn from(error: tls::TlsError) -> Self {
        Self::Conn(error.into())
    }
}

/// Renew the client certificate of `identity` with a new key.
pub async fn renew(keystore: &Keystore, identity: &Identity) -> Result<Renewal, RenewError> {
    let server = identity.server.url()?;
    let fresh = tls::KeyAndCsr::generate()?;
    // Staged before the call, so a key that cannot be stored is found before the server
    // issues anything.
    keystore.write_staged(IdentityFile::ClientKey, fresh.key_pem().as_bytes())?;
    let outcome = async {
        let http = ListenerHttp::new(&server, identity.client_config()?)?;
        let request = RenewRequest {
            csr_pem: fresh.csr_pem().to_owned(),
        };
        match http.post::<_, RenewResponse>(RENEW_PATH, &request).await {
            Ok(response) => {
                store(keystore, &fresh, &response).map(|validity| Renewal::Renewed { validity })
            }
            Err(HttpError::Refused {
                status: 409, code, ..
            }) if code == RENEWAL_NOT_DUE => Ok(Renewal::NotDue),
            Err(error) => Err(error.into()),
        }
    }
    .await;
    if !matches!(outcome, Ok(Renewal::Renewed { .. })) {
        keystore.discard_staged(IdentityFile::ClientKey)?;
        keystore.discard_staged(IdentityFile::ClientCert)?;
    }
    outcome
}

fn store(
    keystore: &Keystore,
    fresh: &tls::KeyAndCsr,
    response: &RenewResponse,
) -> Result<Validity, RenewError> {
    let key = tls::key_from_pem(fresh.key_pem().as_bytes())?;
    let cert = tls::certs_from_pem(response.cert_pem.as_bytes())?
        .into_iter()
        .next()
        .ok_or_else(|| tls::TlsError::Certificate("the renewed certificate is missing".into()))?;
    let roots = tls::certs_from_pem(response.ca_bundle_pem.as_bytes())?;
    tls::check_client_cert(&cert, &key, &roots)?;
    let validity = Validity::of(&cert)?;
    keystore.write_staged(IdentityFile::ClientCert, response.cert_pem.as_bytes())?;
    let _swap = swap_lock();
    // The bundle goes first: during a CA rotation it carries both CAs, so the old and the new
    // certificate both chain to it whichever of them a crash leaves in place.
    keystore.write(IdentityFile::CaBundle, response.ca_bundle_pem.as_bytes())?;
    keystore.commit_staged(IdentityFile::ClientKey)?;
    keystore.commit_staged(IdentityFile::ClientCert)?;
    Ok(validity)
}

/// Finish or discard a swap a crash interrupted: keep whichever key and certificate belong
/// together, preferring the live pair, and remove the staged leftovers. Run once at start-up,
/// before any renewal or enrollment of this process stages files.
pub fn recover(keystore: &Keystore) -> Result<(), ConnError> {
    let _swap = swap_lock();
    let staged_key = keystore.read_staged(IdentityFile::ClientKey)?;
    let staged_cert = keystore.read_staged(IdentityFile::ClientCert)?;
    if staged_key.is_none() && staged_cert.is_none() {
        return Ok(());
    }
    let live_key = keystore.read(IdentityFile::ClientKey)?;
    let live_cert = keystore.read(IdentityFile::ClientCert)?;
    let (commit_key, commit_cert) = if pair(live_key.as_ref(), live_cert.as_ref()) {
        (false, false)
    } else if pair(staged_key.as_ref(), live_cert.as_ref()) {
        (true, false)
    } else if pair(live_key.as_ref(), staged_cert.as_ref()) {
        (false, true)
    } else if pair(staged_key.as_ref(), staged_cert.as_ref()) {
        (true, true)
    } else {
        tracing::warn!(
            "staged identity files fit neither the live key nor certificate; removing them"
        );
        (false, false)
    };
    if commit_key {
        keystore.commit_staged(IdentityFile::ClientKey)?;
    }
    if commit_cert {
        keystore.commit_staged(IdentityFile::ClientCert)?;
    }
    keystore.discard_staged(IdentityFile::ClientKey)?;
    keystore.discard_staged(IdentityFile::ClientCert)?;
    if commit_key || commit_cert {
        tracing::info!("finished a certificate renewal that was interrupted");
    }
    Ok(())
}

/// Whether `key` and `cert` are both present and the key belongs to the certificate.
fn pair(key: Option<&SecretBytes>, cert: Option<&SecretBytes>) -> bool {
    let (Some(key), Some(cert)) = (key, cert) else {
        return false;
    };
    let (Ok(key), Ok(certs)) = (
        tls::key_from_pem(key.expose()),
        tls::certs_from_pem(cert.expose()),
    ) else {
        return false;
    };
    certs
        .into_iter()
        .next()
        .is_some_and(|cert| tls::keys_match(&cert, &key))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;

    use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};

    use super::*;
    use crate::keystore::Principal;

    fn pem_pair() -> (String, String) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "host");
        let cert = params.self_signed(&key).unwrap();
        (key.serialize_pem(), cert.pem())
    }

    fn store_in(dir: &Path) -> Keystore {
        Keystore::new(dir.join("identity"), Principal::CurrentUser).unwrap()
    }

    fn live(store: &Keystore, file: IdentityFile) -> Vec<u8> {
        store.read(file).unwrap().unwrap().expose().to_vec()
    }

    #[test]
    fn due_time_is_two_thirds_plus_the_margin() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let validity = Validity {
            not_before: start,
            not_after: start + Duration::from_hours(90 * 24),
        };
        assert_eq!(
            due_at(&validity),
            start + Duration::from_hours(60 * 24) + RENEW_MARGIN
        );
    }

    #[test]
    fn an_interrupted_swap_is_finished_with_the_matching_pair() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let (old_key, old_cert) = pem_pair();
        let (new_key, new_cert) = pem_pair();

        // Crash after the key was committed, before the certificate.
        store
            .write(IdentityFile::ClientKey, new_key.as_bytes())
            .unwrap();
        store
            .write(IdentityFile::ClientCert, old_cert.as_bytes())
            .unwrap();
        store
            .write_staged(IdentityFile::ClientCert, new_cert.as_bytes())
            .unwrap();
        recover(&store).unwrap();
        assert_eq!(live(&store, IdentityFile::ClientCert), new_cert.as_bytes());
        assert!(
            store
                .read_staged(IdentityFile::ClientCert)
                .unwrap()
                .is_none()
        );

        // Crash with both staged: the staged pair wins over a broken live pair.
        store
            .write(IdentityFile::ClientKey, old_key.as_bytes())
            .unwrap();
        store
            .write_staged(IdentityFile::ClientKey, new_key.as_bytes())
            .unwrap();
        store
            .write_staged(IdentityFile::ClientCert, new_cert.as_bytes())
            .unwrap();
        recover(&store).unwrap();
        assert_eq!(live(&store, IdentityFile::ClientKey), new_key.as_bytes());
        assert_eq!(live(&store, IdentityFile::ClientCert), new_cert.as_bytes());
    }

    #[test]
    fn a_staged_key_without_its_certificate_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        let (key, cert) = pem_pair();
        let (orphan, _) = pem_pair();
        store
            .write(IdentityFile::ClientKey, key.as_bytes())
            .unwrap();
        store
            .write(IdentityFile::ClientCert, cert.as_bytes())
            .unwrap();
        store
            .write_staged(IdentityFile::ClientKey, orphan.as_bytes())
            .unwrap();
        recover(&store).unwrap();
        assert_eq!(live(&store, IdentityFile::ClientKey), key.as_bytes());
        assert!(
            store
                .read_staged(IdentityFile::ClientKey)
                .unwrap()
                .is_none()
        );
        // Nothing staged is a no-op.
        recover(&store).unwrap();
    }
}
