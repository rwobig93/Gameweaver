#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_protocol::install::{ArtifactSource, HashKind};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::install::download::{Body, ByteSource, FetchError, Opened};
use crate::keystore::Principal;
use crate::runtime::fake::{Call, FakeRuntime};
use crate::runtime::isolation::{
    IsolationConfig, IsolationError, IsolationLauncher, IsolationMode, RunAs,
    STEAM_INSTALL_DIR_ENV, TaskChild, TaskSpec,
};
use crate::steamcmd::SteamLayout;
use crate::steamcmd::bootstrap::ArchiveFetch;
use crate::steamcmd::runner::SteamLauncher;

const APP: u32 = 107_410;
const ITEM: u64 = 450_814_997;
const TARGET: &str = "mods/@450814997";

// ---------------------------------------------------------------------------------------------
// The fake SteamCMD: this test binary, started with `GW_FAKE_WORKSHOP` naming a scenario.

#[test]
fn fake_workshop_steamcmd() {
    let Ok(scenario) = std::env::var("GW_FAKE_WORKSHOP") else {
        return;
    };
    let script = std::env::var("GW_FAKE_RUNSCRIPT")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let quit = |code: i32| -> ! {
        std::io::stdout().flush().unwrap();
        std::process::exit(code)
    };
    if !script.contains(&format!("workshop_download_item {APP} {ITEM} validate"))
        || !script.contains("login anonymous")
        || !script.ends_with("quit\n")
    {
        println!("FAKE: unexpected runscript");
        quit(90);
    }
    let install = PathBuf::from(std::env::var(STEAM_INSTALL_DIR_ENV).unwrap());
    let content =
        install.join(workshop_content(APP, ITEM).replace('/', std::path::MAIN_SEPARATOR_STR));
    let write = |rel: &str, text: &str| {
        let path = content.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let manifest = |time: u64| {
        let path = install.join("steamapps").join("workshop");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join(format!("appworkshop_{APP}.acf")),
            format!(
                "\"AppWorkshop\"\n{{\n\t\"appid\"\t\t\"{APP}\"\n\t\"WorkshopItemsInstalled\"\n\t{{\n\t\t\"{ITEM}\"\n\t\t{{\n\t\t\t\"size\"\t\t\"10\"\n\t\t\t\"timeupdated\"\t\t\"{time}\"\n\t\t}}\n\t}}\n}}\n"
            ),
        )
        .unwrap();
    };
    match scenario.as_str() {
        "v1" => {
            write("mod.cpp", "v1");
            write("addons/a.pbo", "a1");
            write("addons/b.pbo", "b1");
            manifest(1_700_000_000);
        }
        "v2" => {
            write("mod.cpp", "v2");
            write("addons/a.pbo", "a2");
            write("keys/k.bikey", "k2");
            manifest(1_700_000_500);
        }
        "plant" => {
            write("mod.cpp", "v1");
            std::fs::write(install.join("secret.txt"), "game data").unwrap();
            std::fs::hard_link(install.join("secret.txt"), content.join("copy.txt")).unwrap();
            manifest(1_700_000_000);
        }
        "fail" => {
            println!("ERROR! Download item {ITEM} failed (Failure).");
            quit(0);
        }
        _ => quit(91),
    }
    println!(
        "Success. Downloaded item {ITEM} to \"{}\" (10 bytes)",
        content.display()
    );
    quit(0)
}

/// Records the task the runner asks for, then runs the fake instead.
struct FakeWorkshop {
    launcher: IsolationLauncher,
    scenario: Mutex<&'static str>,
    cwd: PathBuf,
    asked: Mutex<Vec<TaskSpec>>,
}

impl FakeWorkshop {
    fn new(cwd: &Path) -> Self {
        let config = IsolationConfig {
            mode: IsolationMode::None,
            servers_root: cwd.join("servers"),
            backups_root: cwd.join("backups"),
            state_dir: cwd.join("state"),
            runtime_dir: cwd.join("run"),
            secret_dir: cwd.join("secret"),
            woven_root: cwd.to_path_buf(),
            shim_source: PathBuf::new(),
        };
        Self {
            launcher: IsolationLauncher::new(config).unwrap(),
            scenario: Mutex::new("v1"),
            cwd: cwd.to_path_buf(),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn play(&self, scenario: &'static str) {
        *self.scenario.lock().unwrap() = scenario;
    }
}

impl SteamLauncher for FakeWorkshop {
    fn spawn(&self, spec: TaskSpec) -> BoxFuture<'_, Result<TaskChild, IsolationError>> {
        Box::pin(async move {
            let mut fake = TaskSpec::new(std::env::current_exe().unwrap(), &self.cwd);
            fake.args = [
                "--exact",
                "mods::tests::fake_workshop_steamcmd",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(str::to_owned)
            .to_vec();
            fake.env = platform_env();
            let scenario = *self.scenario.lock().unwrap();
            fake.env
                .insert("GW_FAKE_WORKSHOP".to_owned(), scenario.to_owned());
            fake.env
                .insert("GW_FAKE_RUNSCRIPT".to_owned(), spec.args[1].clone());
            if let Some(dir) = spec.env.get(STEAM_INSTALL_DIR_ENV) {
                fake.env
                    .insert(STEAM_INSTALL_DIR_ENV.to_owned(), dir.clone());
            }
            fake.stdin = spec.stdin;
            self.asked.lock().unwrap().push(spec);
            self.launcher.run_task(fake, RunAs::Woven).await
        })
    }
}

#[cfg(windows)]
fn platform_env() -> BTreeMap<String, String> {
    crate::runtime::isolation::windows_shim_env(|name| std::env::var(name).ok())
}

#[cfg(unix)]
fn platform_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

struct NoDownload;

impl ArchiveFetch for NoDownload {
    fn fetch(&self) -> BoxFuture<'_, Result<Vec<u8>, SteamError>> {
        Box::pin(async { Err(SteamError::Bootstrap("no network in tests".to_owned())) })
    }
}

// ---------------------------------------------------------------------------------------------
// Fakes of the host

struct PlainEnv {
    hand_backs: AtomicUsize,
}

impl InstallEnv for PlainEnv {
    fn prepare_server_dir(&self, _: Uuid) -> Result<PathBuf, InstallError> {
        Err(InstallError::Runtime(
            "mods never create server directories".into(),
        ))
    }

    fn hand_back(&self, _: &Path) -> Result<(), InstallError> {
        self.hand_backs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Serves fixed bytes for any artifact.
struct Bytes(Vec<u8>);

struct OneBody(Option<Vec<u8>>);

impl Body for OneBody {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>> {
        Box::pin(std::future::ready(Ok(self.0.take())))
    }
}

struct BytesSource(Vec<u8>);

impl ByteSource for BytesSource {
    fn open(&self, from: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
        let from_index = usize::try_from(from).unwrap().min(self.0.len());
        let rest = self.0[from_index..].to_vec();
        Box::pin(std::future::ready(Ok(Opened {
            offset: from,
            total: Some(self.0.len() as u64),
            body: Box::new(OneBody(Some(rest))),
        })))
    }
}

impl SourceFactory for Bytes {
    fn open(&self, _: &ArtifactSource) -> Result<Box<dyn ByteSource>, InstallError> {
        Ok(Box::new(BytesSource(self.0.clone())))
    }
}

#[derive(Default)]
struct Events {
    phases: Mutex<Vec<String>>,
    cancel: CancellationToken,
}

impl RunEvents for Events {
    fn progress<'a>(&'a self, phase: &'a str, _: Option<u8>, _: &'a str) -> BoxFuture<'a, ()> {
        self.phases.lock().unwrap().push(phase.to_owned());
        Box::pin(async {})
    }

    fn guard_code(&self) -> BoxFuture<'_, Option<gw_protocol::command::Sensitive<String>>> {
        Box::pin(async { None })
    }

    fn canceled(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.cancel.cancelled())
    }

    fn touch(&self) {}
}

struct Rig {
    dir: tempfile::TempDir,
    runtime: Arc<FakeRuntime>,
    state: StateStore,
    env: Arc<PlainEnv>,
    steam: Arc<FakeWorkshop>,
    server: Uuid,
    install: PathBuf,
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(&dir.path().join("state"), Principal::CurrentUser)
            .await
            .unwrap();
        let server = Uuid::new_v4();
        let install = dir.path().join("servers").join(server.to_string());
        std::fs::create_dir_all(install.join("mods")).unwrap();
        std::fs::write(install.join("server.bin"), "game").unwrap();
        state
            .servers
            .upsert(&ServerRecord {
                server_id: server.to_string(),
                game_id: "arma3".into(),
                install_dir: install.to_string_lossy().into_owned(),
                desired_state: "running".into(),
                actual_state: "stopped".into(),
                build_version: Some("1".into()),
                definition_json: "{}".into(),
                config_hash: String::new(),
                updated_at: 0,
            })
            .await
            .unwrap();
        let steam = Arc::new(FakeWorkshop::new(dir.path()));
        Self {
            dir,
            runtime: Arc::new(FakeRuntime::new()),
            state,
            env: Arc::new(PlainEnv {
                hand_backs: AtomicUsize::new(0),
            }),
            steam,
            server,
            install,
        }
    }

    fn installer(&self, bytes: &[u8]) -> ModInstaller {
        let layout = SteamLayout::under(self.dir.path());
        std::fs::create_dir_all(&layout.runscripts).unwrap();
        std::fs::create_dir_all(layout.home("anonymous")).unwrap();
        std::fs::write(layout.program("anonymous"), b"").unwrap();
        let bootstrap = Bootstrap::new(
            layout.clone(),
            self.state.settings.clone(),
            Arc::new(NoDownload),
        )
        .without_runtime_check();
        let runner = Runner::new(layout, Arc::clone(&self.steam) as Arc<dyn SteamLauncher>);
        ModInstaller::new(
            Arc::clone(&self.runtime) as Arc<dyn Runtime>,
            self.state.clone(),
            Arc::clone(&self.env) as Arc<dyn InstallEnv>,
            Arc::new(Bytes(bytes.to_vec())),
            self.dir.path().join("state").join("staging-mods"),
        )
        .with_workshop(Workshop::new(bootstrap, runner).with_retry_delays([Duration::ZERO; 2]))
    }

    fn files(&self) -> Vec<String> {
        files_below(&self.install)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.install.join(rel)).unwrap()
    }
}

fn workshop_plan(mod_id: Uuid) -> ModInstallPlan {
    ModInstallPlan {
        mod_id,
        source: ModSource::Workshop {
            app_id: APP,
            item_id: ITEM,
        },
        target_dir: TARGET.into(),
        stop_first: true,
    }
}

fn file_plan(
    mod_id: Uuid,
    data: &[u8],
    archive: Option<ModArchive>,
    target: &str,
) -> ModInstallPlan {
    ModInstallPlan {
        mod_id,
        source: ModSource::File {
            version: "2.0".into(),
            artifact: Artifact {
                source: ArtifactSource::ServerFile {
                    file_id: Uuid::nil(),
                },
                hash_kind: HashKind::Sha256,
                hash: digest_reader(data, HashAlgorithm::Sha256).unwrap().to_hex(),
                max_bytes: 1024 * 1024,
            },
            file_name: "plugin.jar".into(),
            archive,
        },
        target_dir: target.into(),
        stop_first: false,
    }
}

/// Every regular file below `dir`, relative with `/`, sorted.
fn files_below(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.file_type().unwrap().is_dir() {
                walk(&entry.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

// ---------------------------------------------------------------------------------------------
// Tests

#[tokio::test]
async fn a_workshop_install_places_files_under_the_mod_dir_only() {
    let rig = Rig::new().await;
    let installer = rig.installer(b"");
    let before = rig.files();
    let mod_id = Uuid::new_v4();
    let events = Events::default();
    let done = installer
        .install(Uuid::new_v4(), rig.server, &workshop_plan(mod_id), &events)
        .await
        .unwrap();
    assert_eq!(done.version, "1700000000");
    assert_eq!(done.files, 3);
    let added: Vec<String> = rig
        .files()
        .into_iter()
        .filter(|f| !before.contains(f))
        .collect();
    assert_eq!(
        added,
        [
            format!("{TARGET}/addons/a.pbo"),
            format!("{TARGET}/addons/b.pbo"),
            format!("{TARGET}/mod.cpp"),
            format!("steamapps/workshop/appworkshop_{APP}.acf"),
        ],
        "only the mod dir and SteamCMD's own manifest change"
    );
    assert_eq!(rig.read(&format!("{TARGET}/mod.cpp")), "v1");
    assert!(
        !rig.install
            .join(".gameweaver")
            .join("mods")
            .read_dir()
            .unwrap()
            .any(|_| true),
        "the stage is removed"
    );
    let record = rig
        .state
        .mods
        .get(rig.server, mod_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.version, "1700000000");
    assert_eq!(record.files.len(), 3);
    assert_eq!(
        record.dirs.iter().cloned().collect::<Vec<_>>(),
        [TARGET.to_owned(), format!("{TARGET}/addons")],
        "`mods` existed before and is not the mod's"
    );
    let asked = rig.steam.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].env.get(STEAM_INSTALL_DIR_ENV).map(PathBuf::from),
        Some(rig.install.clone())
    );
    assert!(rig.env.hand_backs.load(Ordering::SeqCst) >= 1);
    assert!(
        events
            .phases
            .lock()
            .unwrap()
            .contains(&"placing".to_owned())
    );
}

#[tokio::test]
async fn an_update_replaces_the_files_and_uninstall_removes_exactly_the_installed_ones() {
    let rig = Rig::new().await;
    let installer = rig.installer(b"");
    let mod_id = Uuid::new_v4();
    let events = Events::default();
    installer
        .install(Uuid::new_v4(), rig.server, &workshop_plan(mod_id), &events)
        .await
        .unwrap();
    // The game writes into the mod's folder; the user keeps a file next to it.
    std::fs::write(rig.install.join(TARGET).join("userconfig.txt"), "mine").unwrap();
    std::fs::write(rig.install.join("mods").join("other.txt"), "other").unwrap();

    rig.steam.play("v2");
    let done = installer
        .install(Uuid::new_v4(), rig.server, &workshop_plan(mod_id), &events)
        .await
        .unwrap();
    assert_eq!(done.version, "1700000500");
    let mods: Vec<String> = rig
        .files()
        .into_iter()
        .filter(|f| f.starts_with("mods/"))
        .collect();
    assert_eq!(
        mods,
        [
            format!("{TARGET}/addons/a.pbo"),
            format!("{TARGET}/keys/k.bikey"),
            format!("{TARGET}/mod.cpp"),
            format!("{TARGET}/userconfig.txt"),
            "mods/other.txt".to_owned(),
        ],
        "b.pbo of the old version is gone, the new files are in"
    );
    assert_eq!(rig.read(&format!("{TARGET}/mod.cpp")), "v2");

    let removed = installer.uninstall(rig.server, mod_id, true).await.unwrap();
    assert_eq!(removed.removed, 3);
    assert_eq!(removed.kept, 1, "the mod folder stays for the game's file");
    let mods: Vec<String> = rig
        .files()
        .into_iter()
        .filter(|f| f.starts_with("mods/"))
        .collect();
    assert_eq!(
        mods,
        [
            format!("{TARGET}/userconfig.txt"),
            "mods/other.txt".to_owned()
        ]
    );
    assert!(!rig.install.join(TARGET).join("addons").exists());
    assert!(!rig.install.join(TARGET).join("keys").exists());
    assert!(rig.install.join("server.bin").exists());
    assert!(
        rig.state
            .mods
            .get(rig.server, mod_id)
            .await
            .unwrap()
            .is_none()
    );

    let again = installer.uninstall(rig.server, mod_id, true).await.unwrap();
    assert_eq!(again, ModUninstalled::default());
}

#[tokio::test]
async fn a_target_that_is_not_the_mods_is_never_overwritten() {
    let rig = Rig::new().await;
    let installer = rig.installer(b"");
    std::fs::create_dir_all(rig.install.join(TARGET)).unwrap();
    std::fs::write(rig.install.join(TARGET).join("mod.cpp"), "hand made").unwrap();
    let error = installer
        .install(
            Uuid::new_v4(),
            rig.server,
            &workshop_plan(Uuid::new_v4()),
            &Events::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "mod_path_conflict", "{error}");
    assert_eq!(rig.read(&format!("{TARGET}/mod.cpp")), "hand made");
    assert!(!rig.install.join(TARGET).join("addons").exists());
}

#[tokio::test]
async fn a_link_planted_during_the_download_fails_the_install() {
    let rig = Rig::new().await;
    let installer = rig.installer(b"");
    rig.steam.play("plant");
    let mod_id = Uuid::new_v4();
    let error = installer
        .install(
            Uuid::new_v4(),
            rig.server,
            &workshop_plan(mod_id),
            &Events::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "steam_link_planted", "{error}");
    assert!(!rig.install.join(TARGET).exists());
    assert!(
        rig.state
            .mods
            .get(rig.server, mod_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_failed_download_and_a_missing_steamcmd_are_reported() {
    let rig = Rig::new().await;
    rig.steam.play("fail");
    let error = rig
        .installer(b"")
        .install(
            Uuid::new_v4(),
            rig.server,
            &workshop_plan(Uuid::new_v4()),
            &Events::default(),
        )
        .await
        .unwrap_err();
    // SteamCMD exits 0 after a failed item download; the missing item is what fails it.
    assert_eq!(error.code(), "workshop_item_missing", "{error}");

    let bare = ModInstaller::new(
        Arc::clone(&rig.runtime) as Arc<dyn Runtime>,
        rig.state.clone(),
        Arc::clone(&rig.env) as Arc<dyn InstallEnv>,
        Arc::new(Bytes(Vec::new())),
        rig.dir.path().join("staging"),
    );
    let error = bare
        .install(
            Uuid::new_v4(),
            rig.server,
            &workshop_plan(Uuid::new_v4()),
            &Events::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "workshop_unavailable");
}

#[tokio::test]
async fn mod_archives_go_through_the_safe_extractor() {
    let rig = Rig::new().await;
    let evil = zip_of(&[("plugin/ok.txt", b"ok"), ("../../escape.txt", b"evil")]);
    let error = rig
        .installer(&evil)
        .install(
            Uuid::new_v4(),
            rig.server,
            &file_plan(
                Uuid::new_v4(),
                &evil,
                Some(ModArchive {
                    strip_components: 0,
                    max_extracted_bytes: None,
                }),
                "mods/evil",
            ),
            &Events::default(),
        )
        .await
        .unwrap_err();
    assert!(
        error.code().starts_with("archive_") || error.code() == "invalid_path",
        "{error}"
    );
    assert!(!rig.dir.path().join("servers").join("escape.txt").exists());
    assert!(!rig.install.join("escape.txt").exists());
    assert!(!rig.install.join("mods").join("evil").exists());

    let good = zip_of(&[("top/a.txt", b"a"), ("top/sub/b.txt", b"b")]);
    let mod_id = Uuid::new_v4();
    let done = rig
        .installer(&good)
        .install(
            Uuid::new_v4(),
            rig.server,
            &file_plan(
                mod_id,
                &good,
                Some(ModArchive {
                    strip_components: 1,
                    max_extracted_bytes: None,
                }),
                "mods/good",
            ),
            &Events::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        done,
        ModInstalled {
            version: "2.0".into(),
            files: 2
        }
    );
    assert_eq!(rig.read("mods/good/sub/b.txt"), "b");
}

#[tokio::test]
async fn a_plain_file_is_verified_and_placed_flat() {
    let rig = Rig::new().await;
    let jar = b"PK-not-really-a-jar";
    let mod_id = Uuid::new_v4();
    let done = rig
        .installer(jar)
        .install(
            Uuid::new_v4(),
            rig.server,
            &file_plan(mod_id, jar, None, "mods"),
            &Events::default(),
        )
        .await
        .unwrap();
    assert_eq!(done.files, 1);
    assert_eq!(rig.read("mods/plugin.jar"), "PK-not-really-a-jar");
    let record = rig
        .state
        .mods
        .get(rig.server, mod_id)
        .await
        .unwrap()
        .unwrap();
    assert!(record.dirs.is_empty(), "the mods dir existed");

    let mut tampered = file_plan(Uuid::new_v4(), b"other bytes", None, "mods/x");
    tampered.mod_id = Uuid::new_v4();
    let error = rig
        .installer(jar)
        .install(Uuid::new_v4(), rig.server, &tampered, &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "hash_mismatch");
    assert!(!rig.install.join("mods").join("x").exists());
}

#[tokio::test]
async fn a_running_server_is_stopped_only_when_asked() {
    let rig = Rig::new().await;
    rig.runtime.already_running(rig.server);
    let jar = b"jar";
    let error = rig
        .installer(jar)
        .install(
            Uuid::new_v4(),
            rig.server,
            &file_plan(Uuid::new_v4(), jar, None, "mods"),
            &Events::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "server_running");
    let mut plan = file_plan(Uuid::new_v4(), jar, None, "mods");
    plan.stop_first = true;
    // It could not start again without a person.
    rig.runtime.first_file_missing(rig.server);
    let error = rig
        .installer(jar)
        .install(Uuid::new_v4(), rig.server, &plan, &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "first_start_needed");
    assert!(rig.runtime.state(rig.server).is_alive());
    rig.runtime.first_file_there(rig.server);
    rig.installer(jar)
        .install(Uuid::new_v4(), rig.server, &plan, &Events::default())
        .await
        .unwrap();
    assert!(
        rig.runtime
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Stop(_)))
    );
}

#[tokio::test]
async fn hostile_plans_and_records_are_refused() {
    let rig = Rig::new().await;
    let mut plan = workshop_plan(Uuid::new_v4());
    plan.target_dir = "../outside".into();
    let error = rig
        .installer(b"")
        .install(Uuid::new_v4(), rig.server, &plan, &Events::default())
        .await
        .unwrap_err();
    assert_eq!(error.code(), "invalid_plan");
    assert!(rig.steam.asked.lock().unwrap().is_empty());

    let unknown = rig
        .installer(b"")
        .uninstall(Uuid::new_v4(), Uuid::new_v4(), true)
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), "unknown_server");

    // A record changed outside Woven cannot point an uninstall outside the server directory.
    let mod_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO server_mods (server_id, mod_id, version, files_json, updated_at) \
         VALUES (?1, ?2, '1', ?3, 0)",
    )
    .bind(rig.server.to_string())
    .bind(mod_id.to_string())
    .bind(r#"{"files":["../../escape.txt"],"dirs":[]}"#)
    .execute(&rig.state.mods.pool)
    .await
    .unwrap();
    let error = rig
        .installer(b"")
        .uninstall(rig.server, mod_id, true)
        .await
        .unwrap_err();
    assert_eq!(error.code(), crate::exec::codes::STATE_ERROR);
}

#[test]
fn time_updated_is_read_from_the_installed_items_only() {
    let text = format!(
        "\"AppWorkshop\"\n{{\n\t\"appid\"\t\"{APP}\"\n\t\"WorkshopItemsInstalled\"\n\t{{\n\t\t\"{ITEM}\"\n\t\t{{\n\t\t\t\"size\"\t\"1\"\n\t\t\t\"timeupdated\"\t\"1699\"\n\t\t}}\n\t}}\n\t\"WorkshopItemDetails\"\n\t{{\n\t\t\"{ITEM}\"\n\t\t{{\n\t\t\t\"timeupdated\"\t\"9999\"\n\t\t}}\n\t}}\n}}\n"
    );
    assert_eq!(time_updated(&text, ITEM).as_deref(), Some("1699"));
    assert_eq!(time_updated(&text, 1), None);
    assert_eq!(
        time_updated(&text.replace("1699", "16x9"), ITEM),
        None,
        "not a number"
    );
    assert_eq!(time_updated("{ unbalanced", ITEM), None);
}

#[test]
fn the_workshop_runscript_cannot_be_broken_out_of() {
    let script = workshop_runscript(Path::new("/srv/x"), APP, ITEM).unwrap();
    assert!(script.contains("force_install_dir \"/srv/x\"\n"));
    assert!(script.contains(&format!("workshop_download_item {APP} {ITEM} validate\n")));
    assert!(workshop_runscript(Path::new("/srv/x\"\nquit"), APP, ITEM).is_err());
    assert!(workshop_runscript(Path::new("/srv/x"), 0, ITEM).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_does_not_follow_a_planted_directory_link() {
    let rig = Rig::new().await;
    let installer = rig.installer(b"");
    let mod_id = Uuid::new_v4();
    installer
        .install(
            Uuid::new_v4(),
            rig.server,
            &workshop_plan(mod_id),
            &Events::default(),
        )
        .await
        .unwrap();
    let addons = rig.install.join(TARGET).join("addons");
    std::fs::remove_dir_all(&addons).unwrap();
    std::fs::create_dir_all(rig.install.join("keep")).unwrap();
    std::fs::write(rig.install.join("keep").join("a.pbo"), "not the mod's").unwrap();
    std::os::unix::fs::symlink("../../../keep", &addons).unwrap();
    let removed = installer.uninstall(rig.server, mod_id, true).await.unwrap();
    assert_eq!(removed.removed, 1, "only mod.cpp");
    assert_eq!(rig.read("keep/a.pbo"), "not the mod's");
}
