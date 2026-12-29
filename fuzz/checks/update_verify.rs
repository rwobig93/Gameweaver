use std::collections::BTreeSet;

use gw_update::keys::{KeySlot, ReleaseKey};
use gw_update::{
    KeyRing, KeyStatement, Purpose, TrustState, Version, verify, verify_bundle, verify_for_display,
    verify_key_statement,
};

/// The input is signed content, then a NUL, then a signature. Nothing the fuzzer builds can be
/// signed by a release key, so every verification must fail without panicking. A build that trusts
/// the test keys instead accepts the signed seeds, but no content that differs from what was signed.
pub fn check(data: &[u8]) {
    let (content, signature) =
        data.split_at(data.iter().position(|b| *b == 0).unwrap_or(data.len()));
    let signature = signature.get(1..).unwrap_or_default();
    let changed = [content, b" "].concat();
    assert_untrusted(&changed, signature);
    if trusts_release_keys() {
        assert_untrusted(content, signature);
    }
    let _ = serde_json::from_slice::<KeyStatement>(content);
    if let Ok(text) = std::str::from_utf8(content) {
        for slot in [KeySlot::Current, KeySlot::Next] {
            let _ = ReleaseKey::parse(slot, text);
        }
    }
}

fn assert_untrusted(content: &[u8], signature: &[u8]) {
    let trust = TrustState::default();
    let installed = Version::new(0, 0, 1);
    assert!(verify(content, signature, &installed, &trust, Purpose::WovenUpdate).is_err());
    assert!(verify_for_display(content, signature, &trust, Purpose::WovenUpdate).is_err());
    assert!(verify_bundle(content, signature, &installed, &BTreeSet::new()).is_err());
    assert!(verify_key_statement(content, signature, &trust).is_err());
}

fn trusts_release_keys() -> bool {
    let ids = |ring: &KeyRing| ring.keys().iter().map(ReleaseKey::id).collect::<Vec<_>>();
    let release = KeyRing::release().expect("release keys");
    ids(KeyRing::embedded().expect("embedded keys")) == ids(&release)
}
