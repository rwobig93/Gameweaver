//! Staging checks the exact size and SHA-256 and leaves nothing behind on failure.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use std::path::Path;

use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_update::download::{DownloadError, DownloadLimits, Stager, download, stage_reader};
use gw_update::{Artifact, Scope};

const CONTENT: &[u8] = b"gameweaver artifact bytes";

fn sha256(bytes: &[u8]) -> String {
    digest_reader(bytes, HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

fn artifact(sha: &str, size: u64) -> Artifact {
    Artifact::new(
        Scope::Release,
        "woven-deb-x86_64-unknown-linux-musl",
        "https://example.invalid/r/1.3.0/gameweaver-woven_1.3.0_amd64.deb",
        sha,
        size,
    )
    .unwrap()
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn matching_artifact_is_staged_under_its_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let a = artifact(&sha256(CONTENT), CONTENT.len() as u64);
    let staged = stage_reader(CONTENT, &a, dir.path(), DownloadLimits::default()).unwrap();
    assert_eq!(
        staged.path(),
        dir.path().join("gameweaver-woven_1.3.0_amd64.deb")
    );
    assert_eq!(std::fs::read(staged.path()).unwrap(), CONTENT);
    assert_eq!(staged.sha256(), sha256(CONTENT));
    assert_eq!(entries(dir.path()), ["gameweaver-woven_1.3.0_amd64.deb"]);
}

#[test]
fn hash_mismatch_is_rejected_and_the_staging_file_removed() {
    let dir = tempfile::tempdir().unwrap();
    let a = artifact(&sha256(b"something else entirely!!"), CONTENT.len() as u64);
    let err = stage_reader(CONTENT, &a, dir.path(), DownloadLimits::default()).unwrap_err();
    assert!(matches!(err, DownloadError::HashMismatch), "{err}");
    assert!(entries(dir.path()).is_empty());
}

#[test]
fn size_mismatch_is_rejected_and_the_staging_file_removed() {
    let dir = tempfile::tempdir().unwrap();
    for size in [CONTENT.len() as u64 - 1, CONTENT.len() as u64 + 1] {
        let a = artifact(&sha256(CONTENT), size);
        let err = stage_reader(CONTENT, &a, dir.path(), DownloadLimits::default()).unwrap_err();
        assert!(matches!(err, DownloadError::SizeMismatch), "{size}: {err}");
        assert!(entries(dir.path()).is_empty());
    }
}

#[test]
fn oversized_writes_fail_at_once_and_dropping_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let a = artifact(&sha256(CONTENT), 4);
    let mut stager = Stager::new(&a, dir.path(), DownloadLimits::default()).unwrap();
    stager.write(b"game").unwrap();
    assert_eq!(entries(dir.path()).len(), 1);
    assert!(matches!(
        stager.write(b"x"),
        Err(DownloadError::SizeMismatch)
    ));
    drop(stager);
    assert!(entries(dir.path()).is_empty());
}

#[test]
fn artifacts_above_the_limit_are_refused_before_staging() {
    let dir = tempfile::tempdir().unwrap();
    let a = artifact(&sha256(CONTENT), CONTENT.len() as u64);
    let limits = DownloadLimits { max_size: 8 };
    let err = stage_reader(CONTENT, &a, dir.path(), limits).unwrap_err();
    assert!(matches!(err, DownloadError::TooLarge(8)), "{err}");
    assert!(entries(dir.path()).is_empty());
}

#[tokio::test]
async fn downloads_need_https() {
    let dir = tempfile::tempdir().unwrap();
    let bundle_entry = Artifact::new(
        Scope::WovenBundle,
        "woven-deb-x86_64-unknown-linux-musl",
        "gameweaver-woven_1.3.0_amd64.deb",
        &sha256(CONTENT),
        CONTENT.len() as u64,
    )
    .unwrap();
    let client =
        gw_common::net::NetClient::new(gw_common::net::SharedAllowlist::default()).unwrap();
    let err = download(
        &client,
        &bundle_entry,
        dir.path(),
        DownloadLimits::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, DownloadError::NotHttps), "{err}");
    assert!(entries(dir.path()).is_empty());
}
