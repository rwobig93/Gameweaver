//! Woven update pushes end to end: the push routes, the target re-check, the command a fake
//! Woven receives over the real listener, the download route's gate and busy answer, the
//! release fallback's audit and server-side verification, and the routes' authorization.
//!
//! The signed bundle fixture lists files whose contents cannot be reproduced and no new
//! bundle may be signed, so the bundle is loaded through `load_unsigned_for_tests` at the
//! server's own version (0.0.0) and hosts report a pre-release of it. Woven's own checks of
//! the signed fixtures run in gw-woven's update tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven_session.rs"]
mod woven_session;
#[path = "support/woven.rs"]
mod woven_support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use auth_support::Call;
use authz::{Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_db::repo::commands::{self as states, CommandRepo};
use gw_db::repo::hosts::{HostInventory, HostTelemetryRepo, SqlHostRepo};
use gw_db::repo::roles::ADMIN_ROLE_ID;
use gw_protocol::command::CommandKind;
use gw_server::auth::{now, timestamp};
use gw_server::updates::check::{CACHE_FILE, CheckCache};
use gw_server::updates::self_update::{Fetch, FetchFuture};
use gw_server::woven::commands::stored_kind;
use gw_server::woven::hub::HubConfig;
use gw_server::woven::update_source::SourceTargets;
use gw_server::woven::update_target::UpdateTargets;
use gw_server::woven::updates::MAX_UPDATE_DOWNLOADS;
use gw_testkit::fake_woven::open_tls;
use gw_update::Scope;
use gw_update::manifest::{Artifact, ArtifactKey};
use harness::with_each_backend;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use totp_rs::{Algorithm, Builder, Secret};
use tower::ServiceExt;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve};
use woven_support::{exec, rig};

const LINUX: &str = "x86_64-unknown-linux-musl";
const BUNDLED: &str = "0.0.0";
const OLDER: &str = "0.0.0-rc.1";
const TARBALL: &[u8] = b"woven tarball bytes";

fn tarball_key() -> String {
    format!("woven-tarball-{LINUX}")
}

fn sha(bytes: &[u8]) -> String {
    gw_common::hash::digest_reader(bytes, gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../gw-update/tests/fixtures/manifests")
            .join(name),
    )
    .unwrap()
}

/// Load the world's bundle (version 0.0.0) from `files` without a signature check.
async fn load_bundle(world: &World, dir: &Path, files: &[(String, &str, &[u8])]) {
    let bundle_dir = dir.join("woven-bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(
        bundle_dir.join("woven-bundle.json"),
        b"{\"bundle\":\"test\"}",
    )
    .unwrap();
    std::fs::write(bundle_dir.join("woven-bundle.json.minisig2"), b"signature").unwrap();
    let mut entries = Vec::new();
    for (key, name, bytes) in files {
        std::fs::write(bundle_dir.join(name), bytes).unwrap();
        entries.push((
            ArtifactKey::parse(key).unwrap(),
            Artifact::new(
                Scope::WovenBundle,
                key,
                name,
                &sha(bytes),
                bytes.len() as u64,
            )
            .unwrap(),
        ));
    }
    let status = world
        .app
        .state
        .woven()
        .unwrap()
        .bundle()
        .load_unsigned_for_tests(bundle_dir, entries)
        .await;
    assert!(status.verified().is_some(), "{status:?}");
}

struct Rig {
    world: World,
    port: u16,
    handle: gw_server::woven::listener::ListenerHandle,
    scratch: tempfile::TempDir,
    admin: String,
}

impl Rig {
    async fn new(db: gw_db::Db) -> Self {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        accept_prereleases(&world);
        let admin = world.session_for(Who::Admin).await.unwrap();
        Self {
            world,
            port,
            handle,
            scratch: tempfile::tempdir().unwrap(),
            admin,
        }
    }

    /// Enroll a host, connect a fake Woven at `version` and report a tarball install.
    async fn host(&self, ip: u8, version: &str, failed: &[&str]) -> (Identity, FakeWoven) {
        let identity = Identity::enroll(&self.world, ip).await;
        let mut report = hello(version);
        report.failed_versions = failed.iter().map(|v| (*v).to_owned()).collect();
        let woven = FakeWoven::connect(self.port, &identity, report).await;
        inventory(&self.world, &identity.host_id, "tarball").await;
        (identity, woven)
    }

    async fn push(&self, host: &str, body: Value) -> auth_support::Reply {
        self.world
            .app
            .send(
                Call::post(&format!("/api/v1/hosts/{host}/woven-update"))
                    .cookie(&self.admin)
                    .json(body)
                    .build(),
            )
            .await
    }

    async fn settings(&self, body: Value) {
        let reply = self
            .world
            .app
            .send(
                Call::new(Method::PATCH, "/api/v1/settings")
                    .cookie(&self.admin)
                    .json(body)
                    .build(),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
    }

    async fn stop(self) {
        woven_session::stop(&self.world, self.handle).await;
    }
}

async fn inventory(world: &World, host: &str, kind: &str) {
    SqlHostRepo::new(world.db().clone())
        .set_inventory(
            host,
            &HostInventory {
                json: "{}",
                at: &timestamp(now()),
                install_kind: kind,
                target: LINUX,
            },
        )
        .await
        .unwrap();
}

/// `GET path` over the Woven listener with `identity`'s client certificate; the status,
/// `Retry-After` and body.
async fn download(port: u16, identity: &Identity, path: &str) -> (u16, Option<String>, Vec<u8>) {
    let mut stream = open_tls(port, identity).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(WAIT, stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .ok();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head[9..12].parse().unwrap();
    let retry = head.lines().find_map(|l| {
        l.to_ascii_lowercase()
            .strip_prefix("retry-after:")
            .map(|v| v.trim().to_owned())
    });
    let body = raw[split + 4..].to_vec();
    (status, retry, body)
}

fn route(version: &str, key: &str) -> String {
    format!("/woven/v1/updates/{version}/{key}")
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::large_futures)]
async fn a_bundle_push_reaches_only_its_host_and_the_download_is_gated() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        load_bundle(
            &rig.world,
            rig.scratch.path(),
            &[(tarball_key(), "gw-woven.tar.gz", TARBALL)],
        )
        .await;
        let (target, mut woven) = rig.host(41, OLDER, &[]).await;
        let (bystander, _other) = rig.host(42, OLDER, &[]).await;
        let host = target.host_id.as_str();

        // The page showed another version: the target changed.
        let stale = rig.push(host, json!({ "version": "0.0.1" })).await;
        assert_eq!(stale.status, StatusCode::CONFLICT, "{stale:?}");
        assert_eq!(stale.body["code"], "update_target_changed");

        let pushed = rig.push(host, json!({ "version": BUNDLED })).await;
        assert_eq!(pushed.status, StatusCode::ACCEPTED, "{pushed:?}");
        assert_eq!(pushed.body["source"], "server");
        let command_id = pushed.body["command_id"].as_str().unwrap().to_owned();

        let again = rig.push(host, json!({ "version": BUNDLED })).await;
        assert_eq!(again.body["code"], "woven_update_in_progress", "{again:?}");

        // Woven receives the bundle manifest and its own key; the URL is the update route.
        let sent = woven.command().await;
        let CommandKind::WovenUpdate {
            manifest,
            artifact_url,
            signature,
            artifact_key,
        } = sent.kind
        else {
            panic!("not a woven update: {sent:?}");
        };
        assert_eq!(manifest, "{\"bundle\":\"test\"}");
        assert_eq!(signature, "signature");
        assert_eq!(artifact_key, tarball_key());
        assert_eq!(artifact_url, route(BUNDLED, &tarball_key()));
        let row = rig
            .world
            .app
            .state
            .woven()
            .unwrap()
            .commands()
            .repo()
            .get(&command_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.expect_version.as_deref(), Some(BUNDLED));
        assert!(matches!(
            stored_kind(&row),
            Some(CommandKind::WovenUpdate { .. })
        ));
        let audited = rig
            .world
            .app
            .audit
            .events()
            .into_iter()
            .find(|e| e.action == "host.woven_update")
            .expect("the push is audited");
        assert_eq!(audited.actor.kind(), "user");
        let changes = audited.changes.unwrap();
        assert_eq!(changes["source"], "server");
        assert_eq!(changes["version"], BUNDLED);

        // The host with the dispatched update downloads its artifact.
        let (status, _, body) = download(rig.port, &target, &route(BUNDLED, &tarball_key())).await;
        assert_eq!(status, 200);
        assert_eq!(body, TARBALL);
        // Everyone and everything else gets 404.
        for (who, path) in [
            (&bystander, route(BUNDLED, &tarball_key())),
            (&target, route("0.0.1", &tarball_key())),
            (&target, route(BUNDLED, &format!("woven-deb-{LINUX}"))),
            (&target, route(BUNDLED, "install-sh")),
            (&target, route(BUNDLED, "..%2Fwoven-bundle.json")),
        ] {
            let (status, _, _) = download(rig.port, who, &path).await;
            assert_eq!(status, 404, "{path}");
        }
        let anonymous = gw_server::woven::updates::routes()
            .with_state(rig.world.app.state.clone())
            .oneshot(
                axum::http::Request::get(route(BUNDLED, &tarball_key()))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(anonymous.status(), StatusCode::NOT_FOUND);

        // With every download slot taken, the host is told to retry.
        let push = rig.world.app.state.woven().unwrap().update_push();
        let held: Vec<_> = (0..MAX_UPDATE_DOWNLOADS)
            .map(|_| push.try_download_slot().unwrap())
            .collect();
        let (status, retry, _) = download(rig.port, &target, &route(BUNDLED, &tarball_key())).await;
        assert_eq!(status, 503);
        assert_eq!(retry.as_deref(), Some("5"));
        drop(held);

        // The new version's hello settles the command; the download closes with it.
        woven.close().await;
        let _woven = FakeWoven::connect(rig.port, &target, hello(BUNDLED)).await;
        let commands = Arc::clone(rig.world.app.state.woven().unwrap().commands());
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let row = commands.get(&command_id).await.unwrap().unwrap();
            if row.state == states::SUCCEEDED {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{row:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (status, _, _) = download(rig.port, &target, &route(BUNDLED, &tarball_key())).await;
        assert_eq!(status, 404);
        rig.stop().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::large_futures)]
async fn failed_newer_and_bulk_hosts_get_their_own_answers() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        load_bundle(
            &rig.world,
            rig.scratch.path(),
            &[(tarball_key(), "gw-woven.tar.gz", TARBALL)],
        )
        .await;
        let (failed, _a) = rig.host(43, OLDER, &[BUNDLED]).await;
        let (newer, _b) = rig.host(44, "0.0.1", &[]).await;
        let (ready, _c) = rig.host(45, OLDER, &[]).await;

        let warned = rig
            .push(&failed.host_id, json!({ "version": BUNDLED }))
            .await;
        assert_eq!(warned.status, StatusCode::CONFLICT);
        assert_eq!(warned.body["code"], "update_previously_failed");
        let ahead = rig
            .push(&newer.host_id, json!({ "version": BUNDLED }))
            .await;
        assert_eq!(ahead.body["code"], "update_unavailable");
        assert!(
            ahead.body["message"].as_str().unwrap().contains("newer"),
            "{ahead:?}"
        );

        let bulk = rig
            .world
            .app
            .send(
                Call::post("/api/v1/hosts/woven-update")
                    .cookie(&rig.admin)
                    .json(json!({
                        "host_ids": [failed.host_id, newer.host_id, ready.host_id, ready.host_id],
                        "version": BUNDLED,
                    }))
                    .build(),
            )
            .await;
        assert_eq!(bulk.status, StatusCode::OK, "{bulk:?}");
        let hosts = bulk.body["hosts"].as_array().unwrap();
        assert_eq!(hosts.len(), 3, "duplicates are pushed once");
        assert_eq!(hosts[0]["outcome"], "skipped");
        assert_eq!(hosts[0]["code"], "update_previously_failed");
        assert_eq!(hosts[1]["reason"], "newer_than_target");
        assert_eq!(hosts[2]["outcome"], "queued");
        assert_eq!(hosts[2]["source"], "server");

        // A single push may repeat a failed version once confirmed.
        let confirmed = rig
            .push(
                &failed.host_id,
                json!({ "version": BUNDLED, "confirm_previously_failed": true }),
            )
            .await;
        assert_eq!(confirmed.status, StatusCode::ACCEPTED, "{confirmed:?}");

        // A bulk push naming a host the caller may not manage queues nothing.
        let none = rig
            .world
            .app
            .send(
                Call::post("/api/v1/hosts/woven-update")
                    .cookie(&rig.admin)
                    .json(
                        json!({ "host_ids": [newer.host_id, "no-such-host"], "version": BUNDLED }),
                    )
                    .build(),
            )
            .await;
        assert_eq!(none.status, StatusCode::NOT_FOUND, "{none:?}");
        rig.stop().await;
    })
    .await;
}

/// Writes release files with other bytes than the manifest lists.
struct TamperedFetch(Arc<AtomicUsize>);

impl Fetch for TamperedFetch {
    fn artifact<'a>(
        &'a self,
        artifact: &'a Artifact,
        dir: &'a Path,
    ) -> FetchFuture<'a, std::path::PathBuf> {
        Box::pin(async move {
            let path = dir.join(artifact.file_name());
            std::fs::write(&path, b"not the release artifact").map_err(|e| e.to_string())?;
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(path)
        })
    }

    fn bytes<'a>(&'a self, _url: &'a str, _cap: usize) -> FetchFuture<'a, Vec<u8>> {
        Box::pin(async { Err("no network in tests".to_owned()) })
    }

    fn content_length<'a>(&'a self, _url: &'a str) -> FetchFuture<'a, u64> {
        Box::pin(async { Err("no network in tests".to_owned()) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_fallback_push_is_audited_and_a_tampered_cache_is_never_served() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db).await;
        // The bundle lacks the host's artifact, so the opt-in fallback offers the release.
        load_bundle(
            &rig.world,
            rig.scratch.path(),
            &[("install-sh".to_owned(), "install.sh", b"#!/bin/sh\n")],
        )
        .await;
        rig.settings(json!({ "updates.woven_release_fallback": true })).await;
        let state = &rig.world.app.state;
        let cache_path = state.config.paths.data_dir.join(CACHE_FILE);
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        let cache = CheckCache {
            manifest: Some(fixture("release-1.3.0.json")),
            signature: Some(fixture("release-1.3.0.json.minisig2")),
            ..CheckCache::default()
        };
        std::fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();
        let woven = state.woven().unwrap();
        let targets = Arc::new(SourceTargets::new(
            Arc::clone(woven.bundle()),
            state.settings.clone(),
            cache_path,
            rig.scratch.path().join("no-status.json"),
        ));
        targets.refresh_release().await;
        woven.set_update_targets(Arc::clone(&targets) as Arc<dyn UpdateTargets>);
        let fetches = Arc::new(AtomicUsize::new(0));
        woven
            .update_push()
            .set_fetch(Arc::new(TamperedFetch(Arc::clone(&fetches))));

        let (target, mut fake) = rig.host(46, OLDER, &[]).await;
        // The signed release fixture ships Woven for deb on Linux, not for the tarball.
        inventory(&rig.world, &target.host_id, "deb").await;
        let pushed = rig.push(&target.host_id, json!({ "version": "1.3.0" })).await;
        assert_eq!(pushed.status, StatusCode::ACCEPTED, "{pushed:?}");
        assert_eq!(pushed.body["source"], "release_fallback");
        let audited = rig
            .world
            .app
            .audit
            .events()
            .into_iter()
            .find(|e| e.action == "host.woven_update")
            .unwrap();
        assert_eq!(audited.changes.unwrap()["source"], "release_fallback");
        let sent = fake.command().await;
        assert!(
            matches!(&sent.kind, CommandKind::WovenUpdate { manifest, .. } if *manifest == fixture("release-1.3.0.json"))
        );

        // Woven and its helper package are fetched; neither matches the signed manifest, so
        // neither is served or kept.
        let deadline = tokio::time::Instant::now() + WAIT;
        while fetches.load(Ordering::SeqCst) < 2 {
            assert!(tokio::time::Instant::now() < deadline, "the artifacts were never fetched");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (status, retry, _) =
            download(rig.port, &target, &route("1.3.0", &format!("woven-deb-{LINUX}"))).await;
        assert_eq!(status, 503);
        assert_eq!(retry.as_deref(), Some("5"));
        let cached = state
            .config
            .paths
            .data_dir
            .join("woven-release")
            .join("1.3.0");
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let leftovers: Vec<_> = std::fs::read_dir(&cached)
                .map_or_default(|d| d.flatten().map(|e| e.file_name()).collect());
            if leftovers.is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "a tampered file stayed cached: {leftovers:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        rig.stop().await;
    })
    .await;
}

fn totp(secret: &str) -> String {
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap()
        .generate(u64::try_from(now().unix_timestamp()).unwrap())
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn pushes_need_host_manage_and_a_fresh_second_factor() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        // The seeded hosts run 0.1.0, newer than the bundle: an allowed push is refused with
        // 409 after authorization passed.
        let one = "/api/v1/hosts/{host}/woven-update";
        let many = "/api/v1/hosts/woven-update";
        let auto = "/api/v1/updates/woven-auto-rollout";
        let body: fn(&authz::Ctx) -> Value = |_| json!({ "version": "0.0.0" });
        let bulk: fn(&authz::Ctx) -> Value =
            |ctx| json!({ "host_ids": [ctx.host], "version": "0.0.0" });
        let post = Method::POST;
        let cases = vec![
            case(
                post.clone(),
                one,
                Who::Owner,
                Relation::Own,
                StatusCode::CONFLICT,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::Admin,
                Relation::Other,
                StatusCode::CONFLICT,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::ServiceAccount,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::Unrelated,
                Relation::Own,
                StatusCode::NOT_FOUND,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::Owner,
                Relation::Other,
                StatusCode::NOT_FOUND,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::Admin,
                Relation::Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(body),
            case(
                post.clone(),
                one,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(body),
            case(
                post.clone(),
                many,
                Who::Owner,
                Relation::Own,
                StatusCode::OK,
            )
            .with_body(bulk),
            case(
                post.clone(),
                many,
                Who::Admin,
                Relation::Other,
                StatusCode::OK,
            )
            .with_body(bulk),
            case(
                post.clone(),
                many,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(bulk),
            case(
                post.clone(),
                many,
                Who::Owner,
                Relation::Other,
                StatusCode::NOT_FOUND,
            )
            .with_body(bulk),
            case(
                post.clone(),
                many,
                Who::Admin,
                Relation::Unknown,
                StatusCode::NOT_FOUND,
            )
            .with_body(bulk),
            case(
                post.clone(),
                many,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(bulk),
            case(Method::GET, auto, Who::Admin, Relation::Own, StatusCode::OK),
            case(
                Method::GET,
                auto,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                Method::GET,
                auto,
                Who::Owner,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                Method::GET,
                auto,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                post.clone(),
                "/api/v1/updates/woven-auto-rollout/resume",
                Who::Admin,
                Relation::Own,
                StatusCode::CONFLICT,
            ),
            case(
                post.clone(),
                "/api/v1/updates/woven-auto-rollout/resume",
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                post.clone(),
                "/api/v1/updates/woven-auto-rollout/cancel",
                Who::Admin,
                Relation::Own,
                StatusCode::CONFLICT,
            ),
            case(
                post.clone(),
                "/api/v1/updates/woven-auto-rollout/cancel",
                Who::Owner,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
        ];
        authz_cases(&world, &cases).await;

        // The automatic update setting needs system.update.
        let operator = world.session_for(Who::Operator).await.unwrap();
        let denied = world
            .app
            .send(
                Call::new(Method::PATCH, "/api/v1/settings")
                    .cookie(&operator)
                    .json(json!({ "updates.woven_auto_update": true }))
                    .build(),
            )
            .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{denied:?}");
        assert!(!settings.get::<bool>("updates.woven_auto_update").unwrap());

        // An account with MFA and a stale second factor must step up.
        let (alice, password) = world.app.user_with_roles("alice", &[ADMIN_ROLE_ID]).await;
        let (_, cookie) = world.app.login("alice", &password, 91).await;
        let cookie = cookie.unwrap();
        let begun = world
            .app
            .send(
                Call::post("/api/v1/me/mfa/totp/begin")
                    .cookie(&cookie)
                    .json(json!({ "password": password }))
                    .build(),
            )
            .await;
        let secret = begun.body["secret"].as_str().unwrap().to_owned();
        let confirmed = world
            .app
            .send(
                Call::post("/api/v1/me/mfa/totp/confirm")
                    .cookie(&cookie)
                    .json(json!({ "code": totp(&secret) }))
                    .build(),
            )
            .await;
        assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
        exec(
            &db,
            "UPDATE sessions SET mfa_verified_at = ? WHERE user_id = ?",
            "UPDATE sessions SET mfa_verified_at = $1 WHERE user_id = $2",
            &timestamp(now() - time::Duration::minutes(11)),
            &alice.id,
        )
        .await;
        let host = &world.entities.host_own;
        for (path, body) in [
            (
                format!("/api/v1/hosts/{host}/woven-update"),
                json!({ "version": "0.0.0" }),
            ),
            (
                "/api/v1/hosts/woven-update".to_owned(),
                json!({ "host_ids": [host], "version": "0.0.0" }),
            ),
            (
                "/api/v1/updates/woven-auto-rollout/resume".to_owned(),
                json!({}),
            ),
            (
                "/api/v1/updates/woven-auto-rollout/cancel".to_owned(),
                json!({}),
            ),
        ] {
            let stale = world
                .app
                .send(Call::post(&path).cookie(&cookie).json(body).build())
                .await;
            assert_eq!(stale.status, StatusCode::FORBIDDEN, "{path}: {stale:?}");
            assert_eq!(stale.body["code"], "mfa_stepup_required", "{path}");
        }
        let setting = world
            .app
            .send(
                Call::new(Method::PATCH, "/api/v1/settings")
                    .cookie(&cookie)
                    .json(json!({ "updates.woven_auto_update": true }))
                    .build(),
            )
            .await;
        assert_eq!(setting.body["code"], "mfa_stepup_required", "{setting:?}");

        // With the updates toggle off, the stale session passes to the target check.
        let admin = world.session_for(Who::Admin).await.unwrap();
        let toggled = world
            .app
            .send(
                Call::new(Method::PATCH, "/api/v1/settings")
                    .cookie(&admin)
                    .json(json!({ "auth.stepup.updates": false }))
                    .build(),
            )
            .await;
        assert_eq!(toggled.status, StatusCode::OK, "{toggled:?}");
        let passed = world
            .app
            .send(
                Call::post(&format!("/api/v1/hosts/{host}/woven-update"))
                    .cookie(&cookie)
                    .json(json!({ "version": "0.0.0" }))
                    .build(),
            )
            .await;
        assert_eq!(passed.status, StatusCode::CONFLICT, "{passed:?}");
        assert_eq!(passed.body["code"], "update_unavailable");
    })
    .await;
}

/// The test bundle is at the server's own version, so the older hosts run its pre-release, which
/// the default minimum Woven version would turn away.
fn accept_prereleases(world: &World) {
    world
        .app
        .state
        .woven()
        .unwrap()
        .hub()
        .set_config(HubConfig {
            min_woven_version: format!("{BUNDLED}-0"),
            ..HubConfig::default()
        });
}
