#![no_main]

use std::collections::BTreeSet;

use gw_update::keys::{KeySlot, ReleaseKey};
use gw_update::{
    KeyStatement, Purpose, TrustState, Version, verify, verify_bundle, verify_for_display,
    verify_key_statement,
};
use libfuzzer_sys::fuzz_target;

// The input is signed content, then a NUL, then a signature. Nothing the fuzzer builds can be
// signed by a release key, so every verification must fail without panicking.
fuzz_target!(|data: &[u8]| {
    let (content, signature) =
        data.split_at(data.iter().position(|b| *b == 0).unwrap_or(data.len()));
    let signature = signature.get(1..).unwrap_or_default();
    let trust = TrustState::default();
    let installed = Version::new(0, 0, 1);
    assert!(verify(content, signature, &installed, &trust, Purpose::WovenUpdate).is_err());
    assert!(verify_for_display(content, signature, &trust, Purpose::WovenUpdate).is_err());
    assert!(verify_bundle(content, signature, &installed, &BTreeSet::new()).is_err());
    assert!(verify_key_statement(content, signature, &trust).is_err());
    let _ = serde_json::from_slice::<KeyStatement>(content);
    if let Ok(text) = std::str::from_utf8(content) {
        for slot in [KeySlot::Current, KeySlot::Next] {
            let _ = ReleaseKey::parse(slot, text);
        }
    }
});
