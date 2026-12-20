//! The `gw-verify` binary, built with `test-keys` through the crate's dev-dependency, against
//! the gw-update fixtures signed by minisign 2.0.1.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_gw-verify");

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../gw-update/tests/fixtures")
        .join(rel)
}

fn run(args: &[&Path]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn verify(file: &Path, signature: &Path) -> Output {
    run(&[Path::new("verify"), file, signature])
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn valid_slh_dsa_fixture_exits_0_with_the_signer() {
    let output = verify(
        &fixture("manifests/release-1.3.0.json"),
        &fixture("manifests/release-1.3.0.json.minisig2"),
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "valid signature by key B5F2663E7EDC6CE1\n");

    let output = verify(
        &fixture("manifests/release-1.4.0-next.json"),
        &fixture("manifests/release-1.4.0-next.json.minisig2"),
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "valid signature by key CD9AA4B0280336EE\n");
}

#[test]
fn tampered_files_signatures_and_foreign_keys_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = std::fs::read(fixture("manifests/release-1.3.0.json")).unwrap();
    let signature =
        std::fs::read_to_string(fixture("manifests/release-1.3.0.json.minisig2")).unwrap();

    let mut tampered = manifest.clone();
    tampered[10] ^= 0x01;
    let tampered_file = dir.path().join("tampered.json");
    std::fs::write(&tampered_file, &tampered).unwrap();
    let output = verify(
        &tampered_file,
        &fixture("manifests/release-1.3.0.json.minisig2"),
    );
    assert_eq!(output.status.code(), Some(1));

    let mut sig = signature.clone();
    let pos = sig.find('\n').unwrap() + 300;
    let replacement = if &sig[pos..=pos] == "A" { "B" } else { "A" };
    sig.replace_range(pos..=pos, replacement);
    let tampered_sig = dir.path().join("tampered.minisig2");
    std::fs::write(&tampered_sig, sig).unwrap();
    let output = verify(&fixture("manifests/release-1.3.0.json"), &tampered_sig);
    assert_eq!(output.status.code(), Some(1));

    let output = verify(
        &fixture("manifests/release-1.3.0-foreign.json"),
        &fixture("manifests/release-1.3.0-foreign.json.minisig2"),
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        !stderr.contains("gameweaver-server"),
        "output never quotes the file"
    );
}

#[test]
fn oversized_missing_and_extra_arguments_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("big.json");
    std::fs::write(&big, vec![b' '; 1024 * 1024 + 1]).unwrap();
    let sig = fixture("manifests/release-1.3.0.json.minisig2");
    assert_eq!(verify(&big, &sig).status.code(), Some(2));
    assert_eq!(
        verify(&dir.path().join("missing"), &sig).status.code(),
        Some(2)
    );
    assert_eq!(
        verify(
            &fixture("manifests/release-1.3.0.json"),
            &dir.path().join("missing")
        )
        .status
        .code(),
        Some(2)
    );
    let extra = run(&[
        Path::new("verify"),
        &fixture("manifests/release-1.3.0.json"),
        &sig,
        Path::new("--key"),
    ]);
    assert_eq!(extra.status.code(), Some(2));
    assert_eq!(run(&[]).status.code(), Some(2));
}

#[test]
fn keys_prints_the_version_and_both_key_ids() {
    let output = run(&[Path::new("keys")]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output),
        format!(
            "gw-verify {}\ncurrent B5F2663E7EDC6CE1\nnext CD9AA4B0280336EE\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}
