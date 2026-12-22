//! The update channel against an attacker who controls the network, the spool or an old signed
//! manifest: tampering, replay, downgrade, key compromise and unsafe artifact names. Signed
//! fixtures come from the test-only keys in tests/fixtures/keys; no fixture is signed here.
//! Helper-side cases (spool links, the other component, concurrent applies) live with the
//! helper's flow tests, and the server-side ones in the `update_security` module of gw-server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use std::io::Read;
use std::path::{Path, PathBuf};

use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_update::download::{DownloadError, DownloadLimits, Stager, stage_reader};
use gw_update::keys::KeySlot;
use gw_update::verify::SignatureError;
use gw_update::{
    Artifact, KeyId, KeyRing, Purpose, Scope, TrustState, Verified, VerifyError, Version,
    rollback_allowed, verify, verify_bundle, verify_for_display, verify_key_statement,
};

const CURRENT: &str = "B5F2663E7EDC6CE1";
const NEXT: &str = "CD9AA4B0280336EE";
const RELEASE_KEY_ID: &str = "072DE7A6B20128EC";

const RELEASES: [&str; 4] = [
    "manifests/release-1.3.0.json",
    "manifests/release-1.3.0-foreign.json",
    "manifests/release-1.4.0-next.json",
    "manifests/release-3.0.0.json",
];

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

/// The state a helper keeps after verifying `rels` in order, written to disk and read back as
/// the next run would.
fn persisted_after(rels: &[(&str, &str)]) -> TrustState {
    let mut trust = TrustState::default();
    for (rel, installed) in rels {
        let verified = verify_release(rel, installed, &trust).unwrap();
        trust.record(&verified);
    }
    let text = serde_json::to_string(&trust).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    digest_reader(bytes, HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

// ----- signatures ----------------------------------------------------------------------------

#[test]
fn only_a_manifest_with_its_own_signature_verifies() {
    let trust = TrustState::default();
    for manifest in RELEASES {
        for sig in RELEASES {
            let m = fixture(manifest);
            let s = fixture(&format!("{sig}.minisig2"));
            let result = verify_for_display(&m, &s, &trust, Purpose::ServerSelfUpdate);
            // The foreign fixture is the same text as release-1.3.0, so the current key's
            // signature also covers it; only its own (unknown-key) signature is refused.
            let covers = fixture(sig) == m && !sig.contains("foreign");
            assert_eq!(
                result.is_ok(),
                covers,
                "{manifest} with the signature of {sig}: {result:?}"
            );
        }
    }
    // A bundle signature never validates a release manifest and the reverse.
    let (bundle, bundle_sig) = signed("manifests/woven-bundle-1.3.0.json");
    let (release, release_sig) = signed("manifests/release-1.3.0.json");
    for (m, s) in [(&bundle, &release_sig), (&release, &bundle_sig)] {
        let err = verify(m, s, &v("1.0.0"), &trust, Purpose::WovenUpdate).unwrap_err();
        assert_eq!(err, VerifyError::Signature(SignatureError::Invalid));
    }
}

#[test]
fn a_manifest_signed_by_an_unknown_key_fails_for_every_purpose() {
    let (m, s) = signed("manifests/release-1.3.0-foreign.json");
    for purpose in [Purpose::ServerSelfUpdate, Purpose::WovenUpdate] {
        let err = verify(&m, &s, &v("1.0.0"), &TrustState::default(), purpose).unwrap_err();
        assert_eq!(err, VerifyError::Signature(SignatureError::UnknownKey));
    }
    let err = verify_bundle(&m, &s, &v("1.3.0"), &std::collections::BTreeSet::new()).unwrap_err();
    assert_eq!(err, VerifyError::Signature(SignatureError::UnknownKey));
}

#[test]
fn any_change_to_the_signed_bytes_breaks_the_signature() {
    let (m, s) = signed("manifests/release-1.3.0.json");
    let trust = TrustState::default();
    let check = |manifest: &[u8], what: &str| {
        let result = verify(manifest, &s, &v("1.2.0"), &trust, Purpose::ServerSelfUpdate);
        assert!(result.is_err(), "{what} verified");
    };
    for at in (0..m.len()).step_by(37) {
        let mut changed = m.clone();
        changed[at] ^= 0x20;
        check(&changed, &format!("byte {at} flipped"));
    }
    let mut longer = m.clone();
    longer.push(b'\n');
    check(&longer, "a trailing newline");
    let crlf = String::from_utf8(m.clone()).unwrap().replace('\n', "\r\n");
    check(crlf.as_bytes(), "CRLF line ends");
    check(&m[..m.len() - 1], "a truncated manifest");
    check(b"", "an empty manifest");
}

// ----- replay, downgrade and floor ------------------------------------------------------------

#[test]
fn a_replayed_older_manifest_is_refused_from_the_helpers_own_persisted_state() {
    // The helper recorded 1.4.0 (next key). Its spool and the server's view may be wiped or
    // rewritten by the service account: only the state in its work dir counts.
    let trust = persisted_after(&[("manifests/release-1.4.0-next.json", "1.2.0")]);
    let err = verify_release("manifests/release-1.3.0.json", "1.2.0", &trust).unwrap_err();
    assert!(matches!(err, VerifyError::Replay { .. }), "{err}");
    // The same manifest verifies for a fresh state, which is why the state must be the helper's.
    assert!(
        verify_release(
            "manifests/release-1.3.0.json",
            "1.2.0",
            &TrustState::default()
        )
        .is_ok()
    );
}

#[test]
fn a_manifest_that_is_not_newer_than_the_installed_version_is_refused() {
    for installed in ["1.3.0", "1.3.1", "1.10.0", "2.0.0"] {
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
}

#[test]
fn a_target_more_than_one_major_above_the_installed_version_is_refused() {
    for installed in ["0.9.0", "1.0.0", "1.9.9", "2.0.0-rc.1"] {
        let result = verify_release(
            "manifests/release-3.0.0.json",
            installed,
            &TrustState::default(),
        );
        let allowed = installed == "2.0.0-rc.1";
        assert_eq!(result.is_ok(), allowed, "{installed}: {result:?}");
        if !allowed {
            assert!(
                matches!(result.unwrap_err(), VerifyError::MajorJump { .. }),
                "{installed}"
            );
        }
    }
}

#[test]
fn a_floor_above_the_target_refuses_the_manifest_and_the_rollback() {
    let floor: TrustState =
        serde_json::from_str(&format!(r#"{{"highest_floor": {{"{CURRENT}": "1.5.0"}}}}"#)).unwrap();
    let err = verify_release("manifests/release-1.3.0.json", "1.2.0", &floor).unwrap_err();
    assert!(matches!(err, VerifyError::BelowFloor { .. }), "{err}");
    for target in ["1.4.9", "1.5.0-rc.1", "0.1.0"] {
        assert!(!rollback_allowed(&v(target), &floor), "{target}");
    }
    assert!(rollback_allowed(&v("1.5.0"), &floor));
    assert!(rollback_allowed(&v("2.0.0"), &floor));
}

#[test]
fn a_rollback_below_the_highest_floor_of_any_live_key_is_refused() {
    // The current key raised the floor to 2.0.0; the next key's lower floor does not hide it.
    let trust = persisted_after(&[
        ("manifests/release-1.4.0-next.json", "1.2.0"),
        ("manifests/release-3.0.0.json", "2.4.0"),
    ]);
    assert!(!rollback_allowed(&v("1.4.0"), &trust));
    assert!(!rollback_allowed(&v("1.9.9"), &trust));
    assert!(rollback_allowed(&v("2.0.0"), &trust));
}

// ----- key compromise -------------------------------------------------------------------------

#[test]
fn revoking_the_current_key_frees_a_release_from_the_next_key_and_stops_the_old_key() {
    // An attacker with the current key pushed highest-seen to 3.0.0 and the floor to 2.0.0.
    let mut trust = persisted_after(&[("manifests/release-3.0.0.json", "2.4.0")]);
    let err = verify_release("manifests/release-1.4.0-next.json", "1.2.0", &trust).unwrap_err();
    assert!(matches!(err, VerifyError::Replay { .. }), "{err}");

    // Statements and manifests tampered in any way never revoke anything.
    let (statement, signature) = signed("statements/revoke-current-by-next.json");
    let mut changed = statement.clone();
    changed[statement.len() / 2] ^= 0x20;
    assert!(verify_key_statement(&changed, &signature, &trust).is_err());
    assert!(!trust.is_revoked(id(CURRENT)));

    let verified = verify_key_statement(&statement, &signature, &trust).unwrap();
    assert_eq!(verified.signer(), id(NEXT));
    trust.revoke(&verified);
    let trust: TrustState = serde_json::from_str(&serde_json::to_string(&trust).unwrap()).unwrap();

    assert!(trust.is_revoked(id(CURRENT)));
    assert!(verify_release("manifests/release-1.4.0-next.json", "1.2.0", &trust).is_ok());
    for rel in [
        "manifests/release-1.3.0.json",
        "manifests/release-3.0.0.json",
    ] {
        let err = verify_release(rel, "1.2.0", &trust).unwrap_err();
        assert_eq!(
            err,
            VerifyError::Signature(SignatureError::Revoked(id(CURRENT))),
            "{rel}"
        );
    }
    // Replaying the revoked key's statement of its own retirement is refused too.
    let (st, sig) = signed("statements/retire-current-by-current.json");
    assert!(verify_key_statement(&st, &sig, &trust).is_err());
}

#[test]
fn a_revoked_key_cannot_raise_the_recorded_values_again() {
    let mut trust = TrustState::default();
    let (statement, signature) = signed("statements/revoke-current-by-next.json");
    trust.revoke(&verify_key_statement(&statement, &signature, &trust).unwrap());
    // A manifest of the revoked key that was verified earlier (before the revocation reached
    // this state) must not move the state back up.
    let older = verify_release(
        "manifests/release-3.0.0.json",
        "2.4.0",
        &TrustState::default(),
    )
    .unwrap();
    trust.record(&older);
    assert_eq!(trust.effective_highest_seen(), None);
    assert_eq!(trust.effective_floor(), None);
}

#[test]
fn the_release_build_embeds_two_distinct_key_ids() {
    let ring = KeyRing::release().unwrap();
    let ids: Vec<(KeySlot, String)> = ring
        .keys()
        .iter()
        .map(|k| (k.slot(), k.id().to_string()))
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_eq!(ids[0], (KeySlot::Current, RELEASE_KEY_ID.to_owned()));
    assert_eq!(ids[1].0, KeySlot::Next);
    assert_ne!(ids[0].1, ids[1].1);
    // The test keys are not the release keys.
    for test_key in [CURRENT, NEXT] {
        assert!(ids.iter().all(|(_, id)| id != test_key));
    }
}

// ----- artifacts ------------------------------------------------------------------------------

#[test]
fn artifact_urls_that_leave_the_bundle_or_the_https_host_are_refused() {
    let hash = sha256(b"x");
    let bundle_names = [
        "../woven",
        "..",
        ".hidden",
        "dir/woven",
        "dir\\woven",
        "/etc/passwd",
        "C:\\Windows\\woven.exe",
        "C:woven.exe",
        "\\\\host\\share\\woven.exe",
        "woven.exe\0",
        "%2e%2e%2fwoven",
        "woven ",
        "",
    ];
    for name in bundle_names {
        assert!(
            Artifact::new(Scope::WovenBundle, "woven-tarball-x", name, &hash, 1).is_err(),
            "{name:?}"
        );
    }
    let release_urls = [
        "http://example.invalid/r/woven.tar.gz",
        "ftp://example.invalid/r/woven.tar.gz",
        "https://example.invalid",
        "https://example.invalid/",
        "https://example.invalid/r/../woven.tar.gz",
        "https://user@example.invalid/r/woven.tar.gz",
        "https://example.invalid:/r/woven.tar.gz",
        "//example.invalid/r/woven.tar.gz",
    ];
    for url in release_urls {
        assert!(
            Artifact::new(Scope::Release, "woven-tarball-x", url, &hash, 1).is_err(),
            "{url}"
        );
    }
    assert!(
        Artifact::new(
            Scope::Release,
            "woven-tarball-x",
            "https://example.invalid/r/woven.tar.gz",
            &hash,
            1
        )
        .is_ok()
    );
    for (bad_hash, size) in [("", 1), ("AB", 1), (&hash.to_uppercase(), 1), (&hash, 0)] {
        assert!(
            Artifact::new(
                Scope::WovenBundle,
                "woven-tarball-x",
                "woven.tar.gz",
                bad_hash,
                size
            )
            .is_err()
        );
    }
}

fn artifact(content: &[u8], size: u64) -> Artifact {
    Artifact::new(
        Scope::Release,
        "woven-tarball-x86_64-unknown-linux-musl",
        "https://example.invalid/r/gameweaver-woven.tar.gz",
        &sha256(content),
        size,
    )
    .unwrap()
}

#[test]
fn an_endless_or_oversized_artifact_stops_at_the_declared_size_and_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let content = b"gameweaver woven archive";
    let a = artifact(content, content.len() as u64);

    // A server that never stops sending: staging fails at the declared size.
    let endless = std::io::repeat(b'a');
    let err = stage_reader(endless, &a, dir.path(), DownloadLimits::default()).unwrap_err();
    assert!(matches!(err, DownloadError::SizeMismatch), "{err}");
    assert!(entries(dir.path()).is_empty());

    // A manifest that declares more than the caller allows is refused before a byte is read.
    let big = artifact(content, 1 << 20);
    let limits = DownloadLimits { max_size: 1024 };
    let err = stage_reader(std::io::repeat(0).take(1 << 20), &big, dir.path(), limits).unwrap_err();
    assert!(matches!(err, DownloadError::TooLarge(1024)), "{err}");
    assert!(entries(dir.path()).is_empty());
}

#[test]
fn matching_hash_with_a_different_size_and_matching_size_with_another_hash_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let content = b"gameweaver woven archive";
    // The bytes hash to the listed value but carry extra trailing data.
    let mut padded = content.to_vec();
    padded.extend_from_slice(b"\0\0\0\0");
    let a = artifact(content, content.len() as u64);
    let err =
        stage_reader(padded.as_slice(), &a, dir.path(), DownloadLimits::default()).unwrap_err();
    assert!(matches!(err, DownloadError::SizeMismatch), "{err}");

    // Same length, one bit different.
    let mut flipped = content.to_vec();
    flipped[3] ^= 1;
    let err = stage_reader(
        flipped.as_slice(),
        &a,
        dir.path(),
        DownloadLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(err, DownloadError::HashMismatch), "{err}");
    assert!(entries(dir.path()).is_empty());

    // A dropped stager (a failed or cancelled transfer) removes its partial file.
    let mut stager = Stager::new(&a, dir.path(), DownloadLimits::default()).unwrap();
    stager.write(&content[..4]).unwrap();
    drop(stager);
    assert!(entries(dir.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn a_planted_link_at_the_final_name_is_replaced_not_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("victim");
    std::fs::write(&target, b"untouched").unwrap();
    let content = b"gameweaver woven archive";
    let a = artifact(content, content.len() as u64);
    std::os::unix::fs::symlink(&target, dir.path().join(a.file_name())).unwrap();

    let staged = stage_reader(&content[..], &a, dir.path(), DownloadLimits::default()).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    assert!(
        !std::fs::symlink_metadata(staged.path())
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(staged.path()).unwrap(), content);
}
