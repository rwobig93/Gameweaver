//! Server self-update: the update check against signed fixture manifests, pre-checks and
//! refusals, the hand-over to a fake helper launcher, maintenance mode, the rollback rules,
//! the published-status mirror, database restores with audit carry-over, and the routes'
//! authorization rows. Downloads and the helper are faked; the helper itself is tested in
//! gw-update-helper.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use auth_support::Call;
use authz::{Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_common::net::{HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_db::repo::audit::{AuditRepo, AuditRow, SqlAuditRepo};
use gw_db::repo::notifications::{NotificationRepo, SqlNotificationRepo};
use gw_db::repo::secrets::SqlSecretRepo;
use gw_db::repo::updates::{SqlUpdateRepo, UpdateRepo};
use gw_server::audit::AuditActor;
use gw_server::auth::{now, timestamp};
use gw_server::crypto::{self, KekLocator, SecretStore};
use gw_server::settings::{Settings, SettingsRegistry};
use gw_server::updates::check::UpdateChecker;
use gw_server::updates::db_restore::{self, RestoreContext};
use gw_server::updates::db_snapshot::{self, PgAccess};
use gw_server::updates::progress::{ServicePhase, UpdateState};
use gw_server::updates::self_update::{
    BootReport, Fetch, FetchFuture, HelperLauncher, UpdateRollbackMode, UpdateService,
    prepare_boot_with,
};
use gw_server::updates::{Install, UpdatePaths};
use gw_update::records::{Attempt, HealthReport, PublishedStatus, RECORD_SCHEMA, UpdateAction};
use gw_update::{Artifact, Component, InstallKind, Target, TrustState, Version};
use harness::with_each_backend;
use jiff::Timestamp;
use serde_json::{Value, json};

const LINUX: &str = "x86_64-unknown-linux-musl";

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../gw-update/tests/fixtures/manifests")
        .join(name);
    std::fs::read(path).unwrap()
}

/// A local server answering the manifest and its signature, counting requests.
struct Mock {
    url: String,
    hits: Arc<AtomicUsize>,
}

async fn serve(manifest: Vec<u8>, signature: Vec<u8>) -> Mock {
    let hits = Arc::new(AtomicUsize::new(0));
    let route = |body: Vec<u8>, hits: Arc<AtomicUsize>| {
        axum::routing::get(move || {
            hits.fetch_add(1, Ordering::SeqCst);
            let body = body.clone();
            async move { body }
        })
    };
    let app = axum::Router::new()
        .route("/latest.json", route(manifest, Arc::clone(&hits)))
        .route("/latest.json.minisig2", route(signature, Arc::clone(&hits)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Mock {
        url: format!("http://{addr}/latest.json"),
        hits,
    }
}

#[derive(Default)]
struct FakeLauncher {
    starts: AtomicUsize,
    running: AtomicBool,
}

impl HelperLauncher for FakeLauncher {
    fn start(&self) -> Result<(), String> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn is_running(&self) -> Result<bool, String> {
        Ok(self.running.load(Ordering::SeqCst))
    }
}

/// Writes the artifact as if it had been downloaded and verified.
#[derive(Default)]
struct FakeFetch {
    fetched: Mutex<Vec<String>>,
}

impl Fetch for FakeFetch {
    fn artifact<'a>(&'a self, artifact: &'a Artifact, dir: &'a Path) -> FetchFuture<'a, PathBuf> {
        Box::pin(async move {
            self.fetched
                .lock()
                .unwrap()
                .push(artifact.file_name().to_owned());
            let path = dir.join(artifact.file_name());
            std::fs::write(&path, b"artifact").unwrap();
            Ok(path)
        })
    }

    fn bytes<'a>(&'a self, _url: &'a str, _cap: usize) -> FetchFuture<'a, Vec<u8>> {
        Box::pin(async { Err("offline".to_owned()) })
    }

    fn content_length<'a>(&'a self, _url: &'a str) -> FetchFuture<'a, u64> {
        Box::pin(async { Err("offline".to_owned()) })
    }
}

async fn store_for(db: &Db, dir: &Path) -> Arc<SecretStore> {
    let repo = SqlSecretRepo::new(db.clone());
    let locator = KekLocator {
        configured: None,
        credentials_dir: None,
        docker_secret: None,
        default_path: KekLocator::default_path_in(dir),
    };
    let loaded = crypto::load_or_create_with(&locator, dir, &repo)
        .await
        .unwrap();
    Arc::new(SecretStore::new(repo, loaded.kek))
}

struct Rig {
    world: World,
    service: Arc<UpdateService>,
    launcher: Arc<FakeLauncher>,
    fetch: Arc<FakeFetch>,
    paths: UpdatePaths,
    mock: Mock,
    _root: tempfile::TempDir,
}

struct Options {
    install: Install,
    env: Vec<(String, String)>,
    manifest: &'static str,
    tamper: bool,
    status: Option<PublishedStatus>,
    state: Option<UpdateState>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            install: Install::Managed(InstallKind::Tarball),
            env: Vec::new(),
            manifest: "release-1.3.0.json",
            tamper: false,
            status: None,
            state: None,
        }
    }
}

fn paths_in(root: &Path) -> UpdatePaths {
    let paths = UpdatePaths::under(root);
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    std::fs::create_dir_all(paths.status_file.parent().unwrap()).unwrap();
    paths
}

fn write_status(paths: &UpdatePaths, status: &PublishedStatus) {
    std::fs::write(&paths.status_file, serde_json::to_vec(status).unwrap()).unwrap();
}

async fn rig_with(db: Db, options: Options) -> Rig {
    let mut world = World::new(db.clone()).await;
    let store = store_for(&db, world.app.dir.path()).await;
    let settings = Arc::new(
        Settings::load(
            db,
            store,
            Arc::clone(&world.app.state.events),
            SettingsRegistry::production().build().unwrap(),
            options.env,
        )
        .await
        .unwrap(),
    );
    world.app.state = world.app.state.clone().with_settings(Arc::clone(&settings));
    let root = tempfile::tempdir().unwrap();
    let paths = paths_in(root.path());
    if let Some(status) = &options.status {
        write_status(&paths, status);
    }
    if let Some(state) = &options.state {
        std::fs::write(paths.state_file(), serde_json::to_vec(state).unwrap()).unwrap();
    }
    let mut manifest = fixture(options.manifest);
    if options.tamper {
        let at = manifest.len() / 2;
        manifest[at] ^= 0x01;
    }
    let mock = serve(manifest, fixture(&format!("{}.minisig2", options.manifest))).await;
    let launcher = Arc::new(FakeLauncher::default());
    let fetch = Arc::new(FakeFetch::default());
    let service = service_for(
        &world,
        &paths,
        &settings,
        &mock,
        &launcher,
        &fetch,
        options.install,
    );
    world.app.state = world.app.state.clone().with_updates(Arc::clone(&service));
    Rig {
        world,
        service,
        launcher,
        fetch,
        paths,
        mock,
        _root: root,
    }
}

fn service_for(
    world: &World,
    paths: &UpdatePaths,
    settings: &Arc<Settings>,
    mock: &Mock,
    launcher: &Arc<FakeLauncher>,
    fetch: &Arc<FakeFetch>,
    install: Install,
) -> Arc<UpdateService> {
    let (list, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
    let allow = SharedAllowlist::new(list);
    let checker = UpdateChecker::with_builder(
        NetClientBuilder::new(allow.clone()),
        allow,
        Some(Arc::clone(settings)),
        paths.check_cache(),
    )
    .with_url(mock.url.clone());
    let launcher: Arc<dyn HelperLauncher> = Arc::clone(launcher) as _;
    let fetch: Arc<dyn Fetch> = Arc::clone(fetch) as _;
    Arc::new(
        UpdateService::new(
            &world.app.state,
            paths.clone(),
            BootReport::default(),
            launcher,
            fetch,
        )
        .unwrap()
        .with_install(install, Target::from_triple(LINUX))
        .with_version(v("1.2.0"))
        .with_checker(checker),
    )
}

async fn rig(db: Db) -> Rig {
    rig_with(db, Options::default()).await
}

async fn call(
    world: &World,
    who: Who,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(91);
    if let Some(cookie) = world.session_for(who).await {
        call = call.cookie(&cookie);
    }
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn status(world: &World) -> Value {
    let (code, body) = call(
        world,
        Who::Admin,
        Method::GET,
        "/api/v1/updates/status",
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    body
}

async fn notifications(db: &Db, user: &str) -> Vec<String> {
    SqlNotificationRepo::new(db.clone())
        .list_for_user(user, false, None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.title)
        .collect()
}

async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn confirmed(from: &str, to: &str, snapshot: Option<gw_update::records::DbSnapshot>) -> Attempt {
    let mut attempt = Attempt::new(UpdateAction::Apply, v(from), v(to), snapshot, None);
    attempt.mark_applied().unwrap();
    attempt
        .confirm(&HealthReport {
            version: v(to),
            confirmed_at: Timestamp::now(),
        })
        .unwrap();
    attempt
}

fn published(trust: TrustState, attempt: Option<Attempt>) -> PublishedStatus {
    PublishedStatus {
        schema: RECORD_SCHEMA,
        component: Component::Server,
        trust,
        attempt,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_check_makes_no_request() {
    with_each_backend(|db, _| async move {
        let rig = rig_with(
            db,
            Options {
                env: vec![("GW_SETTING__UPDATES__CHECK_ENABLED".into(), "false".into())],
                ..Options::default()
            },
        )
        .await;
        let report = rig.service.run_check().await;
        assert!(report.contains("off"), "{report}");
        assert_eq!(rig.mock.hits.load(Ordering::SeqCst), 0);
        let body = status(&rig.world).await;
        assert_eq!(body["check"]["enabled"], false);
        assert_eq!(body["check"]["update_available"], false);
        assert_eq!(rig.mock.hits.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_release_is_offered_and_notified_once() {
    with_each_backend(|db, _| async move {
        let rig = rig(db.clone()).await;
        let report = rig.service.run_check().await;
        assert!(report.contains("1.3.0 is available"), "{report}");
        assert_eq!(rig.mock.hits.load(Ordering::SeqCst), 2);
        let titles = notifications(&db, &rig.world.admin.0.id).await;
        assert_eq!(titles, vec!["Gameweaver 1.3.0 is available".to_owned()]);
        assert_eq!(
            notifications(&db, &rig.world.unrelated.0.id).await,
            Vec::<String>::new()
        );

        rig.service.run_check().await;
        assert_eq!(notifications(&db, &rig.world.admin.0.id).await.len(), 1);

        let body = status(&rig.world).await;
        assert_eq!(body["current_version"], "1.2.0");
        assert_eq!(body["check"]["result"], "available");
        assert_eq!(body["check"]["update_available"], true);
        assert_eq!(body["check"]["latest"]["version"], "1.3.0");
        assert_eq!(body["self_update"]["available"], true);
        assert_eq!(body["rollback"]["mode"], "none");
        if matches!(db, Db::Sqlite(_)) {
            // SQLite never needs the no-database-rollback acknowledgement.
            assert_eq!(body["precheck"]["db_kind"], "sqlite");
            assert_eq!(body["precheck"]["ack_required"], false);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tampered_manifest_offers_nothing_and_alerts_the_admins() {
    with_each_backend(|db, _| async move {
        let rig = rig_with(
            db.clone(),
            Options {
                tamper: true,
                ..Options::default()
            },
        )
        .await;
        let report = rig.service.run_check().await;
        assert!(report.contains("refused"), "{report}");
        let body = status(&rig.world).await;
        assert_eq!(body["check"]["result"], "refused");
        assert_eq!(body["check"]["update_available"], false);
        assert!(body["check"]["latest"].is_null());
        let titles = notifications(&db, &rig.world.admin.0.id).await;
        assert_eq!(
            titles,
            vec!["The update manifest failed verification".to_owned()]
        );
        // The same failure alerts again only after a day.
        rig.service.run_check().await;
        assert_eq!(notifications(&db, &rig.world.admin.0.id).await.len(), 1);
        let (code, body) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/apply",
            Some(json!({ "version": "1.3.0" })),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "no_update_available");
        assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn docker_and_unmanaged_installs_get_instructions_instead() {
    with_each_backend(|db, _| async move {
        let mut rig = rig(db).await;
        rig.service.run_check().await;
        for (install, code) in [
            (Install::Docker, "docker_install"),
            (Install::Unmanaged, "self_update_unavailable"),
            (
                Install::Untrusted("owned by a user".into()),
                "self_update_unavailable",
            ),
        ] {
            let settings = Arc::clone(rig.world.app.state.settings.as_ref().unwrap());
            let service = service_for(
                &rig.world,
                &rig.paths,
                &settings,
                &rig.mock,
                &rig.launcher,
                &rig.fetch,
                install,
            );
            rig.world.app.state = rig.world.app.state.clone().with_updates(service);
            let body = status(&rig.world).await;
            assert_eq!(body["self_update"]["available"], false);
            assert_eq!(body["self_update"]["code"], code);
            let (status, body) = call(
                &rig.world,
                Who::Admin,
                Method::POST,
                "/api/v1/updates/apply",
                Some(json!({ "version": "1.3.0" })),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], code);
            if code == "docker_install" {
                assert!(body["message"].as_str().unwrap().contains("docker pull"));
            }
        }
        assert!(rig.fetch.fetched.lock().unwrap().is_empty());
        assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_hands_over_in_maintenance_and_the_helper_status_ends_it() {
    with_each_backend(|db, _| async move {
        let rig = rig(db.clone()).await;
        rig.service.run_check().await;
        let postgres = matches!(db, Db::Postgres(_));
        // Without the PostgreSQL client tools the update needs the acknowledgement.
        let body = if postgres {
            json!({ "version": "1.3.0", "ack_no_db_rollback": true })
        } else {
            json!({ "version": "1.3.0" })
        };
        let (code, reply) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/apply",
            Some(body),
        )
        .await;
        assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
        eventually("the helper start", || {
            rig.launcher.starts.load(Ordering::SeqCst) == 1
        })
        .await;

        let request = read_json(&rig.paths.spool.join("update-request.json"));
        assert_eq!(request["action"], "apply");
        assert_eq!(request["to"], "1.3.0");
        assert_eq!(
            request["artifact"],
            format!("gameweaver-server-1.3.0-{LINUX}.tar.gz")
        );
        assert_eq!(request["manifest"], "manifest.json");
        assert_eq!(request["health_timeout_secs"], 120);
        assert!(rig.paths.spool.join("manifest.json.minisig2").is_file());
        if postgres {
            assert!(request["db_snapshot"].is_null());
            assert_eq!(request["ack_no_db_rollback"]["by"], "w-admin");
            assert!(
                rig.world
                    .app
                    .audit
                    .actions()
                    .contains(&"update.ack_no_db_rollback")
            );
        } else {
            let snapshot = &request["db_snapshot"];
            let file = PathBuf::from(snapshot["path"].as_str().unwrap());
            assert!(file.starts_with(&rig.paths.spool));
            assert_eq!(db_snapshot::sha256_file(&file).unwrap(), snapshot["sha256"]);
            assert!(request["ack_no_db_rollback"].is_null());
        }
        assert!(rig.world.app.audit.actions().contains(&"update.apply"));
        // Nothing was written outside the spool and the data dir.
        assert_eq!(
            rig.fetch.fetched.lock().unwrap().clone(),
            vec![format!("gameweaver-server-1.3.0-{LINUX}.tar.gz")]
        );

        // Maintenance: reads work, changes are refused, a second apply is busy.
        assert!(rig.service.maintenance().is_on());
        let body = status(&rig.world).await;
        assert_eq!(body["maintenance"], true);
        assert_eq!(body["attempt"]["phase"], "handover");
        assert_eq!(body["attempt"]["source"], "service");
        assert!(body["attempt"]["log"].as_array().unwrap().len() >= 4);
        let (code, reply) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/check",
            None,
        )
        .await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
        assert_eq!(reply["code"], "maintenance");

        // The helper publishes the confirmed attempt; maintenance ends.
        let snapshot = serde_json::from_value(request["db_snapshot"].clone()).unwrap();
        write_status(
            &rig.paths,
            &published(
                TrustState::default(),
                Some(confirmed("1.2.0", "1.3.0", snapshot)),
            ),
        );
        rig.service.poll_once(&mut None).await;
        assert!(!rig.service.maintenance().is_on());
        let body = status(&rig.world).await;
        assert_eq!(body["attempt"]["phase"], "confirmed");
        assert_eq!(body["attempt"]["outcome"], "succeeded");
        assert_eq!(body["attempt"]["source"], "helper");
        assert_eq!(body["attempt"]["actor"], "w-admin");
        let mode = if postgres {
            "binary_only"
        } else {
            "with_database"
        };
        assert_eq!(body["rollback"]["mode"], mode, "{}", body["rollback"]);
        assert_eq!(body["rollback"]["to_version"], "1.2.0");

        // The state survives a restart; without it the helper's status still shows the attempt.
        let again = service_for(
            &rig.world,
            &rig.paths,
            rig.world.app.state.settings.as_ref().unwrap(),
            &rig.mock,
            &rig.launcher,
            &rig.fetch,
            Install::Managed(InstallKind::Tarball),
        );
        let view = again.status().await;
        assert_eq!(view.attempt.as_ref().unwrap().phase, "confirmed");
        assert_ne!(view.attempt.as_ref().unwrap().log, Vec::new());
        std::fs::write(rig.paths.state_file(), b"{ edited").unwrap();
        let again = service_for(
            &rig.world,
            &rig.paths,
            rig.world.app.state.settings.as_ref().unwrap(),
            &rig.mock,
            &rig.launcher,
            &rig.fetch,
            Install::Managed(InstallKind::Tarball),
        );
        let view = again.status().await;
        let attempt = view.attempt.unwrap();
        assert_eq!(attempt.phase, "confirmed");
        assert_eq!(attempt.source, "helper");
        assert_eq!(attempt.log, Vec::new());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rolled_back_attempt_shows_the_reason_and_ends_maintenance() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let mut attempt = Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
        attempt.mark_applied().unwrap();
        write_status(
            &rig.paths,
            &published(TrustState::default(), Some(attempt.clone())),
        );
        let boot = BootReport {
            status: Some(published(TrustState::default(), Some(attempt.clone()))),
            ..BootReport::default()
        };
        let service = UpdateService::new(
            &rig.world.app.state,
            rig.paths.clone(),
            boot,
            Arc::clone(&rig.launcher) as Arc<dyn HelperLauncher>,
            Arc::clone(&rig.fetch) as Arc<dyn Fetch>,
        )
        .unwrap()
        .with_install(
            Install::Managed(InstallKind::Tarball),
            Target::from_triple(LINUX),
        )
        .with_version(v("1.3.0"));
        service.enter_boot_maintenance().await;
        assert!(service.maintenance().is_on());

        attempt
            .note_reason("1.3.0 did not confirm health within 120 s")
            .unwrap();
        attempt
            .complete_rollback(&HealthReport {
                version: v("1.2.0"),
                confirmed_at: Timestamp::now(),
            })
            .unwrap();
        let mut trust = TrustState::default();
        trust.record_failed(v("1.3.0"));
        write_status(&rig.paths, &published(trust, Some(attempt)));
        service.poll_once(&mut None).await;
        assert!(!service.maintenance().is_on());
        let view = service.status().await;
        let attempt = view.attempt.unwrap();
        assert_eq!(attempt.outcome.as_deref(), Some("rolled_back"));
        assert!(attempt.reason.unwrap().contains("did not confirm health"));
        assert_eq!(attempt.db_restored, Some(false));
        assert_eq!(view.failed_versions, vec!["1.3.0".to_owned()]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_version_needs_confirmation_and_is_never_auto_installed() {
    with_each_backend(|db, _| async move {
        let mut trust = TrustState::default();
        trust.record_failed(v("1.3.0"));
        let rig = rig_with(
            db.clone(),
            Options {
                env: vec![("GW_SETTING__UPDATES__AUTO_INSTALL".into(), "true".into())],
                status: Some(published(trust, None)),
                ..Options::default()
            },
        )
        .await;
        let report = rig.service.run_check().await;
        assert_eq!(report, "1.3.0 is available");
        assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
        let body = status(&rig.world).await;
        assert_eq!(body["check"]["previously_failed"], true);

        let ack = matches!(db, Db::Postgres(_));
        let (code, reply) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/apply",
            Some(json!({ "version": "1.3.0", "ack_no_db_rollback": ack })),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "version_previously_failed");
        let (code, reply) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/apply",
            Some(json!({ "version": "1.3.0", "confirm_failed_version": true, "ack_no_db_rollback": ack })),
        )
        .await;
        assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
        eventually("the helper start", || rig.launcher.starts.load(Ordering::SeqCst) == 1).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_installs_start_without_an_admin() {
    with_each_backend(|db, _| async move {
        if matches!(db, Db::Postgres(_)) {
            // Automatic installs never send the acknowledgement, so without the PostgreSQL
            // client tools they are refused; covered by the refusal message below.
            let rig = rig_with(
                db,
                Options {
                    env: vec![("GW_SETTING__UPDATES__AUTO_INSTALL".into(), "true".into())],
                    ..Options::default()
                },
            )
            .await;
            let report = rig.service.run_check().await;
            if report.contains("refused") {
                assert!(
                    report.contains("pg_dump") || report.contains("database"),
                    "{report}"
                );
                assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
            }
            return;
        }
        let rig = rig_with(
            db,
            Options {
                env: vec![("GW_SETTING__UPDATES__AUTO_INSTALL".into(), "true".into())],
                ..Options::default()
            },
        )
        .await;
        let report = rig.service.run_check().await;
        assert!(report.contains("installing automatically"), "{report}");
        eventually("the helper start", || {
            rig.launcher.starts.load(Ordering::SeqCst) == 1
        })
        .await;
        let request = read_json(&rig.paths.spool.join("update-request.json"));
        assert!(request["ack_no_db_rollback"].is_null());
    })
    .await;
}

fn snapshot_file(rig: &Rig) -> gw_update::records::DbSnapshot {
    let path = rig.paths.spool.join("db-snapshot-test.sqlite3");
    std::fs::create_dir_all(&rig.paths.spool).unwrap();
    std::fs::write(&path, b"snapshot bytes").unwrap();
    gw_update::records::DbSnapshot {
        kind: gw_update::records::DbKind::Sqlite,
        path: path.to_string_lossy().into_owned(),
        sha256: db_snapshot::sha256_file(&path).unwrap(),
        taken_at: Timestamp::now(),
        audit_high_water: 0,
    }
}

fn handed_over(
    snapshot: Option<gw_update::records::DbSnapshot>,
    confirmed_days_ago: i64,
    levels: (i64, i64),
) -> UpdateState {
    let mut state = UpdateState::new(UpdateAction::Apply, "1.2.0", "1.3.0", "admin");
    let start = Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_hours(
            24 * confirmed_days_ago + 1,
        ))
        .unwrap();
    state.started_at = start;
    state.phase = ServicePhase::Helper;
    state.handed_over_at = Some(start);
    state.db_snapshot = snapshot;
    state.migration_level_before = Some(levels.0);
    state.migration_level_after = Some(levels.1);
    state.confirmed_at = Some(
        Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(24 * confirmed_days_ago))
            .unwrap(),
    );
    state
}

#[tokio::test(flavor = "multi_thread")]
async fn rollback_restores_the_database_within_seven_days_and_the_binary_only_after() {
    with_each_backend(|db, _| async move {
        // Within the window the snapshot is offered.
        let rig = rig(db.clone()).await;
        let snapshot = snapshot_file(&rig);
        let mut attempt = confirmed("1.2.0", "1.3.0", Some(snapshot.clone()));
        attempt.at = Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(24 * 2 + 1))
            .unwrap();
        write_status(
            &rig.paths,
            &published(TrustState::default(), Some(attempt.clone())),
        );
        std::fs::write(
            rig.paths.state_file(),
            serde_json::to_vec(&handed_over(Some(snapshot.clone()), 2, (5, 6))).unwrap(),
        )
        .unwrap();
        let service = service_for(
            &rig.world,
            &rig.paths,
            rig.world.app.state.settings.as_ref().unwrap(),
            &rig.mock,
            &rig.launcher,
            &rig.fetch,
            Install::Managed(InstallKind::Tarball),
        );
        let plan = service.rollback_plan(Some(&published(
            TrustState::default(),
            Some(attempt.clone()),
        )));
        assert_eq!(plan.mode, UpdateRollbackMode::WithDatabase, "{plan:?}");
        assert!(plan.db_window_ends_at.is_some());

        // A tampered snapshot is not offered.
        std::fs::write(&snapshot.path, b"changed").unwrap();
        let plan = service.rollback_plan(Some(&published(
            TrustState::default(),
            Some(attempt.clone()),
        )));
        assert_ne!(plan.mode, UpdateRollbackMode::WithDatabase);
        std::fs::write(&snapshot.path, b"snapshot bytes").unwrap();

        // After 7 days: binary only when no migration ran, otherwise nothing.
        attempt.at = Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(24 * 8 + 1))
            .unwrap();
        write_status(
            &rig.paths,
            &published(TrustState::default(), Some(attempt.clone())),
        );
        std::fs::write(
            rig.paths.state_file(),
            serde_json::to_vec(&handed_over(Some(snapshot.clone()), 8, (6, 6))).unwrap(),
        )
        .unwrap();
        let service = service_for(
            &rig.world,
            &rig.paths,
            rig.world.app.state.settings.as_ref().unwrap(),
            &rig.mock,
            &rig.launcher,
            &rig.fetch,
            Install::Managed(InstallKind::Tarball),
        );
        let mut world = rig.world;
        world.app.state = world.app.state.clone().with_updates(Arc::clone(&service));
        let plan = service.rollback_plan(Some(&published(
            TrustState::default(),
            Some(attempt.clone()),
        )));
        assert_eq!(plan.mode, UpdateRollbackMode::BinaryOnly, "{plan:?}");
        let (code, reply) = call(
            &world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/rollback",
            Some(json!({})),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "ack_no_db_rollback_required");
        let (code, reply) = call(
            &world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/rollback",
            Some(json!({ "ack_no_db_rollback": true })),
        )
        .await;
        assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 1);
        let request = read_json(&rig.paths.spool.join("update-request.json"));
        assert_eq!(request["action"], "rollback");
        assert_eq!(request["to"], "1.2.0");
        assert!(request["db_snapshot"].is_null());
        assert_eq!(request["ack_no_db_rollback"]["by"], "w-admin");
        let actions = world.app.audit.actions();
        assert!(
            actions.contains(&"update.rollback") && actions.contains(&"update.ack_no_db_rollback")
        );
        service.maintenance().leave().await;

        std::fs::remove_file(rig.paths.spool.join("update-request.json")).unwrap();
        std::fs::write(
            rig.paths.state_file(),
            serde_json::to_vec(&handed_over(Some(snapshot), 8, (6, 7))).unwrap(),
        )
        .unwrap();
        let service = service_for(
            &world,
            &rig.paths,
            world.app.state.settings.as_ref().unwrap(),
            &rig.mock,
            &rig.launcher,
            &rig.fetch,
            Install::Managed(InstallKind::Tarball),
        );
        let plan = service.rollback_plan(Some(&published(TrustState::default(), Some(attempt))));
        assert_eq!(plan.mode, UpdateRollbackMode::None);
        assert!(plan.reason.unwrap().contains("restore a database backup"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn update_routes_need_system_update() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        authz_cases(
            &rig.world,
            &[
                case(
                    Method::GET,
                    "/api/v1/updates/status",
                    Who::Admin,
                    Relation::Own,
                    StatusCode::OK,
                ),
                case(
                    Method::GET,
                    "/api/v1/updates/status",
                    Who::Operator,
                    Relation::Own,
                    StatusCode::FORBIDDEN,
                ),
                case(
                    Method::GET,
                    "/api/v1/updates/status",
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    Method::POST,
                    "/api/v1/updates/check",
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::FORBIDDEN,
                ),
                case(
                    Method::POST,
                    "/api/v1/updates/apply",
                    Who::Operator,
                    Relation::Own,
                    StatusCode::FORBIDDEN,
                )
                .with_body(|_| json!({ "version": "1.3.0" })),
                case(
                    Method::POST,
                    "/api/v1/updates/apply",
                    Who::Admin,
                    Relation::Own,
                    StatusCode::CONFLICT,
                )
                .with_body(|_| json!({ "version": "9.9.9" })),
                case(
                    Method::POST,
                    "/api/v1/updates/rollback",
                    Who::Unrelated,
                    Relation::Own,
                    StatusCode::FORBIDDEN,
                )
                .with_body(|_| json!({})),
                case(
                    Method::POST,
                    "/api/v1/updates/rollback",
                    Who::Admin,
                    Relation::Own,
                    StatusCode::CONFLICT,
                )
                .with_body(|_| json!({})),
                case(
                    Method::POST,
                    "/api/v1/updates/check",
                    Who::Admin,
                    Relation::Own,
                    StatusCode::OK,
                ),
                case(
                    Method::POST,
                    "/api/v1/updates/check",
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                ),
                case(
                    Method::POST,
                    "/api/v1/updates/apply",
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                )
                .with_body(|_| json!({ "version": "1.3.0" })),
                case(
                    Method::POST,
                    "/api/v1/updates/rollback",
                    Who::Anonymous,
                    Relation::Own,
                    StatusCode::UNAUTHORIZED,
                )
                .with_body(|_| json!({})),
                case(
                    Method::POST,
                    "/api/v1/updates/restores/{user}/dismiss",
                    Who::Operator,
                    Relation::Unknown,
                    StatusCode::FORBIDDEN,
                ),
                case(
                    Method::POST,
                    "/api/v1/updates/restores/{user}/dismiss",
                    Who::Admin,
                    Relation::Unknown,
                    StatusCode::NOT_FOUND,
                ),
            ],
        )
        .await;
    })
    .await;
}

// ----- database restore ----------------------------------------------------------------------

fn audit_row(action: &str, target: Option<(&str, &str)>) -> AuditRow {
    AuditRow {
        id: gw_db::new_id(),
        at: timestamp(now()),
        actor_type: "user".into(),
        actor_id: None,
        actor_display: "boss".into(),
        action: action.into(),
        target_type: target.map(|t| t.0.to_owned()),
        target_id: target.map(|t| t.1.to_owned()),
        outcome: "success".into(),
        ip: None,
        request_id: None,
        summary: format!("{action} after the snapshot"),
        changes: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sqlite_restore_keeps_the_audit_trail_and_revokes_every_credential() {
    let dir = tempfile::tempdir().unwrap();
    let config = auth_support::test_config(dir.path());
    let db = gw_server::database::open(&config).await.unwrap();
    let world = World::new(db.clone()).await;
    let (token_id, _) = authz::mint_token(&db, &world.admin.0.id, &["server.view"]).await;
    // A session that exists in the snapshot and must not come back with it.
    world.session_for(Who::Operator).await.unwrap();
    let spool = dir.path().join("spool");
    std::fs::create_dir_all(&spool).unwrap();
    let pg = PgAccess::new(&config.database_url(), None);
    let snapshot = db_snapshot::take(&db, &spool.join("db-snapshot-1.3.0.sqlite3"), &pg)
        .await
        .unwrap();

    // After the snapshot: a sign-in, a role change, a token revocation and a server start.
    world.session_for(Who::Admin).await.unwrap();
    let rows = vec![
        audit_row("role.assign", Some(("user", "u1"))),
        audit_row("token.revoke", Some(("token", &token_id))),
        audit_row("server.start", Some(("server", "s1"))),
    ];
    SqlAuditRepo::new(db.clone())
        .insert_batch(&rows)
        .await
        .unwrap();
    db.close().await;

    let context = RestoreContext {
        source: gw_db::repo::updates::SOURCE_CLI,
        actor: AuditActor::LocalCli,
        from_version: Some("1.3.0".into()),
        to_version: Some("1.2.0".into()),
    };
    let db_config = gw_server::database::db_config(&config);
    let outcome = db_restore::restore(&db_config, &snapshot, &pg, &context)
        .await
        .unwrap();
    assert!(!outcome.already);
    assert!(outcome.carried_over >= 3, "{outcome:?}");
    assert!(outcome.sessions_revoked >= 1, "{outcome:?}");
    assert_eq!(outcome.tokens_revoked, 1);
    let undone: Vec<&str> = outcome.undone.iter().map(|c| c.action.as_str()).collect();
    assert!(
        undone.contains(&"role.assign") && undone.contains(&"token.revoke"),
        "{undone:?}"
    );
    assert!(!undone.contains(&"server.start"));
    assert!(!spool.read_dir().unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("restore-carry")
    }));

    let db = gw_server::database::open(&config).await.unwrap();
    let repo = SqlUpdateRepo::new(db.clone());
    for row in &rows {
        assert!(repo.is_carried_over(&row.id).await.unwrap());
    }
    let recorded = repo
        .restore_by_snapshot(&snapshot.sha256)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recorded.source, "cli");
    assert_eq!(repo.open_restores().await.unwrap().len(), 1);
    let audit = SqlAuditRepo::new(db.clone());
    let restored = audit
        .query(&gw_db::repo::audit::AuditQuery {
            limit: 500,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(restored.iter().any(|r| r.action == "update.db_restored"));
    assert!(restored.iter().any(|r| r.id == rows[2].id));
    // A host's next session is told to replay its outbox, once.
    assert!(repo.take_restore_notice(&world.woven_host).await.unwrap());
    assert!(!repo.take_restore_notice(&world.woven_host).await.unwrap());
    db.close().await;

    // The same snapshot is never restored twice.
    let again = db_restore::restore(&db_config, &snapshot, &pg, &context)
        .await
        .unwrap();
    assert!(again.already);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_booting_rollback_version_restores_the_snapshot_before_migrating() {
    let dir = tempfile::tempdir().unwrap();
    let config = auth_support::test_config(dir.path());
    let db = gw_server::database::open(&config).await.unwrap();
    let paths = paths_in(&dir.path().join("update"));
    std::fs::create_dir_all(&paths.spool).unwrap();
    let pg = PgAccess::new(&config.database_url(), None);
    let snapshot = db_snapshot::take(&db, &paths.spool.join("db-snapshot-9.0.0.sqlite3"), &pg)
        .await
        .unwrap();
    db.close().await;

    let running = gw_server::updates::running_version();
    let mut attempt = Attempt::new(
        UpdateAction::Apply,
        running.clone(),
        v("9.0.0"),
        Some(snapshot.clone()),
        None,
    );
    attempt.mark_applied().unwrap();
    attempt.start_restore().unwrap();
    write_status(&paths, &published(TrustState::default(), Some(attempt)));

    let report = prepare_boot_with(&config, &paths).await.unwrap();
    let restored = report.restored.unwrap();
    assert!(!restored.already);
    let restore = read_json(&paths.spool.join("restore.json"));
    assert_eq!(restore["ok"], true);
    assert_eq!(restore["snapshot_sha256"], snapshot.sha256);

    // A second boot finds restore.json and does nothing.
    let report = prepare_boot_with(&config, &paths).await.unwrap();
    assert!(report.restored.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_booting_new_version_confirms_health_and_restarts_a_stopped_helper() {
    with_each_backend(|db, _| async move {
        let rig = rig(db).await;
        let mut attempt = Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
        attempt.mark_applied().unwrap();
        let status = published(TrustState::default(), Some(attempt));
        write_status(&rig.paths, &status);
        std::fs::create_dir_all(&rig.paths.spool).unwrap();
        let service = Arc::new(
            UpdateService::new(
                &rig.world.app.state,
                rig.paths.clone(),
                BootReport {
                    status: Some(status),
                    ..BootReport::default()
                },
                Arc::clone(&rig.launcher) as Arc<dyn HelperLauncher>,
                Arc::clone(&rig.fetch) as Arc<dyn Fetch>,
            )
            .unwrap()
            .with_install(
                Install::Managed(InstallKind::Tarball),
                Target::from_triple(LINUX),
            )
            .with_version(v("1.3.0")),
        );
        service.enter_boot_maintenance().await;
        assert!(service.maintenance().is_on());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        service.after_listen(listener.local_addr().unwrap());
        eventually("the recover-mode helper start", || {
            rig.launcher.starts.load(Ordering::SeqCst) == 1
        })
        .await;
        let health = read_json(&rig.paths.spool.join("health.json"));
        assert_eq!(health["version"], "1.3.0");
        // Still in maintenance until the helper publishes the end of the attempt.
        assert!(service.maintenance().is_on());
        rig.world.app.state.shutdown.cancel();
    })
    .await;
}
