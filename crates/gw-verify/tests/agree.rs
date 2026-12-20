//! `gw-verify` and `gw-update` reach the same verdict and signer on every signed fixture,
//! including tampered copies.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../gw-update/tests/fixtures")
}

fn signed_fixtures(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(signed_fixtures(&path));
        } else if path
            .with_file_name(format!(
                "{}.minisig2",
                path.file_name().unwrap().to_string_lossy()
            ))
            .is_file()
        {
            found.push(path);
        }
    }
    found
}

fn verdicts(content: &[u8], signature: &[u8]) -> (Option<String>, Option<String>) {
    let keys = gw_verify::embedded_keys().unwrap();
    let checker = gw_verify::signer(&keys, content, signature);
    let library = gw_update::signer_of(content, signature, &BTreeSet::new())
        .ok()
        .map(|id| id.to_string());
    (checker, library)
}

#[test]
fn both_verifiers_agree_on_every_fixture() {
    let files = signed_fixtures(&fixtures());
    assert!(files.len() >= 8, "{files:?}");
    let mut valid = 0;
    for file in files {
        let content = std::fs::read(&file).unwrap();
        let sig_path = format!("{}.minisig2", file.display());
        let signature = std::fs::read(&sig_path).unwrap();

        let (checker, library) = verdicts(&content, &signature);
        assert_eq!(checker, library, "{}", file.display());
        valid += usize::from(checker.is_some());

        let mut tampered = content.clone();
        tampered[0] ^= 0x20;
        let (checker, library) = verdicts(&tampered, &signature);
        assert_eq!((checker, library), (None, None), "{}", file.display());
    }
    // Every fixture except the foreign-key manifest is signed by an embedded test key.
    assert!(valid >= 7, "{valid}");
}
