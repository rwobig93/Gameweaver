//! Signature and policy checks against fixtures signed by minisign 2.0.1 with test-only
//! SLH-DSA keys (current, next, and a foreign key that is never embedded).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use gw_update::verify::SignatureError;
use gw_update::{
    Component, InstallKind, KeyId, KeyRing, Purpose, Scope, Target, TrustState, Verified,
    VerifyError, Version, rollback_allowed, signer_of, verify, verify_bundle, verify_for_display,
    verify_key_statement,
};

const CURRENT: &str = "B5F2663E7EDC6CE1";
const NEXT: &str = "CD9AA4B0280336EE";
const FOREIGN: &str = "65D73062F5865142";

fn fixture(rel: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn signed(rel: &str) -> (Vec<u8>, Vec<u8>) {
    (fixture(rel), fixture(&format!("{rel}.minisig2")))
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn id(text: &str) -> KeyId {
    text.parse().unwrap()
}

fn verify_release(
    rel: &str,
    installed: &str,
    trust: &TrustState,
) -> Result<Verified<gw_update::Manifest>, VerifyError> {
    let (m, s) = signed(rel);
    verify(&m, &s, &v(installed), trust, Purpose::ServerSelfUpdate)
}

/// A trust state that has seen and recorded `rel` (signed by the key in its signature).
fn trust_after(rels: &[(&str, &str)]) -> TrustState {
    let mut trust = TrustState::default();
    for (rel, installed) in rels {
        let verified = verify_release(rel, installed, &trust).unwrap();
        trust.record(&verified);
    }
    trust
}

#[test]
fn embedded_test_keys_are_current_and_next() {
    let ring = KeyRing::embedded().unwrap();
    let ids: Vec<String> = ring.keys().iter().map(|k| k.id().to_string()).collect();
    assert_eq!(ids, [CURRENT, NEXT]);
}

#[test]
fn valid_fixture_verifies_and_reports_its_signer() {
    let verified = verify_release(
        "manifests/release-1.3.0.json",
        "1.2.0",
        &TrustState::default(),
    )
    .unwrap();
    assert_eq!(verified.signer(), id(CURRENT));
    let m = verified.get();
    assert_eq!(m.version(), &v("1.3.0"));
    assert_eq!(m.scope(), Scope::Release);
    assert!(
        m.artifact_for(Component::Woven, InstallKind::Deb, Target::X86_64LinuxMusl)
            .is_some()
    );

    let verified = verify_release(
        "manifests/release-1.4.0-next.json",
        "1.2.0",
        &TrustState::default(),
    )
    .unwrap();
    assert_eq!(verified.signer(), id(NEXT));
}

#[test]
fn tampered_manifest_or_signature_fails() {
    let (mut m, s) = signed("manifests/release-1.3.0.json");
    let at = m.iter().position(|&b| b == b'3').unwrap();
    m[at] = b'4';
    let err = verify(
        &m,
        &s,
        &v("1.2.0"),
        &TrustState::default(),
        Purpose::ServerSelfUpdate,
    )
    .unwrap_err();
    assert_eq!(err, VerifyError::Signature(SignatureError::Invalid));

    let (m, s) = signed("manifests/release-1.3.0.json");
    let mut text = String::from_utf8(s).unwrap();
    let line_start = text.find('\n').unwrap() + 1;
    // Flip a base64 character in the signature body, past the algorithm and key ID.
    let pos = line_start + 200;
    let replacement = if &text[pos..=pos] == "A" { "B" } else { "A" };
    text.replace_range(pos..=pos, replacement);
    let err = verify(
        &m,
        text.as_bytes(),
        &v("1.2.0"),
        &TrustState::default(),
        Purpose::ServerSelfUpdate,
    )
    .unwrap_err();
    assert_eq!(err, VerifyError::Signature(SignatureError::Invalid));

    let err = verify(
        &m,
        b"not a signature",
        &v("1.2.0"),
        &TrustState::default(),
        Purpose::ServerSelfUpdate,
    )
    .unwrap_err();
    assert_eq!(err, VerifyError::Signature(SignatureError::Malformed));
}

#[test]
fn signature_from_a_key_that_is_not_embedded_fails() {
    let err = verify_release(
        "manifests/release-1.3.0-foreign.json",
        "1.2.0",
        &TrustState::default(),
    )
    .unwrap_err();
    assert_eq!(err, VerifyError::Signature(SignatureError::UnknownKey));
    let (m, s) = signed("manifests/release-1.3.0-foreign.json");
    assert!(signer_of(&m, &s, &BTreeSet::new()).is_err());
    assert_eq!(FOREIGN.len(), 16);
}

#[test]
fn signature_over_another_file_fails() {
    let m = fixture("manifests/release-3.0.0.json");
    let s = fixture("manifests/release-1.3.0.json.minisig2");
    let err = verify(
        &m,
        &s,
        &v("2.0.0"),
        &TrustState::default(),
        Purpose::ServerSelfUpdate,
    )
    .unwrap_err();
    assert_eq!(err, VerifyError::Signature(SignatureError::Invalid));
}

#[test]
fn oversized_inputs_are_refused_before_parsing() {
    let (m, s) = signed("manifests/release-1.3.0.json");
    let big = vec![b' '; gw_update::verify::MAX_MANIFEST_BYTES + 1];
    assert_eq!(
        verify(
            &big,
            &s,
            &v("1.2.0"),
            &TrustState::default(),
            Purpose::ServerSelfUpdate
        )
        .unwrap_err(),
        VerifyError::TooLarge("manifest")
    );
    let big_sig = vec![b'A'; gw_update::verify::MAX_SIGNATURE_BYTES + 1];
    assert_eq!(
        verify(
            &m,
            &big_sig,
            &v("1.2.0"),
            &TrustState::default(),
            Purpose::ServerSelfUpdate
        )
        .unwrap_err(),
        VerifyError::TooLarge("signature")
    );
}

#[test]
fn replay_of_an_older_signed_manifest_is_rejected() {
    let trust = trust_after(&[("manifests/release-1.4.0-next.json", "1.2.0")]);
    let err = verify_release("manifests/release-1.3.0.json", "1.2.0", &trust).unwrap_err();
    assert!(matches!(err, VerifyError::Replay { .. }), "{err}");
    // The same version as the highest seen is still allowed (a retry of the same release).
    let trust = trust_after(&[("manifests/release-1.3.0.json", "1.2.0")]);
    assert!(verify_release("manifests/release-1.3.0.json", "1.2.0", &trust).is_ok());
}

#[test]
fn version_not_newer_than_installed_is_rejected() {
    for installed in ["1.3.0", "1.3.1", "2.0.0"] {
        let err = verify_release(
            "manifests/release-1.3.0.json",
            installed,
            &TrustState::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, VerifyError::NotNewer { .. }),
            "{installed}: {err}"
        );
    }
    assert!(
        verify_release(
            "manifests/release-1.3.0.json",
            "1.3.0-rc.1",
            &TrustState::default()
        )
        .is_ok()
    );
}

#[test]
fn more_than_one_major_above_installed_is_rejected() {
    let err = verify_release(
        "manifests/release-3.0.0.json",
        "1.9.0",
        &TrustState::default(),
    )
    .unwrap_err();
    assert!(matches!(err, VerifyError::MajorJump { .. }), "{err}");
    assert!(
        verify_release(
            "manifests/release-3.0.0.json",
            "2.0.0",
            &TrustState::default()
        )
        .is_ok()
    );
}

#[test]
fn floor_holds_targets_and_rollbacks() {
    // Seen 3.0.0 (floor 2.0.0) from the current key.
    let trust = trust_after(&[("manifests/release-3.0.0.json", "2.4.0")]);
    assert_eq!(trust.effective_floor(), Some(&v("2.0.0")));
    // An install below the floor may still move up to an allowed version.
    assert!(verify_release("manifests/release-3.0.0.json", "2.0.0-alpha.1", &trust).is_ok());
    assert!(!rollback_allowed(&v("1.9.0"), &trust));
    assert!(rollback_allowed(&v("2.0.0"), &trust));

    // A target below the effective floor is never allowed, even when no higher version was
    // seen from a key that is not revoked.
    let floor_only: TrustState =
        serde_json::from_str(&format!(r#"{{"highest_floor": {{"{NEXT}": "1.5.0"}}}}"#)).unwrap();
    let err =
        verify_release("manifests/release-1.4.0-next.json", "1.2.0", &floor_only).unwrap_err();
    assert!(matches!(err, VerifyError::BelowFloor { .. }), "{err}");
    assert!(!rollback_allowed(&v("1.4.0"), &floor_only));
}

#[test]
fn scope_decides_which_updates_a_manifest_can_drive() {
    let (m, s) = signed("manifests/woven-bundle-1.3.0.json");
    let trust = TrustState::default();
    let err = verify(&m, &s, &v("1.2.0"), &trust, Purpose::ServerSelfUpdate).unwrap_err();
    assert_eq!(err, VerifyError::Scope(Scope::WovenBundle));
    let ok = verify(&m, &s, &v("1.2.0"), &trust, Purpose::WovenUpdate).unwrap();
    assert_eq!(ok.get().scope(), Scope::WovenBundle);
    // A release manifest also drives a Woven update.
    let (m, s) = signed("manifests/release-1.3.0.json");
    assert!(verify(&m, &s, &v("1.2.0"), &trust, Purpose::WovenUpdate).is_ok());
}

#[test]
fn verify_bundle_checks_scope_version_and_revocation() {
    let (m, s) = signed("manifests/woven-bundle-1.3.0.json");
    let none = BTreeSet::new();
    let ok = verify_bundle(&m, &s, &v("1.3.0"), &none).unwrap();
    assert_eq!(ok.signer(), id(CURRENT));
    assert!(matches!(
        verify_bundle(&m, &s, &v("1.3.1"), &none).unwrap_err(),
        VerifyError::WrongVersion { .. }
    ));
    let revoked: BTreeSet<KeyId> = [id(CURRENT)].into();
    assert_eq!(
        verify_bundle(&m, &s, &v("1.3.0"), &revoked).unwrap_err(),
        VerifyError::Signature(SignatureError::Revoked(id(CURRENT)))
    );
    let (m, s) = signed("manifests/release-1.3.0.json");
    assert_eq!(
        verify_bundle(&m, &s, &v("1.3.0"), &none).unwrap_err(),
        VerifyError::Scope(Scope::Release)
    );
}

#[test]
fn revocation_by_the_next_key_drops_the_current_keys_values() {
    // The current key pushed highest-seen to 3.0.0 and the floor to 2.0.0; the next key
    // signed 1.4.0 with floor 1.1.0.
    let mut trust = trust_after(&[
        ("manifests/release-1.4.0-next.json", "1.2.0"),
        ("manifests/release-3.0.0.json", "2.4.0"),
    ]);
    assert_eq!(trust.effective_highest_seen(), Some(&v("3.0.0")));

    let (st, sig) = signed("statements/revoke-current-by-next.json");
    let statement = verify_key_statement(&st, &sig, &trust).unwrap();
    assert_eq!(statement.signer(), id(NEXT));
    trust.revoke(&statement);

    assert!(trust.is_revoked(id(CURRENT)));
    assert_eq!(trust.effective_highest_seen(), Some(&v("1.4.0")));
    assert_eq!(trust.effective_floor(), Some(&v("1.1.0")));
    assert!(rollback_allowed(&v("1.1.0"), &trust));
    assert!(!rollback_allowed(&v("1.0.0"), &trust));

    // Manifests signed by the revoked key now fail.
    let err = verify_release("manifests/release-1.3.0.json", "1.2.0", &trust).unwrap_err();
    assert_eq!(
        err,
        VerifyError::Signature(SignatureError::Revoked(id(CURRENT)))
    );
    // Manifests signed by the next key still verify, still held to its own values.
    assert!(verify_release("manifests/release-1.4.0-next.json", "1.2.0", &trust).is_ok());
    // A statement signed by a revoked key is refused.
    let (st, sig) = signed("statements/retire-current-by-current.json");
    assert!(verify_key_statement(&st, &sig, &trust).is_err());
}

#[test]
fn the_current_key_can_retire_itself_but_never_revoke_the_next_key() {
    let trust = TrustState::default();
    let (st, sig) = signed("statements/retire-current-by-current.json");
    let retire = verify_key_statement(&st, &sig, &trust).unwrap();
    assert_eq!(retire.signer(), id(CURRENT));
    assert_eq!(retire.get().successor_key_id, id(NEXT));

    let (st, sig) = signed("statements/revoke-next-by-current.json");
    let err = verify_key_statement(&st, &sig, &trust).unwrap_err();
    assert!(matches!(err, VerifyError::Statement(_)), "{err}");
}

#[test]
fn records_from_verified_manifests_only_move_up() {
    let mut trust = trust_after(&[("manifests/release-3.0.0.json", "2.4.0")]);
    let older = verify_release(
        "manifests/release-1.3.0.json",
        "1.2.0",
        &TrustState::default(),
    )
    .unwrap();
    trust.record(&older);
    assert_eq!(trust.highest_seen()[&id(CURRENT)], v("3.0.0"));
    assert_eq!(trust.highest_floor()[&id(CURRENT)], v("2.0.0"));
}

#[test]
fn display_verification_skips_version_policy_but_not_the_signature() {
    let (m, s) = signed("manifests/release-1.3.0.json");
    let trust = TrustState::default();
    // Not newer than installed: refused for install, still shown as the latest release.
    assert!(verify(&m, &s, &v("1.3.0"), &trust, Purpose::ServerSelfUpdate).is_err());
    let shown = verify_for_display(&m, &s, &trust, Purpose::ServerSelfUpdate).unwrap();
    assert_eq!(shown.get().version(), &v("1.3.0"));
    let mut tampered = m.clone();
    tampered[10] ^= 1;
    assert!(verify_for_display(&tampered, &s, &trust, Purpose::ServerSelfUpdate).is_err());
    let (b, bs) = signed("manifests/woven-bundle-1.3.0.json");
    assert_eq!(
        verify_for_display(&b, &bs, &trust, Purpose::ServerSelfUpdate).unwrap_err(),
        VerifyError::Scope(Scope::WovenBundle)
    );
}
