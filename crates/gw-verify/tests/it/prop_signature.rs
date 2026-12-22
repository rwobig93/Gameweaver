//! Property tests of the checker against hostile files and signatures: it accepts exactly what
//! the update library accepts, which is only a valid signature by an embedded key.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use proptest::prelude::*;

fn fixture(rel: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../gw-update/tests/fixtures")
            .join(rel),
    )
    .unwrap()
}

fn verdicts(content: &[u8], signature: &[u8]) -> (Option<String>, Option<String>) {
    let keys = gw_verify::embedded_keys().unwrap();
    let checker = gw_verify::signer(&keys, content, signature);
    let library = gw_update::signer_of(content, signature, &BTreeSet::new())
        .ok()
        .map(|id| id.to_string());
    (checker, library)
}

proptest! {
    #[test]
    fn arbitrary_input_is_never_accepted_by_either_verifier(
        content in proptest::collection::vec(any::<u8>(), 0..256),
        signature in prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..256),
            "(untrusted comment: [a-z ]{0,20}\n)?[A-Za-z0-9+/=]{0,200}(\ntrusted comment: [a-z ]{0,20}\n[A-Za-z0-9+/=]{0,200})?".prop_map(String::into_bytes),
        ],
    ) {
        prop_assert_eq!(verdicts(&content, &signature), (None, None));
    }

    #[test]
    fn a_signed_file_with_any_byte_changed_or_a_signature_byte_changed_is_refused(
        rel in proptest::sample::select(&["manifests/release-1.3.0.json", "manifests/release-1.4.0-next.json", "statements/revoke-current-by-next.json"][..]),
        at in any::<prop::sample::Index>(),
        change in 1_u8..=255,
        in_signature in any::<bool>(),
    ) {
        let mut content = fixture(rel);
        let mut signature = fixture(&format!("{rel}.minisig2"));
        let (checker, library) = verdicts(&content, &signature);
        prop_assert!(checker.is_some());
        prop_assert_eq!(&checker, &library);
        let target = if in_signature { &mut signature } else { &mut content };
        let at = at.index(target.len());
        target[at] ^= change;
        let (checker, library) = verdicts(&content, &signature);
        prop_assert_eq!(&checker, &library);
        // A change in the untrusted comment or the trailing newline does not touch what is signed.
        if !in_signature {
            prop_assert_eq!(checker, None);
        }
    }
}
