//! Automatic Woven updates after a server update, driven run by run with a test clock against
//! fake Woven hosts on the real listener: off by default, the settle delay, the canary and
//! the batches, skipped hosts, pause on failure with a notification, busy hosts queued again,
//! resume, cancel, hosts that connect later, restarts (a fresh instance per run), a server
//! rollback and the `release` source.
//!
//! The bundle is loaded through `load_unsigned_for_tests` at the server's own version (0.0.0),
//! since no new bundle may be signed; hosts report a pre-release of it.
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

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_support::Call;
use authz::{Who, World};
use axum::http::{Method, StatusCode};
use gw_db::repo::commands::{self as states};
use gw_db::repo::hosts::{HostInventory, HostTelemetryRepo, SqlHostRepo};
use gw_db::repo::notifications::{NotificationRepo, SqlNotificationRepo};
use gw_db::repo::woven_auto_rollouts::{SqlWovenAutoRolloutRepo, WovenAutoRolloutRepo};
use gw_protocol::event::Outcome;
use gw_server::auth::{now, timestamp};
use gw_server::woven::auto_rollout::AutoRollout;
use gw_server::woven::hub::HubConfig;
use gw_update::Scope;
use gw_update::manifest::{Artifact, ArtifactKey};
use gw_update::records::{Attempt, HealthReport, PublishedStatus, RECORD_SCHEMA, UpdateAction};
use gw_update::{Component, TrustState, Version};
use harness::with_each_backend;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;
use woven_session::{FakeWoven, Identity, WAIT, hello, serve};
use woven_support::rig;

const LINUX: &str = "x86_64-unknown-linux-musl";
const BUNDLED: &str = "0.0.0";
const OLDER: &str = "0.0.0-rc.1";

fn sha(bytes: &[u8]) -> String {
    gw_common::hash::digest_reader(bytes, gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

async fn load_bundle(world: &World, dir: &Path) {
    let bundle_dir = dir.join("woven-bundle");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(bundle_dir.join("woven-bundle.json"), b"{}").unwrap();
    std::fs::write(bundle_dir.join("woven-bundle.json.minisig2"), b"signature").unwrap();
    let key = format!("woven-tarball-{LINUX}");
    let bytes = b"woven tarball";
    std::fs::write(bundle_dir.join("gw-woven.tar.gz"), bytes).unwrap();
    let entries = vec![(
        ArtifactKey::parse(&key).unwrap(),
        Artifact::new(
            Scope::WovenBundle,
            &key,
            "gw-woven.tar.gz",
            &sha(bytes),
            bytes.len() as u64,
        )
        .unwrap(),
    )];
    let status = world
        .app
        .state
        .woven()
        .unwrap()
        .bundle()
        .load_unsigned_for_tests(bundle_dir, entries)
        .await;
    assert!(status.verified().is_some());
}

struct Host {
    identity: Identity,
    woven: Option<FakeWoven>,
}

struct Rig {
    world: World,
    port: u16,
    handle: gw_server::woven::listener::ListenerHandle,
    scratch: tempfile::TempDir,
    admin: String,
    clock: Arc<Mutex<OffsetDateTime>>,
    booted_at: OffsetDateTime,
}

impl Rig {
    async fn new(db: gw_db::Db) -> Self {
        let (world, _) = rig(db).await;
        let (port, handle) = serve(&world).await;
        accept_prereleases(&world);
        let admin = world.session_for(Who::Admin).await.unwrap();
        let scratch = tempfile::tempdir().unwrap();
        load_bundle(&world, scratch.path()).await;
        let booted_at = now();
        Self {
            world,
            port,
            handle,
            scratch,
            admin,
            clock: Arc::new(Mutex::new(booted_at)),
            booted_at,
        }
    }

    fn status_file(&self) -> PathBuf {
        self.scratch.path().join("server-status.json")
    }

    /// A fresh instance per run, as after a server restart.
    async fn tick(&self) -> Vec<String> {
        let clock = Arc::clone(&self.clock);
        let rollout = AutoRollout::for_state(&self.world.app.state)
            .unwrap()
            .with_booted_at(self.booted_at)
            .with_status_file(self.status_file())
            .with_clock(move || *clock.lock().unwrap());
        rollout.tick().await.unwrap().pushed
    }

    fn advance(&self, minutes: i64) {
        *self.clock.lock().unwrap() += time::Duration::minutes(minutes);
    }

    async fn host(&self, ip: u8, version: &str, failed: &[&str]) -> Host {
        let identity = Identity::enroll(&self.world, ip).await;
        let woven = self.connect(&identity, version, failed).await;
        Host {
            identity,
            woven: Some(woven),
        }
    }

    async fn connect(&self, identity: &Identity, version: &str, failed: &[&str]) -> FakeWoven {
        let mut report = hello(version);
        report.failed_versions = failed.iter().map(|v| (*v).to_owned()).collect();
        let woven = FakeWoven::connect(self.port, identity, report).await;
        SqlHostRepo::new(self.world.db().clone())
            .set_inventory(
                &identity.host_id,
                &HostInventory {
                    json: "{}",
                    at: &timestamp(now()),
                    install_kind: "tarball",
                    target: LINUX,
                },
            )
            .await
            .unwrap();
        woven
    }

    /// The host restarts on the bundled version: its update succeeds.
    async fn updated(&self, host: &mut Host) {
        host.woven.take().unwrap().close().await;
        host.woven = Some(self.connect(&host.identity, BUNDLED, &[]).await);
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

    async fn api(&self, method: Method, path: &str) -> auth_support::Reply {
        self.world
            .app
            .send(Call::new(method, path).cookie(&self.admin).build())
            .await
    }

    async fn view(&self) -> Value {
        let reply = self
            .api(Method::GET, "/api/v1/updates/woven-auto-rollout")
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{reply:?}");
        reply.body
    }

    fn host_state(view: &Value, host: &str) -> (String, Option<String>) {
        let row = view["rollout"]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["host_id"] == host)
            .unwrap_or_else(|| panic!("{host} is not in the rollout: {view}"));
        (
            row["state"].as_str().unwrap().to_owned(),
            row["reason"].as_str().map(str::to_owned),
        )
    }

    async fn command_state(&self, view: &Value, host: &str, state: &str) {
        let id = view["rollout"]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["host_id"] == host)
            .and_then(|h| h["command_id"].as_str())
            .unwrap()
            .to_owned();
        let commands = Arc::clone(self.world.app.state.woven().unwrap().commands());
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let row = commands.get(&id).await.unwrap().unwrap();
            if row.state == state {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "{row:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn stop(self) {
        woven_session::stop(&self.world, self.handle).await;
    }
}

fn command_uuid(view: &Value, host: &str) -> Uuid {
    let id = view["rollout"]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["host_id"] == host)
        .and_then(|h| h["command_id"].as_str())
        .unwrap();
    Uuid::parse_str(id).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::large_futures)]
async fn a_rollout_waits_runs_a_canary_then_batches_and_pauses_on_failure() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let mut hosts = Vec::new();
        for ip in 50..57 {
            hosts.push(rig.host(ip, OLDER, &[]).await);
        }
        let failed_before = rig.host(57, OLDER, &[BUNDLED]).await;
        let ahead = rig.host(58, "0.0.1", &[]).await;
        let id = |h: &Host| h.identity.host_id.clone();

        // Off by default: a confirmed server pushes nothing.
        assert_eq!(rig.tick().await, Vec::<String>::new());
        assert!(rig.view().await["rollout"].is_null());
        assert_eq!(rig.view().await["enabled"], false);

        rig.settings(json!({ "updates.woven_auto_update": true }))
            .await;
        let view = rig.view().await;
        let preview = view["preview"].as_array().unwrap();
        assert!(
            preview
                .iter()
                .any(|p| p["host_id"] == id(&hosts[0]) && p["eligible"] == true)
        );
        assert!(
            preview
                .iter()
                .any(|p| p["host_id"] == id(&ahead) && p["reason"] == "newer_than_target")
        );

        // The settle delay counts from the server's start on the version.
        assert_eq!(rig.tick().await, Vec::<String>::new());
        assert_eq!(rig.view().await["rollout"]["state"], "waiting");
        rig.advance(29);
        assert_eq!(rig.tick().await, Vec::<String>::new());
        rig.advance(2);
        let canary = rig.tick().await;
        assert_eq!(canary.len(), 1, "a canary of one host");
        let view = rig.view().await;
        assert_eq!(view["rollout"]["state"], "running");
        assert_eq!(
            Rig::host_state(&view, &id(&failed_before)).1.as_deref(),
            Some("previously_failed")
        );
        assert_eq!(
            Rig::host_state(&view, &id(&ahead)).1.as_deref(),
            Some("newer_than_target")
        );
        let audited = rig
            .world
            .app
            .audit
            .events()
            .into_iter()
            .find(|e| e.action == "host.woven_update")
            .unwrap();
        assert_eq!(audited.actor.kind(), "system");
        assert_eq!(audited.changes.unwrap()["reason"], "auto_update");

        // Nothing more moves until the canary finished.
        assert_eq!(rig.tick().await, Vec::<String>::new());
        let canary_index = hosts.iter().position(|h| id(h) == canary[0]).unwrap();
        rig.updated(&mut hosts[canary_index]).await;
        rig.command_state(&view, &canary[0], states::SUCCEEDED)
            .await;

        // Then batches of up to five.
        let batch = rig.tick().await;
        assert_eq!(batch.len(), 5);
        let view = rig.view().await;
        let mut batch_hosts: Vec<usize> = batch
            .iter()
            .map(|b| hosts.iter().position(|h| &id(h) == b).unwrap())
            .collect();
        // One fails, one is busy, the rest succeed.
        let failing = batch_hosts.remove(0);
        let busy = batch_hosts.remove(0);
        let failing_id = id(&hosts[failing]);
        let busy_id = id(&hosts[busy]);
        for (index, code) in [(failing, "update_failed"), (busy, "busy")] {
            let expected = command_uuid(&view, &id(&hosts[index]));
            let woven = hosts[index].woven.as_mut().unwrap();
            let command = woven.command().await;
            assert_eq!(command.command_id, expected);
            woven
                .result(
                    command.command_id,
                    Outcome::Failed {
                        code: code.into(),
                        message: format!("{code} in test"),
                    },
                )
                .await;
        }
        for index in batch_hosts {
            rig.updated(&mut hosts[index]).await;
            rig.command_state(&view, &id(&hosts[index]), states::SUCCEEDED)
                .await;
        }
        rig.command_state(&view, &failing_id, states::FAILED).await;
        rig.command_state(&view, &busy_id, states::FAILED).await;

        // The failure pauses the rollout and tells the admins; the busy host waits again.
        assert_eq!(rig.tick().await, Vec::<String>::new());
        let view = rig.view().await;
        assert_eq!(view["rollout"]["state"], "paused");
        assert!(
            view["rollout"]["pause_reason"]
                .as_str()
                .unwrap()
                .contains(&failing_id)
        );
        assert_eq!(Rig::host_state(&view, &failing_id).0, "failed");
        assert_eq!(Rig::host_state(&view, &busy_id).0, "queued");
        let notes = SqlNotificationRepo::new(db.clone())
            .list_for_user(&rig.world.admin.0.id, false, None, 50)
            .await
            .unwrap();
        assert!(
            notes
                .iter()
                .any(|n| n.title.contains("automatic Woven update paused")),
            "{notes:?}"
        );
        assert!(
            rig.tick().await.is_empty(),
            "a paused rollout pushes nothing"
        );

        // A host that connects later is queued while the rollout is open.
        let late = rig.host(59, OLDER, &[]).await;
        rig.tick().await;
        assert_eq!(Rig::host_state(&rig.view().await, &id(&late)).0, "queued");

        // Resume: the busy host and the rest go out.
        let resumed = rig
            .api(Method::POST, "/api/v1/updates/woven-auto-rollout/resume")
            .await;
        assert_eq!(resumed.status, StatusCode::NO_CONTENT, "{resumed:?}");
        let next = rig.tick().await;
        assert!(next.contains(&busy_id), "{next:?}");
        assert!(next.contains(&id(&late)), "{next:?}");
        let view = rig.view().await;
        let busy_row = view["rollout"]["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["host_id"] == busy_id.as_str())
            .unwrap()
            .clone();
        assert_eq!(busy_row["attempts"], 2);

        // Turning the setting off cancels the rollout; running updates are left alone.
        rig.settings(json!({ "updates.woven_auto_update": false }))
            .await;
        assert_eq!(rig.tick().await, Vec::<String>::new());
        let view = rig.view().await;
        assert_eq!(view["rollout"]["state"], "cancelled");
        let open = SqlWovenAutoRolloutRepo::new(db.clone())
            .open()
            .await
            .unwrap();
        assert!(open.is_none());
        drop(late);
        drop(failed_before);
        drop(ahead);
        rig.stop().await;
    })
    .await;
}

fn rolled_back_status(server: &str, failed_to: &str) -> PublishedStatus {
    let mut attempt = Attempt::new(
        UpdateAction::Apply,
        Version::parse(server).unwrap(),
        Version::parse(failed_to).unwrap(),
        None,
        None,
    );
    attempt.mark_applied().unwrap();
    attempt
        .complete_rollback(&HealthReport {
            version: Version::parse(server).unwrap(),
            confirmed_at: jiff::Timestamp::now(),
        })
        .unwrap();
    PublishedStatus {
        schema: RECORD_SCHEMA,
        component: Component::Server,
        trust: TrustState::default(),
        attempt: Some(attempt),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_rollback_or_the_release_source_pushes_nothing() {
    with_each_backend(|db, _| async move {
        let rig = Rig::new(db.clone()).await;
        let _host = rig.host(60, OLDER, &[]).await;
        rig.settings(json!({ "updates.woven_auto_update": true }))
            .await;
        rig.tick().await;
        assert_eq!(rig.view().await["rollout"]["state"], "waiting");

        // The server is rolled back to this version during the settle delay.
        std::fs::write(
            rig.status_file(),
            serde_json::to_vec(&rolled_back_status(BUNDLED, "0.0.1")).unwrap(),
        )
        .unwrap();
        rig.advance(31);
        assert_eq!(rig.tick().await, Vec::<String>::new());
        let view = rig.view().await;
        assert_eq!(view["rollout"]["state"], "cancelled");
        assert!(
            view["rollout"]["pause_reason"]
                .as_str()
                .unwrap()
                .contains("rolled back")
        );
        assert_eq!(rig.tick().await, Vec::<String>::new());

        // With the release source, nothing is pushed either.
        std::fs::remove_file(rig.status_file()).unwrap();
        rig.settings(json!({ "updates.woven_source": "release" }))
            .await;
        assert_eq!(rig.tick().await, Vec::<String>::new());
        assert_eq!(rig.view().await["rollout"]["state"], "cancelled");
        rig.settings(json!({ "updates.woven_source": "server" }))
            .await;

        // Back on the bundle source, the setting started after the settle delay acts at once.
        let pushed = rig.tick().await;
        assert_eq!(pushed.len(), 1);
        let cancel = rig
            .api(Method::POST, "/api/v1/updates/woven-auto-rollout/cancel")
            .await;
        assert_eq!(cancel.status, StatusCode::NO_CONTENT, "{cancel:?}");
        assert_eq!(rig.view().await["rollout"]["state"], "cancelled");
        rig.stop().await;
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
