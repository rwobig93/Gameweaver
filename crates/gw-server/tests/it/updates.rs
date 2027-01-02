//! Server self-update: the update check against signed fixture manifests, pre-checks and
//! refusals, the hand-over to a fake helper launcher, maintenance mode, the rollback rules,
//! the published-status mirror, database restores with audit carry-over, and the routes'
//! authorization rows. Downloads and the helper are faked; the helper itself is tested in
//! gw-update-helper.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use auth_support::Call;
use authz::{Relation, Who, World, authz_cases, case};
use axum::http::{Method, StatusCode};
use gw_common::hash::HashAlgorithm;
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
use gw_server::updates::check::{Checked, UpdateChecker};
use gw_server::updates::db_restore::{self, RestoreContext};
use gw_server::updates::db_snapshot::{self, PgAccess};
use gw_server::updates::pg_tools::server_major;
use gw_server::updates::progress::{ServicePhase, UpdateState};
use gw_server::updates::self_update::{
    ApplyOptions, BootReport, Fetch, FetchFuture, HelperLauncher, NetFetch, PreviousPackage,
    UpdateRollbackMode, UpdateService, prepare_boot_with,
};
use gw_server::updates::{Install, UpdatePaths};
use gw_update::records::{Attempt, HealthReport, PublishedStatus, RECORD_SCHEMA, UpdateAction};
use gw_update::{Artifact, Component, InstallKind, Scope, Target, TrustState, Version};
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

fn signature_of(manifest: &str) -> Vec<u8> {
    fixture(&format!("{manifest}.minisig2"))
}

/// What the update server holds for one check: the manifest and its signature, or nothing
/// when it is down.
type Published = Option<(Vec<u8>, Vec<u8>)>;

/// A local server answering the manifest and its signature, counting requests.
struct Mock {
    url: String,
    /// The second address of the check; empty for none.
    fallback: String,
    hits: Arc<AtomicUsize>,
}

/// Runs `app` on loopback and returns its base URL.
async fn listen(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Each file answers its first request from the first entry of `published`, the next from the
/// second and so on; the last entry stays.
async fn serve(published: Vec<Published>) -> Mock {
    let hits = Arc::new(AtomicUsize::new(0));
    let route = |bodies: Vec<Option<Vec<u8>>>, hits: Arc<AtomicUsize>| {
        let seen = Arc::new(AtomicUsize::new(0));
        axum::routing::get(move || {
            hits.fetch_add(1, Ordering::SeqCst);
            let nth = seen.fetch_add(1, Ordering::SeqCst).min(bodies.len() - 1);
            let body = bodies[nth].clone().ok_or(StatusCode::SERVICE_UNAVAILABLE);
            async move { body }
        })
    };
    let (manifests, signatures) = published
        .into_iter()
        .map(|pair| pair.map_or((None, None), |(m, s)| (Some(m), Some(s))))
        .unzip();
    let app = axum::Router::new()
        .route("/latest.json", route(manifests, Arc::clone(&hits)))
        .route(
            "/latest.json.minisig2",
            route(signatures, Arc::clone(&hits)),
        );
    Mock {
        url: format!("{}/latest.json", listen(app).await),
        fallback: String::new(),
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

/// Writes the artifact as if it had been downloaded and verified. Files in `files` (by URL)
/// can be read; every other URL is offline.
#[derive(Default)]
struct FakeFetch {
    /// Refuses every artifact download.
    down: AtomicBool,
    fetched: Mutex<Vec<String>>,
    files: Mutex<HashMap<String, Vec<u8>>>,
}

impl FakeFetch {
    fn file(&self, url: &str) -> Result<Vec<u8>, String> {
        let file = self.files.lock().unwrap().get(url).cloned();
        file.ok_or_else(|| "offline".to_owned())
    }

    /// Publishes the release dir `base` holding `package`, its checksums and their signature.
    fn publish(&self, base: &str, package: &str, bytes: &[u8]) {
        let sha = gw_common::hash::digest_reader(bytes, HashAlgorithm::Sha256)
            .unwrap()
            .to_hex();
        self.files.lock().unwrap().extend([
            (format!("{base}/{package}"), bytes.to_vec()),
            (
                format!("{base}/SHA256SUMS"),
                format!("{sha}  {package}\n").into_bytes(),
            ),
            (format!("{base}/SHA256SUMS.minisig2"), b"signature".to_vec()),
        ]);
    }
}

impl Fetch for FakeFetch {
    fn artifact<'a>(&'a self, artifact: &'a Artifact, dir: &'a Path) -> FetchFuture<'a, PathBuf> {
        Box::pin(async move {
            if self.down.load(Ordering::SeqCst) {
                return Err(format!("{}: offline", artifact.file_name()));
            }
            self.fetched
                .lock()
                .unwrap()
                .push(artifact.file_name().to_owned());
            let path = dir.join(artifact.file_name());
            let bytes = self.file(artifact.url()).unwrap_or(b"artifact".to_vec());
            std::fs::write(&path, bytes).unwrap();
            Ok(path)
        })
    }

    fn bytes<'a>(&'a self, url: &'a str, _cap: usize) -> FetchFuture<'a, Vec<u8>> {
        Box::pin(async move { self.file(url) })
    }

    fn content_length<'a>(&'a self, url: &'a str) -> FetchFuture<'a, u64> {
        Box::pin(async move { Ok(self.file(url)?.len() as u64) })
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
    /// Served instead of `manifest`, one entry per fetch of the pair.
    published: Vec<Published>,
    /// The fallback address; empty for none.
    fallback: String,
    status: Option<PublishedStatus>,
    state: Option<UpdateState>,
    /// Replaces the search for the PostgreSQL client tools.
    pg: Option<PgAccess>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            install: Install::Managed(InstallKind::Tarball),
            env: Vec::new(),
            manifest: "release-1.3.0.json",
            tamper: false,
            published: Vec::new(),
            fallback: String::new(),
            status: None,
            state: None,
            pg: None,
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
    let mut published = options.published;
    if published.is_empty() {
        published.push(Some((manifest, signature_of(options.manifest))));
    }
    let mut mock = serve(published).await;
    mock.fallback = options.fallback;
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
    let service = match options.pg {
        Some(pg) => Arc::new(Arc::into_inner(service).expect("sole owner").with_pg(pg)),
        None => service,
    };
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
    let fallback = mock.fallback.clone();
    let (list, _) = HostAllowlist::parse(&["127.0.0.0/8"]);
    let allow = SharedAllowlist::new(list);
    let checker = UpdateChecker::with_builder(
        NetClientBuilder::new(allow.clone()),
        allow,
        Some(Arc::clone(settings)),
        paths.check_cache(),
    )
    .with_addresses(mock.url.clone(), fallback);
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
            // SQLite never needs the no-database-rollback acknowledgment.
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
        // Manifest and signature, fetched once more and no further.
        assert_eq!(rig.mock.hits.load(Ordering::SeqCst), 4);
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

const RELEASE_1_3: &str = "release-1.3.0.json";
const RELEASE_1_4: &str = "release-1.4.0-next.json";

#[tokio::test(flavor = "multi_thread")]
async fn a_release_published_between_the_two_requests_is_fetched_again() {
    with_each_backend(|db, _| async move {
        let rig = rig_with(
            db.clone(),
            Options {
                published: vec![
                    Some((fixture(RELEASE_1_3), signature_of(RELEASE_1_4))),
                    Some((fixture(RELEASE_1_4), signature_of(RELEASE_1_4))),
                ],
                ..Options::default()
            },
        )
        .await;
        let report = rig.service.run_check().await;
        assert_eq!(report, "1.4.0 is available");
        assert_eq!(rig.mock.hits.load(Ordering::SeqCst), 4);
        assert_eq!(
            notifications(&db, &rig.world.admin.0.id).await,
            vec!["Gameweaver 1.4.0 is available".to_owned()]
        );
        // The apply path gets the pair that verified, not the first one.
        let cache = rig.service.checker().cached();
        assert_eq!(cache.manifest.unwrap().into_bytes(), fixture(RELEASE_1_4));
        assert_eq!(
            cache.signature.unwrap().into_bytes(),
            signature_of(RELEASE_1_4)
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_that_never_matches_its_signature_is_refused_and_alerts() {
    let mixed = || Some((fixture(RELEASE_1_3), signature_of(RELEASE_1_4)));
    let foreign = "release-1.3.0-foreign.json";
    for (what, published, hits) in [
        ("still mismatched", vec![mixed()], 4),
        // The second manifest request fails, so its signature is not asked for.
        ("unreachable on the second fetch", vec![mixed(), None], 3),
        // An untrusted key is no race; it is refused at once.
        (
            "signed by an unknown key",
            vec![Some((fixture(foreign), signature_of(foreign)))],
            2,
        ),
    ] {
        with_each_backend(|db, _| {
            let published = published.clone();
            async move {
                let options = Options {
                    published,
                    ..Options::default()
                };
                let rig = rig_with(db.clone(), options).await;
                let report = rig.service.run_check().await;
                assert!(report.contains("refused"), "{what}: {report}");
                assert_eq!(rig.mock.hits.load(Ordering::SeqCst), hits, "{what}");
                let cache = rig.service.checker().cached();
                assert!(cache.manifest.is_none(), "{what}: {cache:?}");
                assert!(cache.latest.is_none(), "{what}: {cache:?}");
                assert_eq!(
                    notifications(&db, &rig.world.admin.0.id).await,
                    vec!["The update manifest failed verification".to_owned()],
                    "{what}"
                );
            }
        })
        .await;
    }
}

/// A release host answering like GitHub: `latest` redirects to the tag, and the tag to a
/// storage host that only answers the exact signed query.
async fn serve_like_github(files: Vec<(&'static str, Vec<u8>)>) -> String {
    use axum::extract::{Path as UrlPath, RawQuery};
    use axum::http::header::LOCATION;
    const QUERY: &str = "sp=r&se=2026-12-25T18%3A27%3A40Z&sig=a%2Bb%2Fc%3D&rscd=attachment%3B+filename%3Dx&response-content-type=application%2Foctet-stream";
    let files: Arc<HashMap<_, _>> = Arc::new(files.into_iter().collect());
    let storage = listen(axum::Router::new().route(
        "/asset/{name}",
        axum::routing::get(
            move |UrlPath(name): UrlPath<String>, RawQuery(query): RawQuery| {
                let file = files.get(name.as_str()).cloned();
                async move {
                    if query.as_deref() != Some(QUERY) {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    file.ok_or(StatusCode::NOT_FOUND)
                }
            },
        ),
    ))
    .await;
    let found = |to: String| async move { (StatusCode::FOUND, [(LOCATION, to)]) };
    listen(
        axum::Router::new()
            .route(
                "/o/r/releases/latest/download/{name}",
                axum::routing::get(move |UrlPath(name): UrlPath<String>| {
                    found(format!("/o/r/releases/download/v1.3.0/{name}"))
                }),
            )
            .route(
                "/o/r/releases/download/v1.3.0/{name}",
                axum::routing::get(move |UrlPath(name): UrlPath<String>| {
                    found(format!("{storage}/asset/{name}?{QUERY}"))
                }),
            ),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn github_style_redirects_reach_the_manifest_and_the_packages() {
    with_each_backend(|db, _| async move {
        let package = vec![7_u8; 4321];
        let host = serve_like_github(vec![
            ("manifest-github.json", fixture(RELEASE_1_3)),
            ("manifest-github.json.minisig2", signature_of(RELEASE_1_3)),
            ("server.deb", package.clone()),
        ])
        .await;
        let rig = rig_with(
            db,
            Options {
                env: vec![(
                    "GW_SETTING__NET__ALLOWED_PRIVATE_HOSTS".into(),
                    "127.0.0.1".into(),
                )],
                ..Options::default()
            },
        )
        .await;
        let run = rig
            .service
            .checker()
            .clone()
            .with_addresses(
                format!("{host}/o/r/releases/latest/download/manifest-github.json"),
                "",
            )
            .check(&v("1.2.0"), &TrustState::default())
            .await;
        assert!(
            matches!(&run.checked, Checked::Available { release, .. } if release.version == "1.3.0"),
            "{run:?}"
        );

        // The length is the file's, not that of an empty redirect answer.
        let fetch = NetFetch::new(rig.world.app.state.settings.clone());
        let url = format!("{host}/o/r/releases/latest/download/server.deb");
        assert_eq!(fetch.content_length(&url).await.unwrap(), 4321);
        assert_eq!(fetch.bytes(&url, 4321).await.unwrap(), package);
        assert!(fetch.bytes(&url, 4320).await.is_err());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_and_the_alert_name_the_address_that_answered() {
    with_each_backend(|db, _| async move {
        let foreign = "release-1.3.0-foreign.json";
        let good = serve(vec![Some((
            fixture(RELEASE_1_3),
            signature_of(RELEASE_1_3),
        ))])
        .await;
        let bad = serve(vec![Some((fixture(foreign), signature_of(foreign)))]).await;

        // The default address answers: no reason, and the fallback stays out of it.
        let options = Options {
            fallback: bad.url.clone(),
            ..Options::default()
        };
        let rig = rig_with(db.clone(), options).await;
        assert_eq!(rig.service.run_check().await, "1.3.0 is available");
        let check = status(&rig.world).await["check"].clone();
        assert_eq!(
            check["source"],
            json!({ "kind": "default", "url": rig.mock.url })
        );
        assert!(check["fallback_reason"].is_null());
        assert_eq!(bad.hits.load(Ordering::SeqCst), 0);

        // It is down: the fallback answers, first with a release and then with a refused one.
        let mut mock = serve(vec![None]).await;
        for (fallback, result) in [(&good.url, "available"), (&bad.url, "refused")] {
            mock.fallback.clone_from(fallback);
            let settings = rig.world.app.state.settings.as_ref().unwrap();
            let install = Install::Managed(InstallKind::Tarball);
            let service = service_for(
                &rig.world,
                &rig.paths,
                settings,
                &mock,
                &rig.launcher,
                &rig.fetch,
                install,
            );
            let report = service.run_check().await;
            assert!(
                report.contains(&format!("answered by the fallback {fallback}"))
                    && report.contains(&format!("{} answered 503", mock.url)),
                "{report}"
            );
            let check = status(&rig.world).await["check"].clone();
            assert_eq!(check["result"], result);
            assert_eq!(
                check["source"],
                json!({ "kind": "fallback", "url": fallback })
            );
            assert_eq!(
                check["fallback_reason"],
                format!("{} answered 503", mock.url)
            );
        }
        let alert = SqlNotificationRepo::new(db)
            .list_for_user(&rig.world.admin.0.id, false, None, 50)
            .await
            .unwrap()
            .into_iter()
            .find(|n| n.title == "The update manifest failed verification")
            .unwrap();
        assert!(
            alert
                .body
                .contains(&format!("the fallback address {}", bad.url)),
            "{}",
            alert.body
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_outlives_the_request_that_started_it() {
    with_each_backend(|db, _| async move {
        let good = serve(vec![Some((
            fixture(RELEASE_1_3),
            signature_of(RELEASE_1_3),
        ))])
        .await;
        let rig = rig_with(
            db,
            Options {
                fallback: good.url.clone(),
                ..Options::default()
            },
        )
        .await;
        // The default address accepts the connection and never answers.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let checker = rig
            .service
            .checker()
            .clone()
            .with_addresses(
                format!("http://{}/latest.json", silent.local_addr().unwrap()),
                good.url.clone(),
            )
            .with_default_timeout(Duration::from_secs(2));
        let state = &rig.world.app.state;
        let service = UpdateService::new(
            state,
            rig.paths.clone(),
            BootReport::default(),
            Arc::clone(&rig.launcher) as Arc<dyn HelperLauncher>,
            Arc::clone(&rig.fetch) as Arc<dyn Fetch>,
        )
        .unwrap()
        .with_install(Install::Unmanaged, Target::from_triple(LINUX))
        .with_version(v("1.2.0"))
        .with_checker(checker);
        let mut rig = rig;
        rig.world.app.state = rig.world.app.state.clone().with_updates(Arc::new(service));
        let request = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/check",
            None,
        );
        // Long enough for the request to reach the check, shorter than the silent address.
        tokio::select! {
            _ = request => panic!("the silent address answered"),
            accepted = silent.accept() => drop(accepted.map(std::mem::forget)),
        }
        eventually("the answer of the fallback", || {
            rig.service
                .checker()
                .cached()
                .source
                .is_some_and(|source| source.url == good.url)
        })
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_download_changes_nothing_and_says_what_to_do() {
    const GITLAB: &str = "https://gitlab.example.invalid/latest/manifest.json";
    // The packages of the fixture are on example.invalid.
    const SAME_HOST: &str = "https://example.invalid/latest/manifest.json";
    for (fallback, advice) in [
        (GITLAB, format!("set updates.manifest_url to {GITLAB}")),
        (SAME_HOST, "it asks 127.0.0.1 first".to_owned()),
        (
            "",
            "or set updates.manifest_url to a release manifest".into(),
        ),
    ] {
        with_each_backend(|db, _| {
            let advice = advice.clone();
            async move {
                let ack = matches!(db, Db::Postgres(_));
                let options = Options {
                    fallback: fallback.into(),
                    ..Options::default()
                };
                let rig = rig_with(db, options).await;
                rig.fetch.down.store(true, Ordering::SeqCst);
                rig.service.run_check().await;
                let (code, reply) = call(
                    &rig.world,
                    Who::Admin,
                    Method::POST,
                    "/api/v1/updates/apply",
                    Some(json!({ "version": "1.3.0", "ack_no_db_rollback": ack })),
                )
                .await;
                assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
                let state = || read_json(&rig.paths.state_file());
                eventually("the failure", || state()["phase"] == "failed").await;
                let error = state()["error"].as_str().unwrap().to_owned();
                assert!(
                    error.contains("from example.invalid failed")
                        && error.contains("Nothing was changed")
                        && error.contains(&advice),
                    "{error}"
                );
                assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
                assert!(!rig.service.maintenance().is_on());
            }
        })
        .await;
    }
}

/// Runs on one thread, so the started update waits until this test has replaced the cache.
#[tokio::test]
async fn an_update_keeps_the_manifest_it_was_started_with() {
    with_each_backend(|db, _| async move {
        let ack = matches!(db, Db::Postgres(_));
        let rig = rig(db).await;
        rig.service.run_check().await;
        let options = ApplyOptions {
            version: "1.3.0".into(),
            ack_no_db_rollback: ack,
            confirm_failed_version: false,
        };
        // Only a person may accept an update without a database snapshot.
        let actor = AuditActor::User {
            id: "u1".into(),
            username: "admin".into(),
        };
        Arc::clone(&rig.service)
            .apply(actor, None, options)
            .await
            .unwrap();
        // A check meanwhile found the manifest of the other address.
        let mut cache = read_json(&rig.paths.check_cache());
        cache["manifest"] = json!("another manifest");
        cache["signature"] = json!("another signature");
        std::fs::write(rig.paths.check_cache(), cache.to_string()).unwrap();
        eventually("the helper start", || {
            rig.launcher.starts.load(Ordering::SeqCst) == 1
        })
        .await;
        let staged = |name: &str| std::fs::read(rig.paths.spool.join(name)).unwrap();
        assert_eq!(staged("manifest.json"), fixture(RELEASE_1_3));
        assert_eq!(staged("manifest.json.minisig2"), signature_of(RELEASE_1_3));
    })
    .await;
}

fn package_at(url: &str) -> Artifact {
    Artifact::new(Scope::Release, "package", url, &"a".repeat(64), 1).unwrap()
}

const REGISTRY: &str =
    "https://gitlab.example.invalid/api/v4/projects/7/packages/generic/gameweaver";
const GITHUB: &str = "https://github.com/rwobig93/Gameweaver/releases/download";

#[test]
fn the_installed_package_is_located_from_both_release_layouts() {
    for (to, installed) in [
        ("1.3.0", "1.2.0"),
        ("10.1.0", "0.1.0"),
        ("0.1.0", "10.1.0"),
        ("1.3.0", "1.3.0-rc.1"),
        ("1.3.0-rc.2", "1.3.0-rc.1"),
    ] {
        for base in [
            format!("{REGISTRY}/"),
            format!("{GITHUB}/v"),
            // The new version elsewhere in the path stays as it is.
            format!("https://example.invalid/{to}/v{to}/mirror-{to}/"),
        ] {
            let file = |version: &str| {
                format!("{base}{version}/gameweaver-server-{version}-amd64-setup.exe")
            };
            let previous = PreviousPackage::locate(&package_at(&file(to)), &v(to), &v(installed));
            assert_eq!(previous.map(|p| p.url()), Some(file(installed)));
        }
    }
    for url in [
        // Another version that ends like the new one.
        format!("{REGISTRY}/10.1.0/gameweaver-server-0.1.0-amd64.deb"),
        format!("{GITHUB}/v10.1.0/gameweaver-server-0.1.0-amd64.deb"),
        format!("{GITHUB}/rev0.1.0/gameweaver-server-0.1.0-amd64.deb"),
        // The version directory does not hold the package itself.
        format!("{REGISTRY}/0.1.0/linux/gameweaver-server-0.1.0-amd64.deb"),
        // Never the host.
        "https://0.1.0/gameweaver-server-0.1.0-amd64.deb".to_owned(),
    ] {
        let previous = PreviousPackage::locate(&package_at(&url), &v("0.1.0"), &v("0.0.9"));
        assert_eq!(previous, None, "{url}");
    }
}

#[tokio::test]
async fn the_installed_package_is_staged_from_both_release_layouts() {
    for base in [format!("{REGISTRY}/"), format!("{GITHUB}/v")] {
        let fetch = FakeFetch::default();
        let name = "gameweaver-server-0.1.0-amd64.deb";
        fetch.publish(&format!("{base}0.1.0"), name, b"installed package");
        let new = package_at(&format!("{base}0.2.0/gameweaver-server-0.2.0-amd64.deb"));
        let spool = tempfile::tempdir().unwrap();
        PreviousPackage::locate(&new, &v("0.2.0"), &v("0.1.0"))
            .unwrap()
            .stage(&fetch, spool.path())
            .await
            .unwrap();
        let staged = |name: &str| std::fs::read(spool.path().join(name)).unwrap();
        assert_eq!(staged("previous-package"), b"installed package");
        assert_eq!(staged("previous-SHA256SUMS.minisig2"), b"signature");
        assert!(String::from_utf8_lossy(&staged("previous-SHA256SUMS")).contains(name));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_package_update_hands_the_installed_package_to_the_helper() {
    with_each_backend(|db, _| async move {
        let ack = matches!(db, Db::Postgres(_));
        let rig = rig_with(
            db,
            Options {
                install: Install::Managed(InstallKind::Deb),
                ..Options::default()
            },
        )
        .await;
        rig.fetch.publish(
            "https://example.invalid/gameweaver/1.2.0",
            "gameweaver-server_1.2.0_amd64.deb",
            b"installed package",
        );
        rig.service.run_check().await;
        let (code, reply) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/apply",
            Some(json!({ "version": "1.3.0", "ack_no_db_rollback": ack })),
        )
        .await;
        assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
        eventually("the helper start", || {
            rig.launcher.starts.load(Ordering::SeqCst) == 1
        })
        .await;
        assert_eq!(
            std::fs::read(rig.paths.spool.join("previous-package")).unwrap(),
            b"installed package"
        );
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
                let message = body["message"].as_str().unwrap();
                assert!(
                    message.contains("`docker pull ghcr.io/rwobig93/gameweaver:<version>`"),
                    "{message}"
                );
                assert!(
                    !message.contains("sha256") && !message.contains("digest"),
                    "{message}"
                );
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
        // Without the PostgreSQL client tools the update needs the acknowledgment.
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

/// The URL of the PostgreSQL test database behind `db`.
async fn database_url_of(db: &Db) -> String {
    let Db::Postgres(pools) = db else {
        panic!("not PostgreSQL");
    };
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pools.pool)
        .await
        .unwrap();
    harness::url_with_database(&harness::pg_url().unwrap(), &name)
}

/// Client tools of `major`, as if they were installed.
fn installed_tools(major: u32) -> PgAccess {
    PgAccess::default().with_installed(("pg_dump".into(), major), ("pg_restore".into(), major))
}

/// The major of the PostgreSQL server behind `db`; `None` on SQLite.
async fn pg_major(db: &Db) -> Option<u32> {
    let facts = SqlUpdateRepo::new(db.clone()).pg_facts().await.unwrap()?;
    Some(server_major(facts.server_version_num))
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_that_cannot_restore_are_refused_before_anything_changes() {
    with_each_backend(|db, _| async move {
        let Some(server) = pg_major(&db).await else {
            return;
        };
        // 17 tools on a server of 16 or older; on a newer server, tools older than it.
        let (tools, needed) = if server <= 16 {
            (17, server)
        } else {
            (server - 1, server)
        };
        let rig = rig_with(
            db.clone(),
            Options {
                pg: Some(installed_tools(tools)),
                ..Options::default()
            },
        )
        .await;
        rig.service.run_check().await;

        let body = status(&rig.world).await;
        assert_eq!(body["precheck"]["code"], "pg_tools_missing", "{body}");
        assert_eq!(body["precheck"]["problem"]["found_major"], tools);
        assert_eq!(body["precheck"]["problem"]["required_major"], needed);
        let (code, body) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/apply",
            Some(json!({ "version": "1.3.0" })),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "pg_tools_missing");

        // Nothing was downloaded, stopped or saved.
        assert!(rig.fetch.fetched.lock().unwrap().is_empty());
        assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
        assert!(status(&rig.world).await["attempt"].is_null());
        assert!(
            !rig.paths
                .spool
                .read_dir()
                .is_ok_and(|mut entries| entries.any(|e| e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("db-snapshot-")))
        );

        // A restore is refused before the schema is renamed or anything is written.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("db-snapshot-1.3.0.pgdump");
        std::fs::write(&file, b"snapshot bytes").unwrap();
        let snapshot = gw_update::records::DbSnapshot {
            kind: gw_update::records::DbKind::Postgres,
            path: file.to_string_lossy().into_owned(),
            sha256: db_snapshot::sha256_file(&file).unwrap(),
            taken_at: Timestamp::now(),
            audit_high_water: 0,
        };
        let mut config = gw_db::DbConfig::new(database_url_of(&db).await);
        config.pg_schema = SqlUpdateRepo::new(db.clone())
            .pg_schema()
            .unwrap()
            .to_owned();
        let context = RestoreContext {
            source: gw_db::repo::updates::SOURCE_CLI,
            actor: AuditActor::LocalCli,
            from_version: None,
            to_version: None,
        };
        let error = db_restore::restore(&config, &snapshot, &installed_tools(tools), &context)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("is version {tools}")), "{error}");
        let repo = SqlUpdateRepo::new(db.clone());
        assert!(repo.pg_schema_exists(&config.pg_schema).await.unwrap());
        let aside = format!("{}_pre_restore_", config.pg_schema);
        assert_eq!(
            repo.pg_schemas_with_prefix(&aside).await.unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 1, "no audit export");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_installs_start_without_an_admin() {
    with_each_backend(|db, _| async move {
        if matches!(db, Db::Postgres(_)) {
            // Automatic installs never send the acknowledgment, so without the PostgreSQL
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
        let service = match pg_major(&db).await {
            Some(major) => Arc::new(
                Arc::into_inner(service)
                    .expect("sole owner")
                    .with_pg(installed_tools(major)),
            ),
            None => service,
        };
        let plan = service
            .rollback_plan(Some(&published(
                TrustState::default(),
                Some(attempt.clone()),
            )))
            .await;
        assert_eq!(plan.mode, UpdateRollbackMode::WithDatabase, "{plan:?}");
        assert!(plan.db_window_ends_at.is_some());

        // A tampered snapshot is not offered.
        std::fs::write(&snapshot.path, b"changed").unwrap();
        let plan = service
            .rollback_plan(Some(&published(
                TrustState::default(),
                Some(attempt.clone()),
            )))
            .await;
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
        let plan = service
            .rollback_plan(Some(&published(
                TrustState::default(),
                Some(attempt.clone()),
            )))
            .await;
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
        let plan = service
            .rollback_plan(Some(&published(TrustState::default(), Some(attempt))))
            .await;
        assert_eq!(plan.mode, UpdateRollbackMode::None);
        assert!(plan.reason.unwrap().contains("restore a database backup"));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_rollback_without_usable_tools_is_refused_before_anything_stops() {
    with_each_backend(|db, _| async move {
        // Tools that cannot restore into this server; SQLite needs none.
        let server = pg_major(&db).await;
        let tools = match server {
            Some(server) if server <= 16 => 17,
            Some(server) => server - 1,
            None => 1,
        };
        let rig = rig_with(
            db,
            Options {
                pg: Some(installed_tools(tools)),
                ..Options::default()
            },
        )
        .await;
        let snapshot = snapshot_file(&rig);
        let attempt = confirmed("1.2.0", "1.3.0", Some(snapshot));
        write_status(&rig.paths, &published(TrustState::default(), Some(attempt)));

        let plan = status(&rig.world).await["rollback"].clone();
        let (code, reply) = call(
            &rig.world,
            Who::Admin,
            Method::POST,
            "/api/v1/updates/rollback",
            Some(json!({ "ack_no_db_rollback": true })),
        )
        .await;
        if server.is_none() {
            assert_eq!(plan["mode"], "with_database", "{plan}");
            assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
            return;
        }
        assert_eq!(plan["mode"], "none", "{plan}");
        assert_eq!(plan["to_version"], "1.2.0");
        let reason = plan["reason"].as_str().unwrap();
        assert!(
            reason.contains(&format!("is version {tools}"))
                && reason.contains("updates.pg_bin_dir"),
            "{reason}"
        );
        assert_eq!(code, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["code"], "pg_tools_missing");
        assert_eq!(rig.launcher.starts.load(Ordering::SeqCst), 0);
        assert!(!rig.service.maintenance().is_on());
        assert!(!rig.paths.state_file().exists());
        assert!(!rig.paths.spool.join("update-request.json").exists());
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
