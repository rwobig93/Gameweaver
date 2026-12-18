//! Windows KEK storage through `gw_common::dpapi`: DPAPI in machine scope plus an ACL that
//! admits only `SYSTEM`, `Administrators` and the creating account.
//!
//! Machine scope lets any account on the host decrypt the blob, so the ACL is what keeps
//! other local users out; the blob is useless on another machine or in a copied backup.

use std::path::Path;

use gw_common::dpapi::{self, Scope};

use super::kek::{KekError, KeyMaterial};

/// Application entropy passed to DPAPI so blobs made by other programs are not accepted.
const ENTROPY: &[u8] = b"gameweaver/kek/v1";

/// Read and unprotect a `.dpapi` KEK file.
pub(super) fn read(path: &Path) -> Result<KeyMaterial, KekError> {
    let read_err = |reason: String| KekError::Read {
        path: path.to_path_buf(),
        reason,
    };
    let blob = std::fs::read(path).map_err(|e| read_err(e.to_string()))?;
    let plain = dpapi::unprotect(&blob, ENTROPY)
        .map_err(|e| read_err(format!("DPAPI could not decrypt it ({e})")))?;
    KeyMaterial::from_bytes(&plain).ok_or_else(|| KekError::Format {
        path: path.to_path_buf(),
    })
}

/// Protect the key bytes for a `.dpapi` file.
pub(super) fn protect(material: &KeyMaterial) -> Result<Vec<u8>, KekError> {
    dpapi::protect(material.as_bytes(), ENTROPY, Scope::LocalMachine).map_err(|_| KekError::Init)
}

/// Apply the owner-and-administrators ACL to a new KEK file.
pub(super) fn restrict(path: &Path) -> std::io::Result<()> {
    dpapi::restrict_to_owner_and_admins(path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::super::kek;

    #[test]
    fn dpapi_kek_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kek.dpapi");
        let generated = kek::generate(&path).unwrap();
        let blob = std::fs::read(&path).unwrap();
        assert_ne!(
            blob.len(),
            kek::KEY_LEN,
            "the file holds a DPAPI blob, not raw key bytes"
        );
        assert_eq!(kek::load(&path).unwrap().id(), generated.id());
    }

    #[test]
    fn foreign_dpapi_blob_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kek.dpapi");
        let blob = gw_common::dpapi::protect(
            &[7; kek::KEY_LEN],
            b"other-app",
            gw_common::dpapi::Scope::LocalMachine,
        )
        .unwrap();
        std::fs::write(&path, blob).unwrap();
        assert!(matches!(kek::load(&path), Err(kek::KekError::Read { .. })));
    }
}
