//! Envelope encryption of one secret value.
//!
//! Each seal draws a fresh 256-bit data key (DEK) and encrypts the value with AES-256-GCM
//! under it; the DEK is then wrapped by the KEK. Both encryptions use random 96-bit nonces,
//! and a DEK encrypts exactly one value, so a nonce is never reused under a key. The
//! additional authenticated data binds the value to its owning table, row and column, so a
//! sealed value copied to another row fails to open.

use std::fmt;

use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use aws_lc_rs::digest;
use secrecy::SecretString;
use zeroize::Zeroizing;

use super::kek::{Kek, KeyMaterial};

const AAD_DOMAIN: &[u8] = b"gameweaver/secret/v1";

/// Failure to seal or open a secret. Messages never contain plaintext or ciphertext.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    /// The system random generator or the cipher failed while sealing.
    #[error("the secret could not be encrypted")]
    Seal,
    /// Authentication failed: wrong key, wrong owner or tampered data.
    #[error("the secret could not be decrypted: wrong key, wrong owner or tampered data")]
    Open,
    /// The secret was sealed for a different table, row or column.
    #[error("the secret belongs to a different row or column")]
    BindingMismatch,
    /// The secret is wrapped by another key-encryption key.
    #[error(
        "the secret is wrapped by key {found}, but the loaded key-encryption key is {expected}"
    )]
    KeyMismatch {
        /// Id of the loaded KEK.
        expected: String,
        /// Id stored with the secret.
        found: String,
    },
    /// A stored field has the wrong size or the plaintext is not UTF-8.
    #[error("the stored secret is malformed ({0})")]
    Malformed(&'static str),
}

/// The owner a secret is bound to: table, row id and column of the referencing row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretBinding<'a> {
    /// Table of the owning row.
    pub table: &'a str,
    /// Id of the owning row.
    pub row_id: &'a str,
    /// Column of the owning row that references the secret.
    pub column: &'a str,
}

impl<'a> SecretBinding<'a> {
    /// Binding for `table.column` of row `row_id`.
    pub fn new(table: &'a str, row_id: &'a str, column: &'a str) -> Self {
        Self {
            table,
            row_id,
            column,
        }
    }

    /// Length-prefixed encoding, so no two different bindings share an encoding.
    fn aad(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            AAD_DOMAIN.len() + 12 + self.table.len() + self.row_id.len() + self.column.len(),
        );
        out.extend_from_slice(AAD_DOMAIN);
        for part in [self.table, self.row_id, self.column] {
            let len = u32::try_from(part.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(part.as_bytes());
        }
        out
    }

    /// SHA-256 of the additional authenticated data.
    pub fn aad_hash(&self) -> Vec<u8> {
        digest::digest(&digest::SHA256, &self.aad())
            .as_ref()
            .to_vec()
    }
}

/// A sealed secret: the stored form of one value.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedSecret {
    /// Id of the KEK that wrapped the data key.
    pub key_id: String,
    /// `nonce || encrypted DEK || tag`.
    pub wrapped_dek: Vec<u8>,
    /// Nonce of the value encryption.
    pub nonce: Vec<u8>,
    /// Encrypted value with the tag appended.
    pub ciphertext: Vec<u8>,
    /// SHA-256 of the binding's additional authenticated data.
    pub aad_hash: Vec<u8>,
}

impl fmt::Debug for SealedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedSecret")
            .field("key_id", &self.key_id)
            .field("material", &"[redacted]")
            .finish_non_exhaustive()
    }
}

/// Encrypt `plaintext` for `binding` under a fresh data key wrapped by `kek`.
pub fn seal(
    kek: &Kek,
    binding: &SecretBinding<'_>,
    plaintext: &str,
) -> Result<SealedSecret, CryptoError> {
    let aad = binding.aad();
    let aad_hash = digest::digest(&digest::SHA256, &aad).as_ref().to_vec();
    let dek = KeyMaterial::generate().map_err(|_| CryptoError::Seal)?;
    let data_key =
        RandomizedNonceKey::new(&AES_256_GCM, dek.as_bytes()).map_err(|_| CryptoError::Seal)?;
    let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + AES_256_GCM.tag_len()));
    buf.extend_from_slice(plaintext.as_bytes());
    let nonce = data_key
        .seal_in_place_append_tag(Aad::from(&aad), &mut *buf)
        .map_err(|_| CryptoError::Seal)?;
    let wrapped_dek = kek.wrap(&dek, &aad_hash).ok_or(CryptoError::Seal)?;
    Ok(SealedSecret {
        key_id: kek.id().to_owned(),
        wrapped_dek,
        nonce: nonce.as_ref().to_vec(),
        ciphertext: buf.to_vec(),
        aad_hash,
    })
}

/// Decrypt `sealed`, checking it was sealed for `binding` under `kek`.
pub fn open(
    kek: &Kek,
    binding: &SecretBinding<'_>,
    sealed: &SealedSecret,
) -> Result<SecretString, CryptoError> {
    if sealed.key_id != kek.id() {
        return Err(CryptoError::KeyMismatch {
            expected: kek.id().to_owned(),
            found: sealed.key_id.clone(),
        });
    }
    let aad = binding.aad();
    if digest::digest(&digest::SHA256, &aad).as_ref() != sealed.aad_hash.as_slice() {
        return Err(CryptoError::BindingMismatch);
    }
    let dek = kek
        .unwrap(&sealed.wrapped_dek, &sealed.aad_hash)
        .ok_or(CryptoError::Open)?;
    if sealed.nonce.len() != NONCE_LEN {
        return Err(CryptoError::Malformed("nonce length"));
    }
    let nonce = Nonce::try_assume_unique_for_key(&sealed.nonce)
        .map_err(|_| CryptoError::Malformed("nonce length"))?;
    let data_key =
        RandomizedNonceKey::new(&AES_256_GCM, dek.as_bytes()).map_err(|_| CryptoError::Open)?;
    let mut buf = Zeroizing::new(sealed.ciphertext.clone());
    let plain = data_key
        .open_in_place(nonce, Aad::from(&aad), &mut buf)
        .map_err(|_| CryptoError::Open)?;
    let text = std::str::from_utf8(plain).map_err(|_| CryptoError::Malformed("not UTF-8"))?;
    Ok(SecretString::from(text))
}

/// Rewrap the data key of `sealed` from `current` to `next`; the value is not decrypted.
pub fn rewrap(
    current: &Kek,
    next: &Kek,
    sealed: &SealedSecret,
) -> Result<SealedSecret, CryptoError> {
    if sealed.key_id != current.id() {
        return Err(CryptoError::KeyMismatch {
            expected: current.id().to_owned(),
            found: sealed.key_id.clone(),
        });
    }
    let dek = current
        .unwrap(&sealed.wrapped_dek, &sealed.aad_hash)
        .ok_or(CryptoError::Open)?;
    let wrapped_dek = next.wrap(&dek, &sealed.aad_hash).ok_or(CryptoError::Seal)?;
    Ok(SealedSecret {
        key_id: next.id().to_owned(),
        wrapped_dek,
        ..sealed.clone()
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use secrecy::ExposeSecret;

    use super::*;

    fn kek() -> Kek {
        Kek::new(&KeyMaterial::generate().unwrap()).unwrap()
    }

    fn value() -> String {
        format!("value-{}", uuid::Uuid::new_v4())
    }

    #[test]
    fn seal_and_open_round_trip() {
        let kek = kek();
        let binding = SecretBinding::new("servers", "row-1", "rcon_password");
        let plain = value();
        let sealed = seal(&kek, &binding, &plain).unwrap();
        assert_eq!(sealed.key_id, kek.id());
        assert_eq!(sealed.nonce.len(), NONCE_LEN);
        assert!(
            !sealed
                .ciphertext
                .windows(plain.len())
                .any(|w| w == plain.as_bytes())
        );
        assert_eq!(
            open(&kek, &binding, &sealed).unwrap().expose_secret(),
            plain
        );
        assert_eq!(
            open(&kek, &binding, &seal(&kek, &binding, "").unwrap())
                .unwrap()
                .expose_secret(),
            ""
        );
    }

    #[test]
    fn every_seal_uses_a_fresh_key_and_nonce() {
        let kek = kek();
        let binding = SecretBinding::new("t", "r", "c");
        let a = seal(&kek, &binding, "same").unwrap();
        let b = seal(&kek, &binding, "same").unwrap();
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.wrapped_dek, b.wrapped_dek);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    #[test]
    fn tampered_ciphertext_fails() {
        let kek = kek();
        let binding = SecretBinding::new("servers", "row-1", "rcon_password");
        let mut sealed = seal(&kek, &binding, &value()).unwrap();
        sealed.ciphertext[0] ^= 0x01;
        assert!(matches!(
            open(&kek, &binding, &sealed),
            Err(CryptoError::Open)
        ));

        let mut sealed = seal(&kek, &binding, &value()).unwrap();
        let last = sealed.wrapped_dek.len() - 1;
        sealed.wrapped_dek[last] ^= 0x01;
        assert!(matches!(
            open(&kek, &binding, &sealed),
            Err(CryptoError::Open)
        ));

        let mut sealed = seal(&kek, &binding, &value()).unwrap();
        sealed.nonce[0] ^= 0x01;
        assert!(matches!(
            open(&kek, &binding, &sealed),
            Err(CryptoError::Open)
        ));
    }

    #[test]
    fn different_row_id_fails_even_with_a_forged_aad_hash() {
        let kek = kek();
        let owner = SecretBinding::new("servers", "row-1", "rcon_password");
        let other = SecretBinding::new("servers", "row-2", "rcon_password");
        let sealed = seal(&kek, &owner, &value()).unwrap();
        assert!(matches!(
            open(&kek, &other, &sealed),
            Err(CryptoError::BindingMismatch)
        ));
        let forged = SealedSecret {
            aad_hash: other.aad_hash(),
            ..sealed.clone()
        };
        assert!(matches!(
            open(&kek, &other, &forged),
            Err(CryptoError::Open)
        ));
        let column = SecretBinding::new("servers", "row-1", "admin_password");
        assert!(open(&kek, &column, &sealed).is_err());
    }

    #[test]
    fn binding_encoding_is_unambiguous() {
        let a = SecretBinding::new("ab", "c", "d");
        let b = SecretBinding::new("a", "bc", "d");
        assert_ne!(a.aad_hash(), b.aad_hash());
    }

    #[test]
    fn wrong_kek_is_reported_as_key_mismatch() {
        let binding = SecretBinding::new("t", "r", "c");
        let sealed = seal(&kek(), &binding, "x").unwrap();
        assert!(matches!(
            open(&kek(), &binding, &sealed),
            Err(CryptoError::KeyMismatch { .. })
        ));
    }

    #[test]
    fn rewrap_changes_key_id_and_keeps_value() {
        let (old, new) = (kek(), kek());
        let binding = SecretBinding::new("t", "r", "c");
        let plain = value();
        let sealed = seal(&old, &binding, &plain).unwrap();
        let moved = rewrap(&old, &new, &sealed).unwrap();
        assert_eq!(moved.key_id, new.id());
        assert_ne!(moved.key_id, sealed.key_id);
        assert_eq!(moved.ciphertext, sealed.ciphertext);
        assert_eq!(open(&new, &binding, &moved).unwrap().expose_secret(), plain);
        assert!(open(&old, &binding, &moved).is_err());
        assert!(matches!(
            rewrap(&old, &new, &moved),
            Err(CryptoError::KeyMismatch { .. })
        ));
    }

    #[test]
    fn debug_is_redacted() {
        let sealed = seal(&kek(), &SecretBinding::new("t", "r", "c"), "x").unwrap();
        let text = format!("{sealed:?}");
        assert!(
            text.contains("[redacted]") && !text.contains("ciphertext"),
            "{text}"
        );
    }
}
