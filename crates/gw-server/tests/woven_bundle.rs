//! The Woven bundle shipped with the server: signature, scope and version checks against the
//! signed fixtures in the tests directory, the update-target provider per source and with the release fallback,
//! background verification, the bundle notification and the routes' authorization rows.
//!
//! The signed bundle fixture lists files whose contents cannot be reproduced and no new bundle
//! may be signed, so the file checks and everything after verification load a bundle through
//! `load_unsigned_for_tests`, which runs the real file index without the signature.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven.rs"]
mod woven_support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use auth_support::Call;
use authz::{Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::Db;
use gw_db::repo::notifications::{NotificationRepo, SqlNotificationRepo};
use gw_db::repo::roles::USER_ROLE_ID;
use gw_protocol::inventory::InstallKind;
use gw_server::audit::AuditOutcome;
use gw_server::rbac::catalog::Verb;
use gw_server::settings::{Settings, SettingsRegistry};
use gw_server::updates::Install;
use gw_server::updates::check::CheckCache;
use gw_server::woven::bundle::{
    BundleStatus, BundledWoven, MANIFEST_FILE, OpenError, SIGNATURE_FILE,
};
use gw_server::woven::update_source::{SourceTargets, reasons};
use gw_server::woven::update_target::{UpdateQuery, UpdateState, UpdateStatus, UpdateTargets};
use gw_update::manifest::{Artifact, ArtifactKey};
use gw_update::{Scope, Version};
use harness::with_each_backend;
use serde_json::json;

const LINUX: &str = "x86_64-unknown-linux-musl";

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../gw-update/tests/fixtures/manifests")
            .join(name),
    )
    .unwrap()
}

/// A bundle dir holding `manifest` and its signature from the fixtures.
fn signed_dir(manifest: &str) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("woven-bundle");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join(MANIFEST_FILE), fixture(manifest)).unwrap();
    std::fs::write(
        dir.join(SIGNATURE_FILE),
        fixture(&format!("{manifest}.minisig2")),
    )
    .unwrap();
    (root, dir)
}

async fn load_signed(
    manifest: &str,
    expected: &str,
    revoked: BTreeSet<gw_update::KeyId>,
) -> (BundledWoven, BundleStatus) {
    let (_root, dir) = signed_dir(manifest);
    let bundle = BundledWoven::new(Some(dir), v(expected));
    let status = bundle.load(&Install::Unmanaged, revoked).await;
    (bundle, status)
}

fn reason(status: &BundleStatus) -> String {
    match status {
        BundleStatus::Invalid { reason } => reason.clone(),
        other => panic!("expected an invalid bundle, got {other:?}"),
    }
}

#[tokio::test]
async fn the_signed_bundle_verifies_up_to_its_files() {
    let (bundle, status) = load_signed("woven-bundle-1.3.0.json", "1.3.0", BTreeSet::new()).await;
    // The signature, scope and version pass; the listed files are not there, so the whole
    // bundle fails closed.
    let why = reason(&status);
    assert!(why.contains("the file is missing"), "{why}");
    assert!(!why.contains("refused"), "{why}");
    assert!(matches!(
        bundle
            .open(&v("1.3.0"), &ArtifactKey::parse("install-sh").unwrap())
            .await,
        Err(OpenError::NotVerified)
    ));
}

#[tokio::test]
async fn foreign_revoked_release_scoped_and_other_version_bundles_are_invalid() {
    let (_, foreign) = load_signed("release-1.3.0-foreign.json", "1.3.0", BTreeSet::new()).await;
    assert!(reason(&foreign).contains("does not trust"), "{foreign:?}");

    let signer = gw_update::signer_of(
        &fixture("woven-bundle-1.3.0.json"),
        &fixture("woven-bundle-1.3.0.json.minisig2"),
        &BTreeSet::new(),
    )
    .unwrap();
    let (bundle, revoked) =
        load_signed("woven-bundle-1.3.0.json", "1.3.0", BTreeSet::from([signer])).await;
    assert!(reason(&revoked).contains("revoked"), "{revoked:?}");
    assert!(bundle.manifest().is_none());

    let (_, release) = load_signed("release-1.3.0.json", "1.3.0", BTreeSet::new()).await;
    assert!(reason(&release).contains("release manifest"), "{release:?}");

    let (_, other) = load_signed("woven-bundle-1.3.0.json", "1.4.0", BTreeSet::new()).await;
    assert!(reason(&other).contains("expected 1.4.0"), "{other:?}");
}

#[tokio::test]
async fn a_missing_dir_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let bundle = BundledWoven::new(Some(root.path().join("absent")), v("1.3.0"));
    let status = bundle.load(&Install::Unmanaged, BTreeSet::new()).await;
    assert!(matches!(status, BundleStatus::Missing { .. }), "{status:?}");
    assert_eq!(bundle.location().unwrap().source.as_str(), "boot_config");
}

// ----- update targets ------------------------------------------------------------------------

fn sha(bytes: &[u8]) -> String {
    gw_common::hash::digest_reader(bytes, gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

/// A verified bundle at 1.3.0 listing only the Linux tarball Woven and the install script.
async fn tarball_bundle() -> (tempfile::TempDir, Arc<BundledWoven>) {
    tarball_bundle_with(None).await
}

/// The same bundle with `manifest` (a fixture name) as its `woven-bundle.json`.
async fn tarball_bundle_with(manifest: Option<&str>) -> (tempfile::TempDir, Arc<BundledWoven>) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("woven-bundle");
    std::fs::create_dir(&dir).unwrap();
    if let Some(name) = manifest {
        std::fs::write(dir.join(MANIFEST_FILE), fixture(name)).unwrap();
    }
    let mut entries = Vec::new();
    for (key, name, bytes) in [
        (
            format!("woven-tarball-{LINUX}"),
            "gw-woven.tar.gz",
            &b"tarball"[..],
        ),
        ("install-sh".to_owned(), "install.sh", &b"#!/bin/sh\n"[..]),
    ] {
        std::fs::write(dir.join(name), bytes).unwrap();
        entries.push((
            ArtifactKey::parse(&key).unwrap(),
            Artifact::new(
                Scope::WovenBundle,
                &key,
                name,
                &sha(bytes),
                bytes.len() as u64,
            )
            .unwrap(),
        ));
    }
    let bundle = Arc::new(BundledWoven::new(None, v("1.3.0")));
    assert!(
        bundle
            .load_unsigned_for_tests(dir, entries)
            .await
            .verified()
            .is_some()
    );
    (root, bundle)
}

async fn bundle_in_state(state: &str) -> Arc<BundledWoven> {
    let bundle = Arc::new(BundledWoven::new(None, v("1.3.0")));
    match state {
        "missing" => {
            bundle.load(&Install::Unmanaged, BTreeSet::new()).await;
        }
        "invalid" => {
            let (_root, dir) = signed_dir("release-1.3.0.json");
            let invalid = BundledWoven::new(Some(dir), v("1.3.0"));
            invalid.load(&Install::Unmanaged, BTreeSet::new()).await;
            return Arc::new(invalid);
        }
        _ => unreachable!(),
    }
    bundle
}

/// Settings forced through the environment, as `GW_SETTING__...` would.
async fn settings(world: &World, env: &[(&str, &str)]) -> Arc<Settings> {
    let store = woven_support::store_for(world.db(), world.app.dir.path()).await;
    Settings::load(
        world.db().clone(),
        Arc::new(store),
        Arc::clone(&world.app.state.events),
        SettingsRegistry::production().build().unwrap(),
        env.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap()
}

/// The update check cache holding the signed release fixture `name`.
fn release_cache(dir: &Path, name: &str) -> PathBuf {
    let cache = CheckCache {
        manifest: Some(String::from_utf8(fixture(name)).unwrap()),
        signature: Some(String::from_utf8(fixture(&format!("{name}.minisig2"))).unwrap()),
        ..CheckCache::default()
    };
    let path = dir.join(format!("{name}.cache.json"));
    std::fs::write(&path, serde_json::to_vec(&cache).unwrap()).unwrap();
    path
}

async fn targets(
    bundle: Arc<BundledWoven>,
    settings: Arc<Settings>,
    cache: PathBuf,
) -> SourceTargets {
    let status_file = cache.with_extension("status");
    let targets = SourceTargets::new(bundle, Some(settings), cache, status_file);
    targets.refresh_release().await;
    targets
}

fn ask(
    targets: &SourceTargets,
    version: &str,
    kind: InstallKind,
    failed: &[String],
) -> UpdateStatus {
    targets.status(&UpdateQuery {
        woven_version: version,
        install_kind: kind,
        target: LINUX,
        failed_versions: failed,
    })
}

fn summary(status: &UpdateStatus) -> (UpdateState, Option<&str>, Option<&str>, Option<&str>, bool) {
    (
        status.state,
        status.version.as_deref(),
        status.source.as_deref(),
        status.reason.as_deref(),
        status.fallback,
    )
}

/// A TCP listener counting every connection, standing in for the release host.
async fn release_host() -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    (format!("https://127.0.0.1:{port}/latest.json"), hits)
}

#[tokio::test(flavor = "multi_thread")]
async fn update_targets_per_source() {
    with_each_backend(|db, _| async move {
        use UpdateState::*;

        let (world, _) = woven_support::rig(db).await;
        let scratch = tempfile::tempdir().unwrap();
        let (_bundle_dir, bundle) = tarball_bundle().await;
        let failed = ["1.3.0".to_owned()];

        let server = targets(
            Arc::clone(&bundle),
            settings(&world, &[]).await,
            scratch.path().join("absent.json"),
        )
        .await;
        assert_eq!(
            summary(&ask(&server, "1.2.0", InstallKind::Tarball, &[])),
            (Available, Some("1.3.0"), Some("server"), None, false)
        );
        assert!(ask(&server, "1.2.0", InstallKind::Tarball, &failed).previously_failed);
        assert_eq!(
            ask(&server, "1.3.0", InstallKind::Tarball, &[]).state,
            UpToDate
        );
        assert_eq!(
            ask(&server, "1.4.0", InstallKind::Tarball, &[]).state,
            NewerThanTarget
        );
        for (kind, why) in [
            (InstallKind::Deb, reasons::NO_ARTIFACT),
            (InstallKind::Unmanaged, reasons::UNMANAGED_INSTALL),
        ] {
            assert_eq!(
                summary(&ask(&server, "1.2.0", kind, &[])),
                (Unavailable, None, Some("server"), Some(why), false),
                "{kind:?}"
            );
        }
        for (state, why) in [
            ("missing", reasons::BUNDLE_MISSING),
            ("invalid", reasons::BUNDLE_INVALID),
        ] {
            let broken = targets(
                bundle_in_state(state).await,
                settings(&world, &[]).await,
                scratch.path().join("absent.json"),
            )
            .await;
            assert_eq!(
                ask(&broken, "1.2.0", InstallKind::Tarball, &[])
                    .reason
                    .as_deref(),
                Some(why)
            );
            // A host at the server's version stays up to date whatever the bundle state.
            assert_eq!(
                ask(&broken, "1.3.0", InstallKind::Tarball, &[]).state,
                UpToDate
            );
        }

        let release_settings =
            settings(&world, &[("GW_SETTING__UPDATES__WOVEN_SOURCE", "release")]).await;
        let release = targets(
            Arc::clone(&bundle),
            Arc::clone(&release_settings),
            release_cache(scratch.path(), "release-1.3.0.json"),
        )
        .await;
        assert_eq!(
            summary(&ask(&release, "1.2.0", InstallKind::Deb, &[])),
            (Available, Some("1.3.0"), Some("release"), None, false)
        );
        assert_eq!(
            ask(&release, "1.2.0", InstallKind::Deb, &[])
                .notes_url
                .as_deref(),
            Some("https://example.invalid/gameweaver/releases/1.3.0")
        );
        assert_eq!(
            ask(&server, "1.2.0", InstallKind::Tarball, &[]).notes_url,
            None
        );
        assert!(ask(&release, "1.2.0", InstallKind::Deb, &failed).previously_failed);
        assert_eq!(
            ask(&release, "1.3.0", InstallKind::Deb, &[]).state,
            UpToDate
        );
        assert_eq!(
            ask(&release, "1.4.0", InstallKind::Deb, &[]).state,
            NewerThanTarget
        );
        assert_eq!(
            ask(&release, "1.2.0", InstallKind::Tarball, &[])
                .reason
                .as_deref(),
            Some(reasons::NO_ARTIFACT)
        );
        assert_eq!(
            ask(&release, "1.2.0", InstallKind::Unmanaged, &[])
                .reason
                .as_deref(),
            Some(reasons::UNMANAGED_INSTALL)
        );
        let no_cache = targets(
            Arc::clone(&bundle),
            release_settings,
            scratch.path().join("absent.json"),
        )
        .await;
        assert_eq!(
            ask(&no_cache, "1.2.0", InstallKind::Deb, &[])
                .reason
                .as_deref(),
            Some(reasons::NO_MANIFEST)
        );
        let check_off = targets(
            Arc::clone(&bundle),
            settings(
                &world,
                &[
                    ("GW_SETTING__UPDATES__WOVEN_SOURCE", "release"),
                    ("GW_SETTING__UPDATES__CHECK_ENABLED", "false"),
                ],
            )
            .await,
            release_cache(scratch.path(), "release-1.3.0.json"),
        )
        .await;
        assert_eq!(
            ask(&check_off, "1.2.0", InstallKind::Deb, &[])
                .reason
                .as_deref(),
            Some(reasons::CHECK_DISABLED)
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bundle_manifest_notes_link_reaches_the_target() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let scratch = tempfile::tempdir().unwrap();
        let (_dir, bundle) = tarball_bundle_with(Some("woven-bundle-1.3.0.json")).await;
        let server = targets(
            bundle,
            settings(&world, &[]).await,
            scratch.path().join("absent.json"),
        )
        .await;
        let status = ask(&server, "1.2.0", InstallKind::Tarball, &[]);
        assert_eq!(
            status.notes_url.as_deref(),
            Some("https://example.invalid/gameweaver/releases/1.3.0")
        );
        assert_eq!(
            ask(&server, "1.2.0", InstallKind::Unmanaged, &[]).notes_url,
            None,
            "an unavailable target carries no link"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_release_fallback_is_opt_in_and_never_fetches() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let scratch = tempfile::tempdir().unwrap();
        let (host_url, hits) = release_host().await;
        let manifest_url = ("GW_SETTING__UPDATES__MANIFEST_URL", host_url.as_str());
        let fallback_on = ("GW_SETTING__UPDATES__WOVEN_RELEASE_FALLBACK", "true");
        let cache = release_cache(scratch.path(), "release-1.4.0-next.json");
        let (_bundle_dir, tarball) = tarball_bundle().await;
        let invalid = bundle_in_state("invalid").await;
        let missing = bundle_in_state("missing").await;

        // Off (the default): an invalid bundle stays unavailable.
        let off = targets(
            Arc::clone(&invalid),
            settings(&world, &[manifest_url]).await,
            cache.clone(),
        )
        .await;
        assert_eq!(
            summary(&ask(&off, "1.2.0", InstallKind::Deb, &[])),
            (
                UpdateState::Unavailable,
                None,
                Some("server"),
                Some(reasons::BUNDLE_INVALID),
                false
            )
        );

        // On, but the update check is off: the same, the cache is not used.
        let check_off = targets(
            Arc::clone(&invalid),
            settings(
                &world,
                &[
                    manifest_url,
                    fallback_on,
                    ("GW_SETTING__UPDATES__CHECK_ENABLED", "false"),
                ],
            )
            .await,
            cache.clone(),
        )
        .await;
        assert_eq!(
            ask(&check_off, "1.2.0", InstallKind::Deb, &[])
                .reason
                .as_deref(),
            Some(reasons::BUNDLE_INVALID)
        );

        // On with a cached release: each bundle reason falls back to the release target.
        for (bundle, kind, why) in [
            (&missing, InstallKind::Deb, reasons::BUNDLE_MISSING),
            (&invalid, InstallKind::Deb, reasons::BUNDLE_INVALID),
            (&tarball, InstallKind::Deb, reasons::NO_ARTIFACT),
        ] {
            let on = targets(
                Arc::clone(bundle),
                settings(&world, &[manifest_url, fallback_on]).await,
                cache.clone(),
            )
            .await;
            let status = ask(&on, "1.2.0", kind, &[]);
            assert_eq!(
                summary(&status),
                (
                    UpdateState::Available,
                    Some("1.4.0"),
                    Some("release"),
                    None,
                    true
                ),
                "{why}"
            );
            assert_eq!(status.fallback_reason.as_deref(), Some(why));
        }

        // Never for unmanaged hosts, up-to-date hosts or hosts newer than the server.
        let on = targets(
            Arc::clone(&missing),
            settings(&world, &[manifest_url, fallback_on]).await,
            cache.clone(),
        )
        .await;
        for (version, kind, state) in [
            ("1.2.0", InstallKind::Unmanaged, UpdateState::Unavailable),
            ("1.3.0", InstallKind::Deb, UpdateState::UpToDate),
            ("1.3.5", InstallKind::Deb, UpdateState::NewerThanTarget),
        ] {
            let status = ask(&on, version, kind, &[]);
            assert_eq!(
                (status.state, status.fallback),
                (state, false),
                "{version} {kind:?}"
            );
        }

        // With source `release` the fallback setting changes nothing.
        for env in [
            vec![("GW_SETTING__UPDATES__WOVEN_SOURCE", "release")],
            vec![
                ("GW_SETTING__UPDATES__WOVEN_SOURCE", "release"),
                fallback_on,
            ],
        ] {
            let release = targets(
                Arc::clone(&invalid),
                settings(&world, &env).await,
                cache.clone(),
            )
            .await;
            assert_eq!(
                summary(&ask(&release, "1.2.0", InstallKind::Deb, &[])),
                (
                    UpdateState::Available,
                    Some("1.4.0"),
                    Some("release"),
                    None,
                    false
                )
            );
        }

        // Computing targets and opening bundle files never contacts the release host.
        let server = targets(
            Arc::clone(&tarball),
            settings(
                &world,
                &[
                    manifest_url,
                    ("GW_SETTING__UPDATES__CHECK_ENABLED", "false"),
                ],
            )
            .await,
            cache,
        )
        .await;
        assert_eq!(
            ask(&server, "1.2.0", InstallKind::Tarball, &[]).state,
            UpdateState::Available
        );
        tarball
            .open(
                &v("1.3.0"),
                &ArtifactKey::parse(&format!("woven-tarball-{LINUX}")).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the release host was contacted"
        );
    })
    .await;
}

// ----- start-up, notifications and routes ------------------------------------------------------

async fn notifications(db: &Db, user: &str) -> Vec<String> {
    SqlNotificationRepo::new(db.clone())
        .list_for_user(user, false, None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.title)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn readiness_never_waits_for_the_bundle_and_admins_hear_about_an_invalid_one() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = woven_support::rig(db.clone()).await;
        let (_root, dir) = signed_dir("release-1.3.0.json");
        let mut config = (*world.app.state.config).clone();
        config.updates.woven_bundle_dir = Some(dir);
        world.app.state.config = Arc::new(config);
        world.app.state = gw_server::woven::start(world.app.state.clone())
            .await
            .unwrap();
        let task = gw_server::woven::bundle::start(&world.app.state).unwrap();
        let ready = world.app.send(Call::get("/readyz").build()).await;
        assert_eq!(ready.status, StatusCode::OK);

        let bundle = Arc::clone(world.app.state.woven().unwrap().bundle());
        let deadline = Instant::now() + Duration::from_secs(20);
        while matches!(bundle.status(), BundleStatus::Verifying) {
            assert!(Instant::now() < deadline, "the bundle was never checked");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(matches!(bundle.status(), BundleStatus::Invalid { .. }));
        let admin = world.admin.0.id.clone();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !notifications(&db, &admin)
            .await
            .iter()
            .any(|t| t == "The Woven bundle failed verification")
        {
            assert!(Instant::now() < deadline, "no notification for the admin");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            notifications(&db, &world.operator.0.id).await,
            Vec::<String>::new()
        );
        world.app.state.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn readiness_is_reported_while_a_large_bundle_is_hashed() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("woven-bundle");
        std::fs::create_dir(&dir).unwrap();
        let big = vec![7u8; 96 * 1024 * 1024];
        std::fs::write(dir.join("big.bin"), &big).unwrap();
        let key = format!("woven-tarball-{LINUX}");
        let entries = vec![(
            ArtifactKey::parse(&key).unwrap(),
            Artifact::new(
                Scope::WovenBundle,
                &key,
                "big.bin",
                &sha(&big),
                big.len() as u64,
            )
            .unwrap(),
        )];
        drop(big);
        let bundle = Arc::clone(world.app.state.woven().unwrap().bundle());
        let loading = tokio::spawn({
            let bundle = Arc::clone(&bundle);
            async move { bundle.load_unsigned_for_tests(dir, entries).await }
        });
        let ready = world.app.send(Call::get("/readyz").build()).await;
        assert_eq!(ready.status, StatusCode::OK);
        assert!(matches!(bundle.status(), BundleStatus::Verifying));
        assert!(loading.await.unwrap().verified().is_some());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bundle_and_installer_routes_need_their_verbs() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let (_bundle_dir, verified) = tarball_bundle().await;
        // Point the world's bundle at the same files.
        let dir = verified.verified().unwrap().dir.clone();
        let bundle = world.app.state.woven().unwrap().bundle();
        let entries = verified
            .verified()
            .unwrap()
            .entries
            .values()
            .map(|e| {
                (
                    e.key,
                    Artifact::new(
                        Scope::WovenBundle,
                        &e.key.to_string(),
                        &e.file_name,
                        &e.sha256,
                        e.size,
                    )
                    .unwrap(),
                )
            })
            .collect();
        assert!(
            bundle
                .load_unsigned_for_tests(dir, entries)
                .await
                .verified()
                .is_some()
        );
        let rows = [
            ("/api/v1/updates/woven-bundle", Who::Admin, StatusCode::OK),
            (
                "/api/v1/updates/woven-bundle",
                Who::Operator,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/v1/updates/woven-bundle",
                Who::Owner,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/v1/updates/woven-bundle",
                Who::Anonymous,
                StatusCode::UNAUTHORIZED,
            ),
            ("/api/v1/hosts/woven-installers", Who::Admin, StatusCode::OK),
            (
                "/api/v1/hosts/woven-installers",
                Who::Operator,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/v1/hosts/woven-installers",
                Who::ServiceAccount,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/v1/hosts/woven-installers",
                Who::Anonymous,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "/api/v1/hosts/woven-installers/install-sh",
                Who::Admin,
                StatusCode::OK,
            ),
            (
                "/api/v1/hosts/woven-installers/woven-bundle.json",
                Who::Admin,
                StatusCode::OK,
            ),
            (
                "/api/v1/hosts/woven-installers/woven-zip-x86_64-pc-windows-msvc",
                Who::Admin,
                StatusCode::NOT_FOUND,
            ),
            (
                "/api/v1/hosts/woven-installers/install-sh",
                Who::Operator,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/v1/hosts/woven-installers/install-sh",
                Who::Owner,
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/v1/hosts/woven-installers/install-sh",
                Who::Anonymous,
                StatusCode::UNAUTHORIZED,
            ),
        ];
        let cases: Vec<_> = rows
            .iter()
            .map(|(path, who, expect)| case(Method::GET, path, *who, Relation::Own, *expect))
            .collect();
        authz_cases(&world, &cases).await;

        let cookie = world.session_for(Who::Admin).await.unwrap();
        let listed = world
            .app
            .send(
                Call::get("/api/v1/hosts/woven-installers")
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(listed.body["status"], "verified");
        let files = listed.body["files"].as_array().unwrap();
        assert!(files.iter().any(|f| f["key"] == "install-sh"
            && f["role"] == "install_script"
            && f["os"] == "linux"));
        assert!(
            files
                .iter()
                .any(|f| f["role"] == "woven" && f["kind"] == "tarball" && f["target"] == LINUX)
        );
        let status = world
            .app
            .send(
                Call::get("/api/v1/updates/woven-bundle")
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(status.body["source"], "server");
        assert_eq!(status.body["release_fallback"], false);
        assert_eq!(status.body["location"]["source"], "boot_config");
        assert_eq!(status.body["fallback_hosts"], 0);

        let download = world
            .app
            .send(
                Call::get("/api/v1/hosts/woven-installers/install-sh")
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(
            download.headers["content-disposition"],
            "attachment; filename=\"install.sh\""
        );
        assert_eq!(download.headers["x-content-type-options"], "nosniff");
        assert!(
            world
                .app
                .audit
                .actions()
                .contains(&"host.installer_download")
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unverified_bundle_offers_no_installers() {
    with_each_backend(|db, _| async move {
        let (world, _) = woven_support::rig(db).await;
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let listed = world
            .app
            .send(
                Call::get("/api/v1/hosts/woven-installers")
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(listed.status, StatusCode::OK);
        assert_eq!(listed.body["status"], "verifying");
        assert_eq!(listed.body["files"], serde_json::json!([]));
        let download = world
            .app
            .send(
                Call::get("/api/v1/hosts/woven-installers/install-sh")
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(download.status, StatusCode::CONFLICT);
        assert_eq!(download.body["code"], "bundle_unavailable");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_woven_source_settings_need_system_update() {
    with_each_backend(|db, _| async move {
        let (mut world, settings) = woven_support::rig(db).await;
        world
            .add_user("setmgr", &[USER_ROLE_ID], &[Verb::SettingsManage])
            .await;
        let patch = async |world: &World, who: Who, body: serde_json::Value| {
            let cookie = world.session_for(who).await.unwrap();
            world
                .app
                .send(
                    Call::new(Method::PATCH, "/api/v1/settings")
                        .ip(78)
                        .cookie(&cookie)
                        .json(body)
                        .build(),
                )
                .await
        };
        for key in ["updates.woven_source", "updates.woven_release_fallback"] {
            let value = if key.ends_with("source") {
                json!("release")
            } else {
                json!(true)
            };
            let refused = patch(&world, Who::Named("setmgr"), json!({ key: value.clone() })).await;
            assert_eq!(refused.status, StatusCode::FORBIDDEN, "{key}");
            assert!(
                refused.body["errors"][key]
                    .as_str()
                    .unwrap()
                    .contains("system.update")
            );
            let done = patch(&world, Who::Admin, json!({ key: value })).await;
            assert_eq!(done.status, StatusCode::OK, "{key}: {:?}", done.body);
            assert!(world.app.audit.events().iter().any(|e| {
                e.action == "setting.update"
                    && e.outcome == AuditOutcome::Success
                    && e.target == Some(("setting", key.to_owned()))
            }));
        }
        assert_eq!(
            settings.get::<String>("updates.woven_source").unwrap(),
            "release"
        );
        assert!(
            settings
                .get::<bool>("updates.woven_release_fallback")
                .unwrap()
        );

        let unknown = patch(
            &world,
            Who::Admin,
            json!({ "updates.woven_source": "mirror" }),
        )
        .await;
        assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
        let boot = patch(
            &world,
            Who::Admin,
            json!({ "updates.woven_bundle_dir": "/srv/bundle" }),
        )
        .await;
        assert_eq!(boot.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            boot.body["errors"]["updates.woven_bundle_dir"],
            "is not a runtime setting"
        );
    })
    .await;
}
