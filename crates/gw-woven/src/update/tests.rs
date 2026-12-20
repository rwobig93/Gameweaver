//! Woven-side update checks against the signed manifest fixtures of gw-update (verified with the test keys), and
//! everything after verification with plans built in the test: the signed fixtures list
//! artifacts whose contents cannot be reproduced and no new fixture may be signed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_update::manifest::{Artifact, ArtifactKey, Scope};
use gw_update::records::{
    Attempt, DbSnapshot, Duty, HealthReport, PublishedStatus, RECORD_SCHEMA, RestoreReport,
    UpdateAction, UpdateRequest,
};
use gw_update::{Component, InstallKind, Target, TrustState, Version};

use super::*;
use crate::install::download::{Body, ByteSource, FetchError, Opened};
use crate::keystore::Principal;

const LINUX: &str = "x86_64-unknown-linux-musl";

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../gw-update/tests/fixtures/manifests")
            .join(name),
    )
    .unwrap()
}

fn sha(bytes: &[u8]) -> String {
    gw_common::hash::digest_reader(bytes, gw_common::hash::HashAlgorithm::Sha256)
        .unwrap()
        .to_hex()
}

fn key(text: &str) -> ArtifactKey {
    ArtifactKey::parse(text).unwrap()
}

struct Rig {
    _dir: tempfile::TempDir,
    paths: UpdatePaths,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = UpdatePaths {
            spool: dir.path().join("updates"),
            status_file: dir.path().join("status").join("woven.json"),
            install_kind_files: vec![dir.path().join("install-kind")],
            state_dir: dir.path().join("state"),
        };
        std::fs::create_dir_all(paths.status_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&paths.state_dir).unwrap();
        Self { _dir: dir, paths }
    }

    fn publish(&self, trust: TrustState, attempt: Option<Attempt>) {
        let status = PublishedStatus {
            schema: RECORD_SCHEMA,
            component: Component::Woven,
            trust,
            attempt,
        };
        std::fs::write(
            &self.paths.status_file,
            serde_json::to_vec(&status).unwrap(),
        )
        .unwrap();
    }

    fn updater(
        &self,
        installed: Installed,
        sources: Arc<dyn UpdateSources>,
        helper: Arc<dyn HelperControl>,
    ) -> Updater {
        Updater::new(self.paths.clone(), installed, helper, sources).with_timing(UpdateTiming {
            drain: Duration::from_millis(200),
            download_window: Duration::from_secs(5),
            retry_pause: Duration::from_millis(20),
            status_poll: Duration::from_millis(20),
            helper_wait: Duration::from_secs(10),
        })
    }
}

fn installed(version: &str, kind: InstallKind) -> Installed {
    Installed {
        version: v(version),
        kind: Some(kind),
        target: Target::from_triple(LINUX),
    }
}

fn bundle_command(artifact_key: &str) -> UpdateCommand {
    UpdateCommand {
        manifest: fixture("woven-bundle-1.3.0.json"),
        signature: fixture("woven-bundle-1.3.0.json.minisig2"),
        artifact_key: artifact_key.to_owned(),
    }
}

fn release_command(name: &str, artifact_key: &str) -> UpdateCommand {
    UpdateCommand {
        manifest: fixture(name),
        signature: fixture(&format!("{name}.minisig2")),
        artifact_key: artifact_key.to_owned(),
    }
}

fn code(result: Result<UpdatePlan, CommandError>) -> String {
    match result {
        Ok(plan) => panic!("expected a refusal, got {plan:?}"),
        Err(e) => e.code,
    }
}

struct Nothing;

impl UpdateSources for Nothing {
    fn open(&self, _: &Version, _: &ArtifactKey) -> Result<Box<dyn ByteSource>, String> {
        Err("no server in this test".into())
    }
}

#[derive(Default)]
struct Helper {
    starts: AtomicU32,
    running: bool,
    /// Published on start: the attempt for this version ends in this phase.
    publish: Mutex<Option<(PathBuf, Version, &'static str)>>,
}

impl HelperControl for Helper {
    fn start(&self) -> Result<(), String> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if let Some((file, to, end)) = self.publish.lock().unwrap().clone() {
            let mut attempt = Attempt::new(UpdateAction::Apply, v("1.2.0"), to.clone(), None, None);
            match end {
                "confirmed" => {
                    attempt.mark_applied().unwrap();
                    attempt
                        .confirm(&HealthReport {
                            version: to,
                            confirmed_at: jiff::Timestamp::now(),
                        })
                        .unwrap();
                }
                _ => attempt.fail("the helper refused the artifact").unwrap(),
            }
            let status = PublishedStatus {
                schema: RECORD_SCHEMA,
                component: Component::Woven,
                trust: TrustState::default(),
                attempt: Some(attempt),
            };
            std::fs::write(file, serde_json::to_vec(&status).unwrap()).unwrap();
        }
        Ok(())
    }

    fn is_running(&self) -> Result<bool, String> {
        Ok(self.running)
    }
}

// ----- verification against the signed fixtures ---------------------------------------------

#[test]
fn a_signed_bundle_for_this_host_verifies() {
    let rig = Rig::new();
    let updater = rig.updater(
        installed("1.2.0", InstallKind::Tarball),
        Arc::new(Nothing),
        Arc::new(Helper::default()),
    );
    let plan = updater
        .verify(
            &bundle_command(&format!("woven-tarball-{LINUX}")),
            &TrustState::default(),
        )
        .unwrap();
    assert_eq!(plan.version, v("1.3.0"));
    assert_eq!(plan.files.len(), 1);
    assert_eq!(plan.files[0].0, key(&format!("woven-tarball-{LINUX}")));

    // A release manifest is accepted as well; deb hosts also take the helper package from it.
    let deb = rig.updater(
        installed("1.2.0", InstallKind::Deb),
        Arc::new(Nothing),
        Arc::new(Helper::default()),
    );
    let plan = deb
        .verify(
            &release_command("release-1.3.0.json", &format!("woven-deb-{LINUX}")),
            &TrustState::default(),
        )
        .unwrap();
    let keys: Vec<String> = plan.files.iter().map(|(k, _)| k.to_string()).collect();
    assert_eq!(
        keys,
        [
            format!("woven-deb-{LINUX}"),
            format!("update-helper-deb-{LINUX}")
        ]
    );
}

#[test]
fn another_install_kind_or_target_is_refused() {
    let rig = Rig::new();
    let deb = rig.updater(
        installed("1.2.0", InstallKind::Deb),
        Arc::new(Nothing),
        Arc::new(Helper::default()),
    );
    for asked in [
        format!("woven-tarball-{LINUX}"),
        "woven-zip-x86_64-pc-windows-msvc".to_owned(),
        format!("update-helper-deb-{LINUX}"),
        format!("server-deb-{LINUX}"),
        String::new(),
        "../woven".to_owned(),
    ] {
        assert_eq!(
            code(deb.verify(&bundle_command(&asked), &TrustState::default())),
            codes::ARTIFACT_KEY_MISMATCH,
            "{asked}"
        );
    }
    let unmanaged = rig.updater(
        Installed {
            kind: None,
            ..installed("1.2.0", InstallKind::Deb)
        },
        Arc::new(Nothing),
        Arc::new(Helper::default()),
    );
    assert_eq!(
        code(unmanaged.verify(
            &bundle_command(&format!("woven-deb-{LINUX}")),
            &TrustState::default()
        )),
        codes::UNMANAGED_INSTALL
    );
}

#[test]
fn older_replayed_foreign_tampered_and_far_versions_are_refused() {
    let rig = Rig::new();
    let own = format!("woven-deb-{LINUX}");
    let at = |version: &str| {
        rig.updater(
            installed(version, InstallKind::Deb),
            Arc::new(Nothing),
            Arc::new(Helper::default()),
        )
    };
    let refused = |updater: &Updater, command: &UpdateCommand, trust: &TrustState, why: &str| {
        let err = updater.verify(command, trust).unwrap_err();
        assert_eq!(err.code, codes::UPDATE_REFUSED, "{why}: {err}");
        err.message
    };
    let none = TrustState::default();
    // A downgrade and a reinstall of the same version.
    refused(&at("1.4.0"), &bundle_command(&own), &none, "downgrade");
    refused(&at("1.3.0"), &bundle_command(&own), &none, "same version");
    // Older than a version the helper already saw: a replayed manifest.
    let newer = gw_update::verify(
        fixture("release-1.4.0-next.json").as_bytes(),
        fixture("release-1.4.0-next.json.minisig2").as_bytes(),
        &v("1.2.0"),
        &none,
        gw_update::Purpose::WovenUpdate,
    )
    .unwrap();
    let mut seen = TrustState::default();
    seen.record(&newer);
    let message = refused(&at("1.2.0"), &bundle_command(&own), &seen, "replay");
    assert!(message.contains("already seen"), "{message}");
    // More than one major version up.
    refused(
        &at("1.2.0"),
        &release_command("release-3.0.0.json", &own),
        &none,
        "major jump",
    );
    // A key this build does not embed.
    refused(
        &at("1.2.0"),
        &release_command("release-1.3.0-foreign.json", &own),
        &none,
        "foreign key",
    );
    // A manifest changed after signing.
    let mut tampered = bundle_command(&own);
    tampered.manifest = tampered.manifest.replace("1.3.0", "1.3.1");
    refused(&at("1.2.0"), &tampered, &none, "tampered manifest");
    // A signature of another manifest.
    let mut swapped = bundle_command(&own);
    swapped.signature = fixture("release-1.3.0.json.minisig2");
    refused(&at("1.2.0"), &swapped, &none, "swapped signature");
}

// ----- after verification ----------------------------------------------------------------------

struct Piece(Option<Vec<u8>>);

impl Body for Piece {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>> {
        Box::pin(std::future::ready(Ok(self.0.take())))
    }
}

struct File {
    bytes: Vec<u8>,
    busy: Arc<AtomicU32>,
}

impl ByteSource for File {
    fn open(&self, _from: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
        Box::pin(async move {
            if self
                .busy
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(FetchError::Transient("the host answered 503".into()));
            }
            Ok(Opened {
                offset: 0,
                total: Some(self.bytes.len() as u64),
                body: Box::new(Piece(Some(self.bytes.clone()))),
            })
        })
    }
}

/// The server's update route as a map of key to bytes; the first `busy` opens answer 503.
#[derive(Default)]
struct Served {
    files: HashMap<String, Vec<u8>>,
    busy: Arc<AtomicU32>,
    asked: Mutex<Vec<String>>,
}

impl UpdateSources for Served {
    fn open(&self, version: &Version, key: &ArtifactKey) -> Result<Box<dyn ByteSource>, String> {
        self.asked.lock().unwrap().push(route(version, key));
        let bytes = self
            .files
            .get(&key.to_string())
            .cloned()
            .ok_or("not served")?;
        Ok(Box::new(File {
            bytes,
            busy: Arc::clone(&self.busy),
        }))
    }
}

#[derive(Default)]
struct Ctx {
    busy: bool,
    phases: Mutex<Vec<String>>,
}

impl UpdateContext for Ctx {
    fn progress<'a>(&'a self, phase: &'a str, _: Option<u8>, _: &'a str) -> BoxFuture<'a, ()> {
        let mut phases = self.phases.lock().unwrap();
        if phases.last().map(String::as_str) != Some(phase) {
            phases.push(phase.to_owned());
        }
        Box::pin(std::future::ready(()))
    }

    fn touch(&self) {}

    fn is_cancelled(&self) -> bool {
        false
    }

    fn drain(&self, _: Duration) -> BoxFuture<'_, Option<Box<dyn Send + Sync>>> {
        let guard = (!self.busy).then(|| Box::new(()) as Box<dyn Send + Sync>);
        Box::pin(std::future::ready(guard))
    }

    fn snapshot_woven<'a>(&'a self, dest: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(
            async move { std::fs::write(dest, b"woven.db snapshot").map_err(|e| e.to_string()) },
        )
    }
}

/// A plan as `verify` would return it, over files whose hashes the test knows.
fn plan(files: &[(&str, &str, &[u8])]) -> (UpdatePlan, Served) {
    let mut served = Served::default();
    let mut list = Vec::new();
    for (key_text, name, bytes) in files {
        served.files.insert((*key_text).to_owned(), bytes.to_vec());
        list.push((
            key(key_text),
            Artifact::new(
                Scope::WovenBundle,
                key_text,
                name,
                &sha(bytes),
                bytes.len() as u64,
            )
            .unwrap(),
        ));
    }
    (
        UpdatePlan {
            version: v("1.3.0"),
            files: list,
        },
        served,
    )
}

fn deb_files() -> Vec<(&'static str, &'static str, &'static [u8])> {
    vec![
        (
            "woven-deb-x86_64-unknown-linux-musl",
            "gameweaver-woven_1.3.0_amd64.deb",
            b"woven package",
        ),
        (
            "update-helper-deb-x86_64-unknown-linux-musl",
            "gameweaver-update-helper_1.3.0_amd64.deb",
            b"helper package",
        ),
    ]
}

#[tokio::test]
async fn a_verified_update_is_staged_snapshotted_and_handed_over() {
    let rig = Rig::new();
    let (plan, served) = plan(&deb_files());
    served.busy.store(2, Ordering::SeqCst);
    let served = Arc::new(served);
    let helper = Arc::new(Helper::default());
    *helper.publish.lock().unwrap() =
        Some((rig.paths.status_file.clone(), v("1.3.0"), "confirmed"));
    let updater = rig.updater(
        installed("1.2.0", InstallKind::Deb),
        Arc::clone(&served) as Arc<dyn UpdateSources>,
        Arc::clone(&helper) as Arc<dyn HelperControl>,
    );
    let ctx = Ctx::default();
    let command = bundle_command("woven-deb-x86_64-unknown-linux-musl");
    updater.execute(&ctx, &command, &plan).await.unwrap();

    assert_eq!(helper.starts.load(Ordering::SeqCst), 1);
    assert_eq!(
        *ctx.phases.lock().unwrap(),
        ["downloading", "staging", "restarting"]
    );
    // Both files came from the fixed update route, after two busy answers.
    assert_eq!(
        *served.asked.lock().unwrap().last().unwrap(),
        "/woven/v1/updates/1.3.0/update-helper-deb-x86_64-unknown-linux-musl"
    );
    let spool = &rig.paths.spool;
    assert_eq!(
        std::fs::read(spool.join("gameweaver-woven_1.3.0_amd64.deb")).unwrap(),
        b"woven package"
    );
    assert_eq!(
        std::fs::read(spool.join("gameweaver-update-helper_1.3.0_amd64.deb")).unwrap(),
        b"helper package"
    );
    assert_eq!(
        std::fs::read_to_string(spool.join(MANIFEST_FILE)).unwrap(),
        command.manifest
    );
    let request: UpdateRequest =
        serde_json::from_slice(&std::fs::read(spool.join(UpdateRequest::FILE_NAME)).unwrap())
            .unwrap();
    assert_eq!(request.component, Component::Woven);
    assert_eq!(request.action, UpdateAction::Apply);
    assert_eq!(request.to, v("1.3.0"));
    assert_eq!(
        request.artifact.as_deref(),
        Some("gameweaver-woven_1.3.0_amd64.deb")
    );
    assert_eq!(request.health_timeout_secs, Some(HEALTH_TIMEOUT_SECS));
    let snapshot: DbSnapshot = request.db_snapshot.unwrap();
    assert_eq!(snapshot.sha256, sha(b"woven.db snapshot"));
    assert_eq!(Path::new(&snapshot.path), spool.join(SNAPSHOT_FILE));
}

#[tokio::test]
async fn a_tampered_artifact_is_refused_before_anything_is_handed_over() {
    let rig = Rig::new();
    let (plan, mut served) = plan(&deb_files()[..1]);
    served.files.insert(
        "woven-deb-x86_64-unknown-linux-musl".into(),
        b"woven pack4ge".to_vec(),
    );
    let helper = Arc::new(Helper::default());
    let updater = rig.updater(
        installed("1.2.0", InstallKind::Deb),
        Arc::new(served),
        Arc::clone(&helper) as Arc<dyn HelperControl>,
    );
    let err = updater
        .execute(
            &Ctx::default(),
            &bundle_command("woven-deb-x86_64-unknown-linux-musl"),
            &plan,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::DOWNLOAD_FAILED, "{err}");
    assert!(err.message.contains("hash"), "{err}");
    assert_eq!(helper.starts.load(Ordering::SeqCst), 0);
    assert!(!rig.paths.spool.join(UpdateRequest::FILE_NAME).exists());
    assert!(
        !rig.paths
            .spool
            .join("gameweaver-woven_1.3.0_amd64.deb")
            .exists()
    );
}

#[tokio::test]
async fn a_drain_timeout_fails_busy_and_a_helper_refusal_fails_the_update() {
    let rig = Rig::new();
    let (plan, served) = plan(&deb_files()[..1]);
    let served = Arc::new(served);
    let helper = Arc::new(Helper::default());
    let updater = rig.updater(
        installed("1.2.0", InstallKind::Tarball),
        Arc::clone(&served) as Arc<dyn UpdateSources>,
        Arc::clone(&helper) as Arc<dyn HelperControl>,
    );
    let command = bundle_command("woven-deb-x86_64-unknown-linux-musl");
    let busy = Ctx {
        busy: true,
        ..Ctx::default()
    };
    let err = updater.execute(&busy, &command, &plan).await.unwrap_err();
    assert_eq!(err.code, codes::BUSY);
    assert_eq!(helper.starts.load(Ordering::SeqCst), 0);
    assert!(!rig.paths.spool.join(UpdateRequest::FILE_NAME).exists());

    *helper.publish.lock().unwrap() = Some((rig.paths.status_file.clone(), v("1.3.0"), "failed"));
    let err = updater
        .execute(&Ctx::default(), &command, &plan)
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::UPDATE_FAILED);
    assert!(err.message.contains("refused the artifact"), "{err}");
}

#[tokio::test]
async fn an_open_attempt_blocks_a_new_update() {
    let rig = Rig::new();
    let mut open = Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
    open.mark_applied().unwrap();
    rig.publish(TrustState::default(), Some(open));
    let updater = rig.updater(
        installed("1.2.0", InstallKind::Tarball),
        Arc::new(Nothing),
        Arc::new(Helper::default()),
    );
    let err = updater
        .run(
            &Ctx::default(),
            &bundle_command(&format!("woven-tarball-{LINUX}")),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, codes::UPDATE_IN_PROGRESS);
}

// ----- boot ------------------------------------------------------------------------------------

#[test]
fn an_interrupted_attempt_starts_the_helper_in_recover_mode() {
    let rig = Rig::new();
    let mut applied = Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
    applied.mark_applied().unwrap();
    rig.publish(TrustState::default(), Some(applied));
    let helper = Helper::default();
    let report = boot(&rig.paths, &v("1.3.0"), &helper, Principal::CurrentUser);
    assert!(report.recovered);
    assert_eq!(helper.starts.load(Ordering::SeqCst), 1);
    assert_eq!(report.duty, Duty::ConfirmHealth);
    assert!(report.confirms_health());

    // A running helper is left alone.
    let running = Helper {
        running: true,
        ..Helper::default()
    };
    let report = boot(&rig.paths, &v("1.3.0"), &running, Principal::CurrentUser);
    assert!(!report.recovered);
    assert_eq!(running.starts.load(Ordering::SeqCst), 0);
}

#[test]
fn a_rollback_restores_woven_db_once_and_never_touches_runtime_db() {
    let rig = Rig::new();
    let state = &rig.paths.state_dir;
    std::fs::create_dir_all(&rig.paths.spool).unwrap();
    std::fs::write(rig.paths.spool.join(SNAPSHOT_FILE), b"old woven.db").unwrap();
    std::fs::write(state.join(WOVEN_DB_FILE), b"new woven.db").unwrap();
    std::fs::write(state.join("woven.db-wal"), b"new wal").unwrap();
    std::fs::write(state.join("runtime.db"), b"runtime").unwrap();
    let snapshot = DbSnapshot {
        kind: DbKind::Sqlite,
        path: rig
            .paths
            .spool
            .join(SNAPSHOT_FILE)
            .to_string_lossy()
            .into_owned(),
        sha256: sha(b"old woven.db"),
        taken_at: jiff::Timestamp::now(),
        audit_high_water: 0,
    };
    let mut attempt = Attempt::new(
        UpdateAction::Apply,
        v("1.2.0"),
        v("1.3.0"),
        Some(snapshot),
        None,
    );
    attempt.mark_applied().unwrap();
    attempt.start_restore().unwrap();
    rig.publish(TrustState::default(), Some(attempt));
    let helper = Helper {
        running: true,
        ..Helper::default()
    };

    let report = boot(&rig.paths, &v("1.2.0"), &helper, Principal::CurrentUser);
    assert_eq!(report.duty, Duty::RestoreDatabase);
    assert_eq!(report.restored, Some(Ok(())));
    assert!(report.confirms_health());
    assert_eq!(
        std::fs::read(state.join(WOVEN_DB_FILE)).unwrap(),
        b"old woven.db"
    );
    assert!(!state.join("woven.db-wal").exists());
    assert_eq!(std::fs::read(state.join("runtime.db")).unwrap(), b"runtime");
    let restore: RestoreReport = serde_json::from_slice(
        &std::fs::read(rig.paths.spool.join(RestoreReport::FILE_NAME)).unwrap(),
    )
    .unwrap();
    assert!(restore.ok);
    assert_eq!(restore.snapshot_sha256, sha(b"old woven.db"));

    // Booting again during the same rollback does not restore a second time.
    std::fs::write(state.join(WOVEN_DB_FILE), b"written after the restore").unwrap();
    let again = boot(&rig.paths, &v("1.2.0"), &helper, Principal::CurrentUser);
    assert_eq!(again.restored, Some(Ok(())));
    assert_eq!(
        std::fs::read(state.join(WOVEN_DB_FILE)).unwrap(),
        b"written after the restore"
    );
}

#[test]
fn a_snapshot_that_changed_or_lies_outside_the_spool_is_not_restored() {
    let rig = Rig::new();
    let state = &rig.paths.state_dir;
    std::fs::create_dir_all(&rig.paths.spool).unwrap();
    std::fs::write(rig.paths.spool.join(SNAPSHOT_FILE), b"changed").unwrap();
    std::fs::write(state.join(WOVEN_DB_FILE), b"current").unwrap();
    for (path, why) in [
        (rig.paths.spool.join(SNAPSHOT_FILE), "hash"),
        (state.join("elsewhere.sqlite"), "spool"),
    ] {
        let snapshot = DbSnapshot {
            kind: DbKind::Sqlite,
            path: path.to_string_lossy().into_owned(),
            sha256: sha(b"original"),
            taken_at: jiff::Timestamp::now(),
            audit_high_water: 0,
        };
        let mut attempt = Attempt::new(
            UpdateAction::Apply,
            v("1.2.0"),
            v("1.3.0"),
            Some(snapshot),
            None,
        );
        attempt.mark_applied().unwrap();
        attempt.start_restore().unwrap();
        rig.publish(TrustState::default(), Some(attempt));
        let helper = Helper {
            running: true,
            ..Helper::default()
        };
        let report = boot(&rig.paths, &v("1.2.0"), &helper, Principal::CurrentUser);
        assert!(matches!(report.restored, Some(Err(_))), "{why}");
        assert!(!report.confirms_health(), "{why}");
        assert_eq!(
            std::fs::read(state.join(WOVEN_DB_FILE)).unwrap(),
            b"current"
        );
    }
}

#[test]
fn hello_mirrors_only_ended_attempts_and_the_failed_versions() {
    let mut attempt = Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
    attempt.mark_applied().unwrap();
    let mut trust = TrustState::default();
    trust.record_failed(v("1.3.0"));
    let status = |attempt: &Attempt| PublishedStatus {
        schema: RECORD_SCHEMA,
        component: Component::Woven,
        trust: trust.clone(),
        attempt: Some(attempt.clone()),
    };
    let (outcome, failed) = mirror(Some(&status(&attempt)));
    assert!(outcome.is_none(), "an open attempt is not an outcome");
    assert_eq!(failed, ["1.3.0"]);
    attempt
        .complete_rollback(&HealthReport {
            version: v("1.2.0"),
            confirmed_at: jiff::Timestamp::now(),
        })
        .unwrap();
    let (outcome, _) = mirror(Some(&status(&attempt)));
    let outcome = outcome.unwrap();
    assert_eq!(
        outcome.phase,
        gw_protocol::envelope::UpdatePhase::RolledBack
    );
    assert_eq!(
        (outcome.from_version.as_str(), outcome.to_version.as_str()),
        ("1.2.0", "1.3.0")
    );
    assert_eq!(mirror(None), (None, Vec::new()));
}
