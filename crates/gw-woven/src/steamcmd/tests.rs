#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use gw_protocol::steam::SteamLogin;

use super::bootstrap::{ArchiveFetch, Bootstrap};
use super::fake::{APP, BUILD, Events, FakeSteam};
use super::*;
use crate::install::InstallError;
use crate::keystore::Principal;
use crate::runtime::fake::{Call, FakeRuntime};

struct PlainEnv {
    root: PathBuf,
    hand_backs: AtomicUsize,
}

impl InstallEnv for PlainEnv {
    fn prepare_server_dir(&self, server_id: Uuid) -> Result<PathBuf, InstallError> {
        let dir = self.root.join(server_id.to_string());
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn hand_back(&self, _: &Path) -> Result<(), InstallError> {
        self.hand_backs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct NoDownload;

impl ArchiveFetch for NoDownload {
    fn fetch(&self) -> futures_util::future::BoxFuture<'_, Result<Vec<u8>, SteamError>> {
        Box::pin(async { Err(SteamError::Bootstrap("no network in tests".to_owned())) })
    }
}

struct FixedDisk(Option<u64>);

impl DiskSpace for FixedDisk {
    fn available(&self, _: &Path) -> Option<u64> {
        self.0
    }
}

const GIB: u64 = 1024 * 1024 * 1024;

struct Rig {
    dir: tempfile::TempDir,
    runtime: Arc<FakeRuntime>,
    state: StateStore,
    env: Arc<PlainEnv>,
    server: Uuid,
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let env = Arc::new(PlainEnv {
            root: dir.path().join("servers"),
            hand_backs: AtomicUsize::new(0),
        });
        Self {
            dir,
            runtime: Arc::new(FakeRuntime::new()),
            state,
            env,
            server: Uuid::new_v4(),
        }
    }

    fn installer(
        &self,
        scenario: &'static str,
        free: Option<u64>,
    ) -> (SteamInstaller, Arc<FakeSteam>) {
        let layout = SteamLayout::under(self.dir.path());
        std::fs::create_dir_all(&layout.runscripts).unwrap();
        // An unpacked `SteamCMD`, so the bootstrap has nothing to download.
        std::fs::create_dir_all(layout.home("anonymous")).unwrap();
        std::fs::write(layout.program("anonymous"), b"").unwrap();
        let fake = Arc::new(FakeSteam::new(scenario, self.dir.path()));
        let bootstrap = Bootstrap::new(
            layout.clone(),
            self.state.settings.clone(),
            Arc::new(NoDownload),
        )
        .without_runtime_check();
        let runner = Runner::new(layout, Arc::clone(&fake) as Arc<dyn runner::SteamLauncher>);
        let installer = SteamInstaller::new(
            Arc::clone(&self.runtime) as Arc<dyn Runtime>,
            self.state.clone(),
            Arc::clone(&self.env) as Arc<dyn InstallEnv>,
            bootstrap,
            runner,
        )
        .with_disks(Arc::new(FixedDisk(free)))
        .with_retry_delays([Duration::ZERO; 2]);
        (installer, fake)
    }

    fn job(&self) -> SteamJob {
        SteamJob {
            server_id: self.server,
            game_id: "cs2".to_owned(),
            source: SteamSource {
                app_id: APP,
                login: SteamLogin::Anonymous,
                branch: None,
                definition: Some(serde_json::json!({ "id": "cs2" })),
                size_estimate_bytes: Some(5 * GIB),
            },
            branch: None,
            validate: false,
        }
    }

    async fn record(&self) -> Option<ServerRecord> {
        self.state
            .servers
            .get(&self.server.to_string())
            .await
            .unwrap()
    }

    fn install_dir(&self) -> PathBuf {
        self.env.root.join(self.server.to_string())
    }
}

#[tokio::test]
async fn a_first_install_records_the_build_and_hands_the_files_back() {
    let rig = Rig::new().await;
    let (installer, fake) = rig.installer("success", Some(100 * GIB));
    let done = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap();
    assert_eq!(
        done,
        SteamInstalled {
            build_version: BUILD.to_owned(),
            app_id: APP,
            removed_links: 0,
        }
    );
    let record = rig.record().await.unwrap();
    assert_eq!(record.actual_state, "stopped");
    assert_eq!(record.build_version.as_deref(), Some(BUILD));
    assert_eq!(record.definition_json, r#"{"id":"cs2"}"#);
    assert_eq!(rig.env.hand_backs.load(Ordering::SeqCst), 1);
    assert!(!rig.runtime.calls().contains(&Call::Stop(rig.server)));
    let asked = fake.asked.lock().unwrap();
    assert_eq!(
        asked[0]
            .env
            .get(crate::runtime::isolation::STEAM_INSTALL_DIR_ENV)
            .map(PathBuf::from),
        Some(rig.install_dir())
    );
}

#[tokio::test]
async fn an_update_stops_the_running_server_first_and_validates_on_request() {
    let rig = Rig::new().await;
    let (installer, _) = rig.installer("success", Some(100 * GIB));
    installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap();
    rig.runtime.already_running(rig.server);

    let (installer, fake) = rig.installer("success", Some(100 * GIB));
    let mut job = rig.job();
    job.validate = true;
    job.source.definition = None;
    // It could not start again without a person.
    rig.runtime.first_file_missing(rig.server);
    let refused = installer.install(&job, &Events::default()).await;
    assert_eq!(refused.unwrap_err().code(), "first_start_needed");
    assert!(rig.runtime.state(rig.server).is_alive());
    rig.runtime.first_file_there(rig.server);
    installer.install(&job, &Events::default()).await.unwrap();
    assert!(rig.runtime.calls().contains(&Call::Stop(rig.server)));
    let record = rig.record().await.unwrap();
    assert_eq!(record.actual_state, "stopped");
    assert_eq!(record.definition_json, r#"{"id":"cs2"}"#);
    let asked = fake.asked.lock().unwrap();
    assert!(Path::new(&asked[0].args[1]).starts_with(rig.dir.path()));
}

/// Notes the stored definition at every step, which is what a Woven that dies there leaves, and
/// changes the desired state on the way, as a sync does.
struct Watch {
    state: StateStore,
    server: String,
    seen: std::sync::Mutex<Vec<String>>,
}

impl RunEvents for Watch {
    fn progress<'a>(
        &'a self,
        _: &'a str,
        _: Option<u8>,
        _: &'a str,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(async move {
            let servers = &self.state.servers;
            let record = servers.get(&self.server).await.unwrap().unwrap();
            self.seen.lock().unwrap().push(record.definition_json);
            servers
                .set_desired(&self.server, "running", 1)
                .await
                .unwrap();
        })
    }

    fn guard_code(
        &self,
    ) -> futures_util::future::BoxFuture<'_, Option<gw_protocol::command::Sensitive<String>>> {
        Box::pin(std::future::ready(None))
    }

    fn canceled(&self) -> futures_util::future::BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }

    fn touch(&self) {}
}

#[tokio::test]
async fn the_definition_changes_only_when_the_run_succeeded() {
    let rig = Rig::new().await;
    let run = async |scenario: &'static str, definition: Option<&str>| {
        let watch = Watch {
            state: rig.state.clone(),
            server: rig.server.to_string(),
            seen: std::sync::Mutex::default(),
        };
        let (installer, _) = rig.installer(scenario, Some(100 * GIB));
        let mut job = rig.job();
        job.source.definition = definition.map(|id| serde_json::json!({ "id": id }));
        let done = installer.install(&job, &watch).await.is_ok();
        (done, watch.seen.into_inner().unwrap())
    };
    for _ in 0..2 {
        assert!(!run("disk", Some("old")).await.0);
        let record = rig.record().await.unwrap();
        assert_eq!(record.actual_state, "not_installed");
        assert_eq!(record.definition_json, "{}");
    }
    assert!(run("success", Some("old")).await.0);
    assert_eq!(
        rig.record().await.unwrap().definition_json,
        r#"{"id":"old"}"#
    );

    let (done, seen) = run("disk", Some("new")).await;
    assert!(!done && !seen.is_empty());
    assert!(
        seen.iter().all(|stored| stored == r#"{"id":"old"}"#),
        "{seen:?}"
    );
    let record = rig.record().await.unwrap();
    assert_eq!(record.definition_json, r#"{"id":"old"}"#);
    assert_eq!(record.actual_state, "stopped");
    assert_eq!(record.desired_state, "running", "set during the run");

    assert!(run("success", None).await.0);
    assert_eq!(
        rig.record().await.unwrap().definition_json,
        r#"{"id":"old"}"#
    );
    assert!(run("success", Some("new")).await.0);
    assert_eq!(
        rig.record().await.unwrap().definition_json,
        r#"{"id":"new"}"#
    );
}

#[tokio::test]
async fn links_are_removed_before_the_run_and_a_link_planted_during_it_fails_the_command() {
    let rig = Rig::new().await;
    let dir = rig.env.prepare_server_dir(rig.server).unwrap();
    std::fs::write(dir.join("x"), b"x").unwrap();
    std::fs::hard_link(dir.join("x"), dir.join("y")).unwrap();
    // A server directory without a record still installs as a first install.
    let (installer, _) = rig.installer("success", Some(100 * GIB));
    let done = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap();
    assert_eq!(done.removed_links, 1);

    let rig = Rig::new().await;
    let (installer, _) = rig.installer("plant", Some(100 * GIB));
    let error = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "steam_link_planted");
    assert_eq!(rig.record().await.unwrap().actual_state, "not_installed");
    assert_eq!(rig.env.hand_backs.load(Ordering::SeqCst), 0);
}

#[cfg(windows)]
#[tokio::test]
async fn a_deduplicated_file_survives_an_install() {
    let rig = Rig::new().await;
    let dir = rig.env.prepare_server_dir(rig.server).unwrap();
    std::fs::write(dir.join("world.db"), b"saved").unwrap();
    gw_common::fs_meta::set_reparse_tag(&dir.join("world.db"), 0x8000_0013).unwrap();
    let (installer, _) = rig.installer("success", Some(100 * GIB));
    let done = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap();
    assert_eq!(done.removed_links, 0);
    assert!(std::fs::symlink_metadata(dir.join("world.db")).is_ok());
}

#[tokio::test]
async fn too_little_disk_space_fails_before_steamcmd_runs() {
    let rig = Rig::new().await;
    let (installer, fake) = rig.installer("success", Some(GIB));
    let error = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "disk_full");
    assert_eq!(fake.asked.lock().unwrap().len(), 0);

    let mut job = rig.job();
    job.source.size_estimate_bytes = None;
    let (installer, _) = rig.installer("success", Some(19 * GIB));
    assert_eq!(
        installer
            .install(&job, &Events::default())
            .await
            .unwrap_err()
            .code(),
        "disk_full"
    );
    let (installer, _) = rig.installer("success", Some(19 * GIB));
    let installer = installer.with_min_free_gb(10);
    installer.install(&job, &Events::default()).await.unwrap();
}

#[tokio::test]
async fn an_interrupted_update_is_retried_and_other_failures_are_not() {
    let rig = Rig::new().await;
    let (installer, fake) = rig.installer("flaky", Some(100 * GIB));
    let events = Events::default();
    installer.install(&rig.job(), &events).await.unwrap();
    assert_eq!(fake.asked.lock().unwrap().len(), 2);
    assert!(events.phases().contains(&"retrying".to_owned()));

    let rig = Rig::new().await;
    let (installer, fake) = rig.installer("interrupted", Some(100 * GIB));
    let error = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "steam_update_interrupted");
    assert_eq!(fake.asked.lock().unwrap().len(), 3);

    let rig = Rig::new().await;
    let (installer, fake) = rig.installer("disk", Some(100 * GIB));
    let error = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "disk_full");
    assert_eq!(fake.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_run_without_an_app_manifest_fails() {
    let rig = Rig::new().await;
    let (installer, _) = rig.installer("no_manifest", Some(100 * GIB));
    let error = installer
        .install(&rig.job(), &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "steam_manifest_missing");
}

#[tokio::test]
async fn the_archive_hash_is_recorded_on_first_sight_and_a_changed_copy_is_downloaded_again() {
    struct Serve(Vec<u8>, AtomicUsize);
    impl ArchiveFetch for Serve {
        fn fetch(&self) -> futures_util::future::BoxFuture<'_, Result<Vec<u8>, SteamError>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            let bytes = self.0.clone();
            Box::pin(async move { Ok(bytes) })
        }
    }
    let rig = Rig::new().await;
    let layout = SteamLayout::under(rig.dir.path());
    let serve = Arc::new(Serve(b"archive one".to_vec(), AtomicUsize::new(0)));
    let bootstrap = Bootstrap::new(
        layout.clone(),
        rig.state.settings.clone(),
        Arc::clone(&serve) as Arc<dyn ArchiveFetch>,
    );
    bootstrap.ensure_archive().await.unwrap();
    bootstrap.ensure_archive().await.unwrap();
    assert_eq!(serve.1.load(Ordering::SeqCst), 1);
    let pin = rig
        .state
        .settings
        .get(bootstrap::PIN_SETTING)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pin.len(), 64);

    std::fs::write(layout.archive_path(), b"tampered").unwrap();
    bootstrap.ensure_archive().await.unwrap();
    assert_eq!(serve.1.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read(layout.archive_path()).unwrap(),
        b"archive one"
    );
}
