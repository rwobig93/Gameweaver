//! AES-256-GCM for the KEK and the data keys, with every key and nonce drawn from the
//! operating system generator through `getrandom`.
//!
//! aws-lc-rs only runs the cipher here; its own random generator is not used. aws-lc keeps a
//! per-thread DRBG that is zeroized at process exit, and on Windows a thread that still draws
//! from it while the process exits makes aws-lc abort the whole process
//! (`STATUS_STACK_BUFFER_OVERRUN`). The OS generator has no such shutdown state.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

use super::kek::KeyMaterial;

/// Fill `dest` from the operating system generator.
pub(crate) fn fill_random(dest: &mut [u8]) -> Result<(), getrandom::Error> {
    getrandom::fill(dest)
}

/// An AES-256-GCM key that picks a fresh random 96-bit nonce for every seal.
///
/// Random nonces stay unique only while a key seals well under 2^32 values (NIST SP 800-38D),
/// so each data key seals one value and the KEK wraps one data key per stored secret.
pub(crate) struct AeadKey(LessSafeKey);

impl AeadKey {
    /// Key from 32 bytes of key material.
    pub(crate) fn new(material: &KeyMaterial) -> Option<Self> {
        let key = UnboundKey::new(&AES_256_GCM, material.as_bytes()).ok()?;
        Some(Self(LessSafeKey::new(key)))
    }

    /// Encrypt `buf` in place and append the tag; returns the nonce that was used.
    pub(crate) fn seal(&self, aad: &[u8], buf: &mut Vec<u8>) -> Option<[u8; NONCE_LEN]> {
        let mut nonce = [0_u8; NONCE_LEN];
        fill_random(&mut nonce).ok()?;
        self.0
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad), buf)
            .ok()?;
        Some(nonce)
    }

    /// Decrypt `buf` (ciphertext with the tag appended) in place; returns the plaintext.
    pub(crate) fn open<'a>(
        &self,
        nonce: &[u8],
        aad: &[u8],
        buf: &'a mut [u8],
    ) -> Option<&'a mut [u8]> {
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        self.0.open_in_place(nonce, Aad::from(aad), buf).ok()
    }

    /// Length of the authentication tag appended by [`AeadKey::seal`].
    pub(crate) fn tag_len() -> usize {
        AES_256_GCM.tag_len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn seal_uses_a_fresh_nonce_and_opens_only_with_the_same_aad() {
        let key = AeadKey::new(&KeyMaterial::generate().unwrap()).unwrap();
        let mut a = b"payload".to_vec();
        let mut b = b"payload".to_vec();
        let nonce_a = key.seal(b"aad", &mut a).unwrap();
        let nonce_b = key.seal(b"aad", &mut b).unwrap();
        assert_ne!(nonce_a, nonce_b);
        assert_ne!(a, b);
        assert_eq!(a.len(), b"payload".len() + AeadKey::tag_len());

        let mut wrong_aad = a.clone();
        assert!(key.open(&nonce_a, b"other", &mut wrong_aad).is_none());
        assert!(key.open(&nonce_a[..8], b"aad", &mut a.clone()).is_none());
        assert_eq!(key.open(&nonce_a, b"aad", &mut a).unwrap(), b"payload");
    }
}
