//! The keys a copy of the game catalog may be signed with.
//!
//! The catalog has keys of its own: a release key signs no catalog and a catalog key signs no
//! release. Both public halves are embedded; the next key takes over after a rotation. There is
//! no build that swaps them, and only tests can build a set of other keys.

use gw_update::keys::{KeyRing, KeySlot, ReleaseKey};

use crate::catalog::upstream_job::{MinisignKey, SignatureError};

const CURRENT: &str = include_str!("../../../../../keys/catalog-signing.pub");
const NEXT: &str = include_str!("../../../../../keys/catalog-signing-next.pub");

/// One accepted key.
#[derive(Debug, Clone)]
struct CatalogKey {
    id: String,
    key: MinisignKey,
}

impl CatalogKey {
    fn parse(text: &str) -> Result<Self, String> {
        let key = MinisignKey::parse(text)?;
        // Key ids are stored the same way in every minisign key.
        let id = ReleaseKey::parse(KeySlot::Current, text)
            .map_err(|_| "must be a minisign public key".to_owned())?
            .id();
        let releases = KeyRing::release().map_err(|e| e.to_string())?;
        if releases.get(id).is_some() {
            return Err("is a key for releases, which signs no catalog".into());
        }
        Ok(Self {
            id: id.to_string(),
            key,
        })
    }
}

/// Who signed a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    /// Id of the key, 16 hex digits.
    pub key_id: String,
    /// Place of the key in its set. Once content of a later key was accepted, an earlier one is
    /// retired.
    pub rank: usize,
}

/// The keys one source may use, the oldest first.
#[derive(Debug, Clone)]
pub struct CatalogKeys(Vec<CatalogKey>);

impl CatalogKeys {
    fn parse(files: &[&str]) -> Result<Self, String> {
        let keys = files
            .iter()
            .map(|text| CatalogKey::parse(text))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self(keys))
    }

    /// The keys of the public catalog.
    pub fn embedded() -> Result<Self, String> {
        Self::parse(&[CURRENT, NEXT])
    }

    /// The key an admin set for a custom source.
    pub fn custom(text: &str) -> Result<Self, String> {
        Self::parse(&[text])
    }

    /// Other keys in place of the embedded ones.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(files: &[&str]) -> Result<Self, String> {
        Self::parse(files)
    }

    /// The place of the key `id`, when it is one of these.
    pub fn rank(&self, id: &str) -> Option<usize> {
        self.0.iter().position(|k| k.id == id)
    }

    /// Check the detached signature of `message` and tell which key made it.
    pub fn verify(&self, message: &[u8], signature_file: &str) -> Result<Signer, SignatureError> {
        let mut refused = SignatureError::another_key();
        for (rank, key) in self.0.iter().enumerate() {
            match key.key.verify(message, signature_file) {
                Ok(()) => {
                    return Ok(Signer {
                        key_id: key.id.clone(),
                        rank,
                    });
                }
                Err(error) if error != SignatureError::another_key() => refused = error,
                Err(_) => {}
            }
        }
        Err(refused)
    }
}

/// Accept an empty value or a minisign public key that signs no releases.
pub fn check_custom_key(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Ok(());
    }
    CatalogKeys::custom(value).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = include_str!("../../../../../keys/release-signing.pub");
    const RELEASE_NEXT: &str = include_str!("../../../../../keys/release-signing-next.pub");

    #[test]
    fn the_embedded_keys_are_the_ones_of_the_catalog() {
        let keys = CatalogKeys::embedded().unwrap();
        assert_eq!(keys.rank("C214C934C3FEDC6F"), Some(0));
        assert_eq!(keys.rank("E780EB4187C6DF6E"), Some(1));
        assert_eq!(keys.0.len(), 2);
    }

    #[test]
    fn release_keys_and_catalog_keys_do_not_mix() {
        let releases = KeyRing::release().unwrap();
        for key in CatalogKeys::embedded().unwrap().0 {
            assert!(
                releases.get(key.id.parse().unwrap()).is_none(),
                "{}",
                key.id
            );
        }
        for text in [RELEASE, RELEASE_NEXT] {
            assert!(CatalogKeys::custom(text).is_err());
            assert!(check_custom_key(text).is_err());
        }
        assert!(check_custom_key("").is_ok());
        assert!(check_custom_key(CURRENT).is_ok());
        assert!(check_custom_key("not a key").is_err());
    }
}
