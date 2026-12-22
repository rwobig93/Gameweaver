//! Property tests of the update inputs an attacker controls: manifest and `keys.json` bytes,
//! signatures and key files. The parser accepts only schema-valid manifests whose artifacts
//! are safe, and nothing but a signature by an embedded key makes any input trusted.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use gw_update::fuzzing::parse_manifest;
use gw_update::keys::{KeySlot, ReleaseKey};
use gw_update::{
    KeyStatement, Manifest, Purpose, Scope, TrustState, Version, verify, verify_bundle,
    verify_for_display, verify_key_statement,
};
use proptest::prelude::*;

fn fixture(rel: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Everything a parsed manifest promises about its artifacts, checked without the parser's own
/// helpers.
fn assert_safe(manifest: &Manifest) -> Result<(), TestCaseError> {
    prop_assert!(
        manifest
            .min_version_allowed()
            .cmp_precedence(manifest.version())
            .is_le()
    );
    prop_assert!(manifest.entries().count() > 0);
    for (_, artifact) in manifest.entries() {
        prop_assert_eq!(artifact.sha256().len(), 64);
        prop_assert!(
            artifact
                .sha256()
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        prop_assert!(artifact.size() > 0);
        let name = artifact.file_name();
        prop_assert!(!name.is_empty() && !name.starts_with('.') && !name.ends_with('.'));
        prop_assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b)),
            "{name:?}"
        );
        match manifest.scope() {
            Scope::Release => {
                prop_assert!(artifact.url().starts_with("https://"));
                prop_assert!(!artifact.url().contains(['\\', '@', ' ', '?', '#']));
                prop_assert!(artifact.url().ends_with(name));
            }
            Scope::WovenBundle => prop_assert_eq!(artifact.url(), name),
        }
    }
    Ok(())
}

/// A valid manifest with a few bytes flipped, removed or inserted.
fn mutated(rel: &'static str) -> impl Strategy<Value = Vec<u8>> {
    let base = fixture(rel);
    let len = base.len();
    proptest::collection::vec((0..len, any::<u8>(), 0_u8..3), 1..6).prop_map(move |edits| {
        let mut bytes = base.clone();
        for (at, byte, kind) in edits {
            let at = at.min(bytes.len().saturating_sub(1));
            match kind {
                0 => bytes[at] = byte,
                1 => {
                    bytes.remove(at);
                }
                _ => bytes.insert(at, byte),
            }
        }
        bytes
    })
}

/// A valid manifest with one string value replaced by something hostile.
fn rewritten(rel: &'static str) -> impl Strategy<Value = Vec<u8>> {
    let base: serde_json::Value = serde_json::from_slice(&fixture(rel)).unwrap();
    let hostile = prop_oneof![
        "\\PC{0,40}",
        Just("http://example.invalid/a.tar.gz".to_owned()),
        Just("https://example.invalid/../a.tar.gz".to_owned()),
        Just("https://example.invalid/a/..%2fb.tar.gz".to_owned()),
        Just("https://user@example.invalid/a.tar.gz".to_owned()),
        Just("https://example.invalid\\a.tar.gz".to_owned()),
        Just("https://example.invalid/a b.tar.gz".to_owned()),
        Just("https://example.invalid/.hidden".to_owned()),
        Just("../../etc/passwd".to_owned()),
        Just("0".repeat(64)),
        Just("F".repeat(64)),
        Just("999.0.0".to_owned()),
    ];
    (any::<prop::sample::Index>(), hostile, any::<bool>()).prop_map(
        move |(pick, text, as_number)| {
            let mut doc = base.clone();
            let mut strings = Vec::new();
            collect_strings(&mut doc, &mut strings);
            let target = strings[pick.index(strings.len())].clone();
            replace(&mut doc, &target, &text, as_number);
            serde_json::to_vec(&doc).unwrap()
        },
    )
}

fn collect_strings(value: &mut serde_json::Value, out: &mut Vec<Vec<String>>) {
    fn walk(value: &serde_json::Value, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    path.push(k.clone());
                    walk(v, path, out);
                    path.pop();
                }
            }
            serde_json::Value::String(_) | serde_json::Value::Number(_) => out.push(path.clone()),
            _ => {}
        }
    }
    walk(value, &mut Vec::new(), out);
}

fn replace(doc: &mut serde_json::Value, path: &[String], text: &str, as_number: bool) {
    let mut current = doc;
    for key in path {
        current = current.get_mut(key).unwrap();
    }
    *current = if as_number {
        serde_json::json!(text.len() as u64)
    } else {
        serde_json::Value::String(text.to_owned())
    };
}

const RELEASES: [&str; 2] = [
    "manifests/release-1.3.0.json",
    "manifests/woven-bundle-1.3.0.json",
];

proptest! {
    #[test]
    fn arbitrary_bytes_never_panic_and_parsed_manifests_are_safe(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        if let Ok(manifest) = parse_manifest(&bytes) {
            assert_safe(&manifest)?;
        }
    }

    #[test]
    fn mutated_manifests_are_refused_or_safe(bytes in prop_oneof![mutated(RELEASES[0]), mutated(RELEASES[1])]) {
        if let Ok(manifest) = parse_manifest(&bytes) {
            assert_safe(&manifest)?;
        }
    }

    #[test]
    fn rewritten_fields_are_refused_or_safe(bytes in prop_oneof![rewritten(RELEASES[0]), rewritten(RELEASES[1])]) {
        if let Ok(manifest) = parse_manifest(&bytes) {
            assert_safe(&manifest)?;
        }
    }

    #[test]
    fn unsigned_or_wrongly_signed_input_is_never_trusted(
        content in proptest::collection::vec(any::<u8>(), 0..256),
        signature in prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..256),
            "(untrusted comment: [a-z ]{0,20}\n)?[A-Za-z0-9+/=]{0,200}(\ntrusted comment: [a-z ]{0,20}\n[A-Za-z0-9+/=]{0,200})?".prop_map(String::into_bytes),
        ],
    ) {
        let trust = TrustState::default();
        let installed = Version::new(0, 0, 1);
        prop_assert!(verify(&content, &signature, &installed, &trust, Purpose::WovenUpdate).is_err());
        prop_assert!(verify_for_display(&content, &signature, &trust, Purpose::WovenUpdate).is_err());
        prop_assert!(verify_bundle(&content, &signature, &installed, &BTreeSet::new()).is_err());
        prop_assert!(verify_key_statement(&content, &signature, &trust).is_err());
    }

    #[test]
    fn a_signed_manifest_with_any_byte_changed_is_refused(
        rel in proptest::sample::select(&["manifests/release-1.3.0.json", "manifests/release-1.4.0-next.json"][..]),
        at in any::<prop::sample::Index>(),
        change in 1_u8..=255,
    ) {
        let (mut content, signature) = (fixture(rel), fixture(&format!("{rel}.minisig2")));
        let trust = TrustState::default();
        let installed = Version::new(0, 0, 1);
        prop_assert!(verify(&content, &signature, &installed, &trust, Purpose::ServerSelfUpdate).is_ok());
        let at = at.index(content.len());
        content[at] ^= change;
        prop_assert!(verify(&content, &signature, &installed, &trust, Purpose::ServerSelfUpdate).is_err());
        prop_assert!(verify_for_display(&content, &signature, &trust, Purpose::ServerSelfUpdate).is_err());
    }

    #[test]
    fn version_policy_matches_its_rules(major in 0_u64..5, minor in 0_u64..6, patch in 0_u64..4) {
        let installed = Version::new(major, minor, patch);
        let trust = TrustState::default();
        for (rel, version) in [("manifests/release-1.3.0.json", Version::new(1, 3, 0)), ("manifests/release-3.0.0.json", Version::new(3, 0, 0))] {
            let (content, signature) = (fixture(rel), fixture(&format!("{rel}.minisig2")));
            let outcome = verify(&content, &signature, &installed, &trust, Purpose::ServerSelfUpdate);
            let accepted = version > installed && version.major <= installed.major + 1;
            prop_assert_eq!(outcome.is_ok(), accepted, "{} over {}", version, installed);
        }
    }

    #[test]
    fn key_statements_and_key_files_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..256), text in "\\PC{0,200}") {
        let _ = serde_json::from_slice::<KeyStatement>(&bytes);
        for slot in [KeySlot::Current, KeySlot::Next] {
            let _ = ReleaseKey::parse(slot, &text);
        }
    }
}
