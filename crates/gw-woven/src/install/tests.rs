#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_common::net::{
    CallerHosts, HostAllowlist, Lookup, LookupFuture, NetClientBuilder, SharedAllowlist,
};
use gw_common::paths::Confined;
use gw_gamedef::Definition;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

use super::discovery::Discovery;
use super::download::{
    Body, ByteSource, Downloader, FetchError, Opened, ServerSource, VendorSource,
};
use super::manual::{InstallerConfig, ManualInstaller};
use super::requirements::JavaProbe;
use super::{
    Acceptance, Artifact, ArtifactSource, DiscoverySpec, HashKind, InstallEnv, InstallError,
    Layout, ManualPlan, NoProgress, ProgressSink, SourceFactory,
};
use crate::keystore::Principal;
use crate::runtime::fake::{Call, FakeRuntime};
use crate::runtime::{ActualState, AttachOutcome, Orphan, Runtime, RuntimeError};
use crate::state::{ServerRecord, StateStore};

// ---------------------------------------------------------------------------------------------
// Builders

fn sha256_hex(data: &[u8]) -> String {
    digest_reader(data, HashAlgorithm::Sha256).unwrap().to_hex()
}

fn sha1_hex(data: &[u8]) -> String {
    digest_reader(data, HashAlgorithm::Sha1).unwrap().to_hex()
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

fn tar_with_symlink() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.as_old_mut().name[..4].copy_from_slice(b"etc2");
    header.set_entry_type(tar::EntryType::Symlink);
    header.as_old_mut().linkname[..4].copy_from_slice(b"/etc");
    header.set_size(0);
    header.set_mode(0o777);
    header.set_cksum();
    builder.append(&header, &b""[..]).unwrap();
    builder.into_inner().unwrap()
}

fn read_file(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

/// Every regular file below `dir`, relative, sorted.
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

// ---------------------------------------------------------------------------------------------
// Fakes

/// Serves `data` from any offset, in small pieces.
struct MemorySource {
    data: Vec<u8>,
    opens: Mutex<Vec<u64>>,
    /// Deliver this many bytes of the first answer, then fail.
    break_first_after: Option<usize>,
}

impl MemorySource {
    fn new(data: &[u8]) -> Arc<Self> {
        Arc::new(Self {
            data: data.to_vec(),
            opens: Mutex::new(Vec::new()),
            break_first_after: None,
        })
    }

    fn flaky(data: &[u8], after: usize) -> Arc<Self> {
        Arc::new(Self {
            data: data.to_vec(),
            opens: Mutex::new(Vec::new()),
            break_first_after: Some(after),
        })
    }

    fn opens(&self) -> Vec<u64> {
        self.opens.lock().unwrap().clone()
    }
}

struct PiecesBody {
    pieces: VecDeque<Vec<u8>>,
    then_fail: bool,
}

impl Body for PiecesBody {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>> {
        let next = match self.pieces.pop_front() {
            Some(piece) => Ok(Some(piece)),
            None if self.then_fail => Err(FetchError::Transient("connection reset".into())),
            None => Ok(None),
        };
        Box::pin(std::future::ready(next))
    }
}

impl ByteSource for MemorySource {
    fn open(&self, from: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
        let first = {
            let mut opens = self.opens.lock().unwrap();
            opens.push(from);
            opens.len() == 1
        };
        let start = usize::try_from(from).unwrap();
        let mut rest = self.data[start..].to_vec();
        let mut then_fail = false;
        if let (true, Some(after)) = (first, self.break_first_after) {
            rest.truncate(after);
            then_fail = true;
        }
        let pieces = rest.chunks(7).map(<[u8]>::to_vec).collect();
        Box::pin(std::future::ready(Ok(Opened {
            offset: from,
            total: Some(self.data.len() as u64),
            body: Box::new(PiecesBody { pieces, then_fail }),
        })))
    }
}

struct Shared<T>(Arc<T>);

impl<T: ByteSource> ByteSource for Shared<T> {
    fn open(&self, from: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
        self.0.open(from)
    }
}

struct Sources<T>(Arc<T>);

impl<T: ByteSource + 'static> SourceFactory for Sources<T> {
    fn open(&self, _: &ArtifactSource) -> Result<Box<dyn ByteSource>, InstallError> {
        Ok(Box::new(Shared(Arc::clone(&self.0))))
    }
}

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

struct FixedJava(Result<u16, String>);

impl JavaProbe for FixedJava {
    fn major<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Result<u16, InstallError>> {
        Box::pin(std::future::ready(
            self.0.clone().map_err(InstallError::JavaUnreadable),
        ))
    }
}

#[derive(Default)]
struct Recording {
    phases: Mutex<Vec<String>>,
    last: Mutex<String>,
}

impl ProgressSink for Recording {
    fn report<'a>(&'a self, phase: &'a str, _: Option<u8>, text: &'a str) -> BoxFuture<'a, ()> {
        self.phases.lock().unwrap().push(phase.to_owned());
        text.clone_into(&mut self.last.lock().unwrap());
        Box::pin(std::future::ready(()))
    }

    fn is_canceled(&self) -> bool {
        false
    }
}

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

    fn installer<T: ByteSource + 'static>(&self, source: &Arc<T>) -> ManualInstaller {
        self.installer_with_java(source, None)
    }

    fn installer_with_java<T: ByteSource + 'static>(
        &self,
        source: &Arc<T>,
        java: Option<PathBuf>,
    ) -> ManualInstaller {
        ManualInstaller::new(
            Arc::clone(&self.runtime) as Arc<dyn Runtime>,
            self.state.clone(),
            Arc::clone(&self.env) as Arc<dyn InstallEnv>,
            Arc::new(Sources(Arc::clone(source))),
            InstallerConfig {
                staging_root: self.dir.path().join("staging"),
                java,
                dotnet: Some(self.dir.path().join("dotnet")),
            },
        )
        .with_downloader(Downloader::new().retry_delay(Duration::ZERO))
    }

    fn install_dir(&self) -> PathBuf {
        self.env.root.join(self.server.to_string())
    }

    fn staging_dir(&self) -> PathBuf {
        self.dir.path().join("staging")
    }

    fn plan(&self, data: &[u8], layout: Layout) -> ManualPlan {
        ManualPlan {
            server_id: self.server,
            game_id: "demo".to_owned(),
            version: "1.0".to_owned(),
            artifact: Artifact {
                source: ArtifactSource::ServerFile {
                    file_id: Uuid::new_v4(),
                },
                hash_kind: HashKind::Sha256,
                hash: sha256_hex(data),
                max_bytes: 64 * 1024 * 1024,
            },
            layout,
            requires_acceptance: false,
            acceptance: None,
            discovery: None,
            stop_first: false,
        }
    }

    async fn record(&self) -> ServerRecord {
        self.state
            .servers
            .get(&self.server.to_string())
            .await
            .unwrap()
            .unwrap()
    }
}

fn archive_layout() -> Layout {
    Layout::Archive {
        strip_components: 0,
        max_extracted_bytes: None,
    }
}

async fn install(
    rig: &Rig,
    data: &[u8],
    plan: &ManualPlan,
) -> Result<super::ManualInstalled, InstallError> {
    let installer = rig.installer(&MemorySource::new(data));
    installer
        .install(Uuid::new_v4(), plan, &Definition::empty(), &NoProgress)
        .await
}

async fn install_version(rig: &Rig, version: &str, data: &[u8]) -> super::ManualInstalled {
    let mut plan = rig.plan(data, archive_layout());
    plan.version = version.to_owned();
    install(rig, data, &plan).await.unwrap()
}

// ---------------------------------------------------------------------------------------------
// Verification and placement

#[tokio::test]
async fn a_tampered_file_fails_before_anything_appears_in_the_install_dir() {
    let rig = Rig::new().await;
    let plan = rig.plan(
        b"the real file",
        Layout::Binary {
            path: "server.jar".into(),
        },
    );

    let error = install(&rig, b"a tampered file", &plan).await.unwrap_err();

    assert_eq!(error.code(), "hash_mismatch");
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
    assert!(!rig.install_dir().join("server.jar").exists());
    assert!(
        files_below(&rig.staging_dir()).is_empty(),
        "staging copy deleted"
    );
    assert_eq!(rig.record().await.actual_state, "not_installed");
}

#[tokio::test]
async fn a_binary_is_placed_and_the_result_reports_the_hash() {
    let rig = Rig::new().await;
    let data = b"jar bytes";
    let plan = rig.plan(
        data,
        Layout::Binary {
            path: "bin/server.jar".into(),
        },
    );

    let done = install(&rig, data, &plan).await.unwrap();

    assert_eq!(read_file(&rig.install_dir(), "bin/server.jar"), "jar bytes");
    assert_eq!(done.build_version, "1.0");
    assert_eq!(done.artifact_sha256, sha256_hex(data));
    let record = rig.record().await;
    assert_eq!(record.build_version.as_deref(), Some("1.0"));
    assert_eq!(record.actual_state, "stopped");
    assert!(rig.env.hand_backs.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn a_sha1_vendor_hash_is_verified_and_the_sha256_still_reported() {
    let rig = Rig::new().await;
    let data = b"vendor jar";
    let mut plan = rig.plan(
        data,
        Layout::Binary {
            path: "server.jar".into(),
        },
    );
    plan.artifact.source = ArtifactSource::Vendor {
        url: "https://downloads.example.test/server.jar".into(),
        allowed_hosts: vec!["downloads.example.test".into()],
    };
    plan.artifact.hash_kind = HashKind::Sha1;
    plan.artifact.hash = sha1_hex(data);

    let done = install(&rig, data, &plan).await.unwrap();

    assert_eq!(done.artifact_sha256, sha256_hex(data));
}

#[tokio::test]
async fn an_interrupted_download_resumes_from_where_it_stopped() {
    let rig = Rig::new().await;
    let data: Vec<u8> = (0..200u8).collect();
    let plan = rig.plan(
        &data,
        Layout::Binary {
            path: "server.jar".into(),
        },
    );
    let source = MemorySource::flaky(&data, 70);
    let installer = rig.installer(&source);

    installer
        .install(Uuid::new_v4(), &plan, &Definition::empty(), &NoProgress)
        .await
        .unwrap();

    assert_eq!(source.opens(), vec![0, 70]);
    assert_eq!(
        std::fs::read(rig.install_dir().join("server.jar")).unwrap(),
        data
    );
}

#[tokio::test]
async fn a_download_gives_up_after_three_attempts() {
    struct Dead(AtomicUsize);
    impl ByteSource for Dead {
        fn open(&self, _: u64) -> BoxFuture<'_, Result<Opened, FetchError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::ready(Err(FetchError::Transient(
                "down".into(),
            ))))
        }
    }
    let rig = Rig::new().await;
    let plan = rig.plan(
        b"x",
        Layout::Binary {
            path: "server.jar".into(),
        },
    );
    let source = Arc::new(Dead(AtomicUsize::new(0)));
    let installer = rig.installer(&source);

    let error = installer
        .install(Uuid::new_v4(), &plan, &Definition::empty(), &NoProgress)
        .await
        .unwrap_err();

    assert_eq!(error.code(), "download_failed");
    assert_eq!(source.0.load(Ordering::SeqCst), 3);
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
}

#[tokio::test]
async fn a_download_over_the_size_cap_is_refused() {
    let rig = Rig::new().await;
    let data = vec![7u8; 4096];
    let mut plan = rig.plan(
        &data,
        Layout::Binary {
            path: "server.jar".into(),
        },
    );
    plan.artifact.max_bytes = 1000;

    let error = install(&rig, &data, &plan).await.unwrap_err();

    assert_eq!(error.code(), "download_too_large");
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------------
// Hostile archives

#[tokio::test]
async fn a_zip_slip_archive_fails_and_writes_nothing() {
    let rig = Rig::new().await;
    let zip = zip_of(&[("ok.txt", b"fine"), ("../evil.txt", b"pwn")]);
    let plan = rig.plan(&zip, archive_layout());

    let error = install(&rig, &zip, &plan).await.unwrap_err();

    assert_eq!(error.code(), "archive_invalid_path");
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
    assert!(!rig.env.root.join("evil.txt").exists());
    assert!(!rig.dir.path().join("evil.txt").exists());
}

#[tokio::test]
async fn an_absolute_or_drive_entry_fails() {
    for name in ["/etc/passwd", "C:/evil.txt", "a/../../evil"] {
        let rig = Rig::new().await;
        let zip = zip_of(&[(name, b"pwn")]);
        let plan = rig.plan(&zip, archive_layout());
        let error = install(&rig, &zip, &plan).await.unwrap_err();
        assert_eq!(error.code(), "archive_invalid_path", "{name}");
        assert!(files_below(&rig.install_dir()).is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_symlink_entry_fails() {
    let rig = Rig::new().await;
    let tar = tar_with_symlink();
    let plan = rig.plan(&tar, archive_layout());

    let error = install(&rig, &tar, &plan).await.unwrap_err();

    assert_eq!(error.code(), "archive_link_or_special");
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
}

#[tokio::test]
async fn a_decompression_bomb_is_stopped_by_the_ratio_cap() {
    let rig = Rig::new().await;
    let zip = zip_of(&[("zeros.bin", &vec![0u8; 16 * 1024 * 1024])]);
    let plan = rig.plan(&zip, archive_layout());

    let error = install(&rig, &zip, &plan).await.unwrap_err();

    assert!(
        matches!(
            error.code(),
            "archive_ratio" | "archive_too_large" | "archive_file_too_large"
        ),
        "{error}"
    );
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
}

#[tokio::test]
async fn the_extracted_size_cap_of_the_plan_applies() {
    let rig = Rig::new().await;
    let noise: Vec<u8> = (0..300_000u32)
        .map(|i| u8::try_from(i.wrapping_mul(2_654_435_761) >> 24).unwrap())
        .collect();
    let zip = zip_of(&[("a.bin", &noise), ("b.bin", &noise)]);
    let mut plan = rig.plan(
        &zip,
        Layout::Archive {
            strip_components: 0,
            max_extracted_bytes: Some(400_000),
        },
    );
    plan.artifact.max_bytes = 10 * 1024 * 1024;

    let error = install(&rig, &zip, &plan).await.unwrap_err();

    assert!(
        matches!(error.code(), "archive_too_large" | "archive_file_too_large"),
        "{error}"
    );
    assert_eq!(files_below(&rig.install_dir()), Vec::<String>::new());
}

#[tokio::test]
async fn an_archive_cannot_write_into_the_reserved_directory() {
    let rig = Rig::new().await;
    let zip = zip_of(&[(".gameweaver/last-exit.json", b"{}")]);
    let plan = rig.plan(&zip, archive_layout());

    let error = install(&rig, &zip, &plan).await.unwrap_err();

    assert_eq!(error.code(), "archive_reserved_path");
}

#[tokio::test]
async fn a_file_that_is_not_an_archive_is_refused() {
    let rig = Rig::new().await;
    let data = b"plain text, not an archive";
    let plan = rig.plan(data, archive_layout());

    let error = install(&rig, data, &plan).await.unwrap_err();

    assert_eq!(error.code(), "archive_format");
}

#[tokio::test]
async fn a_hostile_plan_is_refused_before_any_work() {
    let rig = Rig::new().await;
    for layout in [
        Layout::Binary {
            path: "../escape.jar".into(),
        },
        Layout::Binary {
            path: ".gameweaver/previous/x".into(),
        },
        Layout::Binary {
            path: "/abs.jar".into(),
        },
    ] {
        let plan = rig.plan(b"x", layout);
        let error = install(&rig, b"x", &plan).await.unwrap_err();
        assert_eq!(error.code(), "invalid_plan");
    }
    assert!(!rig.env.root.exists(), "no server directory was created");
}

// ---------------------------------------------------------------------------------------------
// Execute bits

/// The layout of the vendor's Terraria zip, whose Linux program has no execute bit.
#[cfg(unix)]
#[tokio::test]
async fn only_the_programs_of_the_definition_become_executable() {
    use std::os::unix::fs::PermissionsExt;
    let definition: Definition = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "launch": [
            { "key": "l", "os": "linux", "executable": "1462/Linux/TerrariaServer.bin.x86_64" },
            { "key": "w", "os": "windows", "executable": "1462/Windows/TerrariaServer.exe" },
            { "key": "s", "os": "linux", "executable": "start.sh", "interpreter": "bash" },
            { "key": "m", "os": "linux", "executable": "not/in/the/archive" },
        ],
    }))
    .unwrap();
    let rig = Rig::new().await;
    let files = [
        "1462/Linux/TerrariaServer.bin.x86_64",
        "1462/Linux/monoconfig",
        "1462/Windows/TerrariaServer.exe",
        "start.sh",
    ];
    let archive = zip_of(&files.map(|name| (name, &b"x"[..])));
    let run = |data: Vec<u8>, layout| {
        let plan = rig.plan(&data, layout);
        let (installer, definition) = (rig.installer(&MemorySource::new(&data)), &definition);
        async move {
            let id = Uuid::new_v4();
            installer.install(id, &plan, definition, &NoProgress).await
        }
    };
    let runs = |name: &str| {
        let meta = std::fs::metadata(rig.install_dir().join(name)).unwrap();
        meta.permissions().mode() & 0o111 != 0
    };
    run(archive, archive_layout()).await.unwrap();
    assert_eq!(files.map(runs), [true, false, false, false]);

    for (path, expected) in [(files[0], true), ("server.jar", false)] {
        let layout = Layout::Binary { path: path.into() };
        run(b"single".to_vec(), layout).await.unwrap();
        assert_eq!(runs(path), expected, "{path}");
    }
}

#[tokio::test]
async fn only_the_folder_of_this_system_is_installed_and_saves_beside_it_stay() {
    let definition = |windows: &str, linux: &str| -> Definition {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "archive_folder": { "windows": windows, "linux": linux },
        }))
        .unwrap()
    };
    let rig = Rig::new().await;
    let release = |version: &str| {
        let name = |rest: &str| format!("{version}/{rest}");
        let content = version.as_bytes().to_vec();
        let names = ["Linux/server", "Windows/server", "Mac/app/server"].map(name);
        zip_of(&names.each_ref().map(|name| (name.as_str(), &content[..])))
    };
    let run = |data: Vec<u8>, definition: Definition| {
        let plan = rig.plan(&data, archive_layout());
        let installer = rig.installer(&MemorySource::new(&data));
        async move {
            let id = Uuid::new_v4();
            installer.install(id, &plan, &definition, &NoProgress).await
        }
    };
    let both = definition("*/Windows", "*/Linux");
    run(release("1449"), both.clone()).await.unwrap();
    let dir = rig.install_dir();
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("server"), "1449");
    std::fs::create_dir(dir.join("worlds")).unwrap();
    std::fs::write(dir.join("worlds/a.wld"), "world").unwrap();
    run(release("1462"), both).await.unwrap();
    assert_eq!(
        (read("server"), read("worlds/a.wld")),
        ("1462".into(), "world".into())
    );
    assert!(!dir.join("1462").exists() && !dir.join("Mac").exists());

    // No such folder, or several where one is meant.
    for folder in ["*/Solaris", "1462/*", "*/Linux/server", "*/Mac/app/x"] {
        let refused = run(release("1462"), definition(folder, folder)).await;
        assert_eq!(
            refused.unwrap_err().code(),
            "archive_folder_missing",
            "{folder}"
        );
        assert_eq!(read("server"), "1462");
    }
}

#[tokio::test]
async fn saves_of_the_old_layout_are_not_left_behind() {
    let definition = |folder: Option<&str>, worlds: &str| -> Definition {
        let folder = folder.map(|f| serde_json::json!({ "windows": f, "linux": f }));
        let mut document = serde_json::json!({
            "schema_version": 1,
            "resources": [{
                "key": "worlds", "kind": "save_data", "content": "ignore",
                "path_windows": worlds, "path_linux": worlds,
            }],
        });
        if let Some(folder) = folder {
            document["archive_folder"] = folder;
        }
        serde_json::from_value(document).unwrap()
    };
    let rig = Rig::new().await;
    let run = |version: &str, definition: Definition| {
        let data = zip_of(&[
            ("pack/server", version.as_bytes()),
            ("pack/worlds/demo.wld", b"demo"),
        ]);
        let mut plan = rig.plan(&data, archive_layout());
        plan.version = version.to_owned();
        let installer = rig.installer(&MemorySource::new(&data));
        async move {
            let id = Uuid::new_v4();
            installer.install(id, &plan, &definition, &NoProgress).await
        }
    };
    let whole = definition(None, "pack/worlds");
    let inside = definition(Some("pack"), "worlds");
    run("1", whole.clone()).await.unwrap();
    let dir = rig.install_dir();

    // The world of a player is where the new version does not look for it.
    std::fs::write(dir.join("pack/worlds/mine.wld"), "mine").unwrap();
    let refused = run("2", inside.clone()).await.unwrap_err();
    assert_eq!(refused.code(), "saves_in_old_folder");
    let message = refused.to_string();
    assert!(
        message.contains("pack/worlds") && message.contains("`worlds`"),
        "{message}"
    );
    assert_eq!(read_file(&dir, "pack/server"), "1");
    assert!(!dir.join("server").exists());
    let record = rig.record().await;
    assert_eq!(record.build_version.as_deref(), Some("1"));
    assert!(!record.definition_json.contains("archive_folder"));

    // An update that keeps the layout goes on.
    run("2", whole).await.unwrap();
    // Somebody took the world along.
    std::fs::create_dir(dir.join("worlds")).unwrap();
    std::fs::rename(
        dir.join("pack/worlds/mine.wld"),
        dir.join("worlds/mine.wld"),
    )
    .unwrap();
    run("3", inside).await.unwrap();
    assert_eq!(read_file(&dir, "server"), "3");
    assert_eq!(read_file(&dir, "worlds/mine.wld"), "mine");
    assert!(!dir.join("pack/server").exists());
}

// ---------------------------------------------------------------------------------------------
// Update, previous files and rollback

#[tokio::test]
async fn an_update_keeps_the_previous_files_and_a_rollback_restores_them() {
    let rig = Rig::new().await;
    let v1 = zip_of(&[("server.jar", b"v1"), ("lib/core.txt", b"core1")]);
    let mut plan = rig.plan(&v1, archive_layout());
    plan.version = "1.0".into();
    install(&rig, &v1, &plan).await.unwrap();
    let dir = rig.install_dir();
    std::fs::create_dir_all(dir.join("world")).unwrap();
    std::fs::write(dir.join("world/level.dat"), "saved game").unwrap();

    let v2 = zip_of(&[("server.jar", b"v2"), ("new.txt", b"added")]);
    let mut plan = rig.plan(&v2, archive_layout());
    plan.version = "2.0".into();
    let done = install(&rig, &v2, &plan).await.unwrap();

    assert!(done.previous_kept);
    assert_eq!(read_file(&dir, "server.jar"), "v2");
    assert_eq!(read_file(&dir, "new.txt"), "added");
    let kept = files_below(&dir.join(".gameweaver/previous/files"));
    assert_eq!(kept, ["lib/core.txt", "server.jar"]);
    assert_eq!(read_file(&dir, "world/level.dat"), "saved game");
    assert!(
        !dir.join("lib").exists(),
        "the new version has no such folder"
    );
    assert_eq!(rig.record().await.build_version.as_deref(), Some("2.0"));

    let installer = rig.installer(&MemorySource::new(b""));
    installer.rollback(rig.server, &NoProgress).await.unwrap();

    assert_eq!(read_file(&dir, "server.jar"), "v1");
    assert_eq!(read_file(&dir, "lib/core.txt"), "core1");
    assert!(!dir.join("new.txt").exists());
    assert!(!dir.join(".gameweaver/previous").exists());
    assert_eq!(read_file(&dir, "world/level.dat"), "saved game");
    assert_eq!(rig.record().await.build_version.as_deref(), Some("1.0"));

    let again = installer
        .rollback(rig.server, &NoProgress)
        .await
        .unwrap_err();
    assert_eq!(again.code(), "no_previous");
}

/// An activity shows only its last message.
#[tokio::test]
async fn the_last_message_says_where_changed_files_are() {
    let rig = Rig::new().await;
    let v1 = zip_of(&[("server.jar", b"v1"), ("a.ini", b"1"), ("b.ini", b"1")]);
    install_version(&rig, "1", &v1).await;
    let dir = rig.install_dir();
    std::fs::write(dir.join("a.ini"), "mine").unwrap();
    std::fs::write(dir.join("b.ini"), "mine").unwrap();

    let v2 = zip_of(&[("server.jar", b"v2"), ("a.ini", b"2")]);
    let mut plan = rig.plan(&v2, archive_layout());
    plan.version = "2".into();
    plan.discovery = Some(DiscoverySpec {
        enabled: true,
        delay_secs: 1,
        stop_after: true,
    });
    let sink = Recording::default();
    let installer = rig.installer(&MemorySource::new(&v2));
    let definition = Definition::empty();
    let install = installer.install(Uuid::new_v4(), &plan, &definition, &sink);
    install.await.unwrap();
    assert_eq!(
        *sink.last.lock().unwrap(),
        "files changed or added on this host are now in .gameweaver/kept/1/a.ini; \
         changed files left as they are: b.ini"
    );
    assert_eq!(read_file(&dir, ".gameweaver/kept/1/a.ini"), "mine");
    assert_eq!(read_file(&dir, "b.ini"), "mine");

    std::fs::write(dir.join("server.jar"), "patched").unwrap();
    installer.rollback(rig.server, &sink).await.unwrap();
    assert_eq!(
        *sink.last.lock().unwrap(),
        "files changed or added on this host are now in .gameweaver/kept/2/server.jar"
    );
    assert_eq!(read_file(&dir, "a.ini"), "mine");
    assert_eq!(read_file(&dir, "server.jar"), "v1");
}

/// The hashes are taken while the files are unpacked, below the folder of the archive.
#[tokio::test]
async fn the_list_has_the_hash_of_every_installed_file() {
    let rig = Rig::new().await;
    let listed = || -> std::collections::BTreeMap<String, String> {
        let text = read_file(&rig.install_dir(), ".gameweaver/installed.json");
        let list: serde_json::Value = serde_json::from_str(&text).unwrap();
        serde_json::from_value(list["files"].clone()).unwrap()
    };

    let zip = zip_of(&[
        ("top/readme", b"left out"),
        ("top/linux/server", b"s"),
        ("top/linux/lib/a", b"a"),
    ]);
    let definition: Definition = serde_json::from_value(serde_json::json!({
        "schema_version": 1,
        "archive_folder": { "windows": "*/linux", "linux": "*/linux" },
    }))
    .unwrap();
    let plan = rig.plan(&zip, archive_layout());
    let installer = rig.installer(&MemorySource::new(&zip));
    let first = installer.install(Uuid::new_v4(), &plan, &definition, &NoProgress);
    first.await.unwrap();
    let expected = [("lib/a", sha256_hex(b"a")), ("server", sha256_hex(b"s"))];
    assert_eq!(listed(), expected.map(|(k, v)| (k.to_owned(), v)).into());

    let layout = Layout::Binary {
        path: "bin/server".into(),
    };
    let plan = rig.plan(b"one file", layout);
    install(&rig, b"one file", &plan).await.unwrap();
    let expected = [("bin/server".to_owned(), sha256_hex(b"one file"))];
    assert_eq!(listed(), expected.into());
}

#[tokio::test]
async fn saves_inside_the_program_folder_survive_two_updates() {
    let rig = Rig::new().await;
    let release = |version: &[u8]| zip_of(&[("factorio/bin/factorio", version)]);
    install_version(&rig, "1.0", &release(b"1.0")).await;
    let dir = rig.install_dir();
    std::fs::create_dir(dir.join("factorio/saves")).unwrap();
    std::fs::write(dir.join("factorio/saves/world.zip"), "world").unwrap();

    for version in ["2.0", "3.0"] {
        install_version(&rig, version, &release(version.as_bytes())).await;
        assert_eq!(read_file(&dir, "factorio/bin/factorio"), version);
        assert_eq!(read_file(&dir, "factorio/saves/world.zip"), "world");
    }
}

#[tokio::test]
async fn a_failed_update_leaves_the_installed_files_untouched() {
    let rig = Rig::new().await;
    let v1 = zip_of(&[("server.jar", b"v1")]);
    let plan = rig.plan(&v1, archive_layout());
    install(&rig, &v1, &plan).await.unwrap();

    let bad = zip_of(&[("server.jar", b"v2"), ("../evil", b"x")]);
    let mut plan = rig.plan(&bad, archive_layout());
    plan.version = "2.0".into();
    install(&rig, &bad, &plan).await.unwrap_err();

    assert_eq!(read_file(&rig.install_dir(), "server.jar"), "v1");
    let record = rig.record().await;
    assert_eq!(record.build_version.as_deref(), Some("1.0"));
    assert_eq!(record.actual_state, "stopped");
}

/// Notes the stored definition at every step, which is what a Woven that dies there leaves.
struct Watch {
    state: StateStore,
    server: String,
    seen: Mutex<Vec<(String, String)>>,
}

impl ProgressSink for Watch {
    fn report<'a>(&'a self, phase: &'a str, _: Option<u8>, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let record = self.state.servers.get(&self.server).await.unwrap().unwrap();
            self.seen
                .lock()
                .unwrap()
                .push((phase.to_owned(), record.definition_json));
        })
    }

    fn is_canceled(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn the_definition_changes_only_with_the_files() {
    let rig = Rig::new().await;
    let with_arg = |arg: &str| {
        Definition::from_json(
            &serde_json::json!({ "schema_version": 1, "launch": [
                { "key": "server", "executable": "server.jar", "interpreter": "java", "args": [arg] }
            ] })
            .to_string(),
        )
        .unwrap()
    };
    let run = async |data: &[u8], definition: &Definition, hash: Option<String>| {
        let watch = Watch {
            state: rig.state.clone(),
            server: rig.server.to_string(),
            seen: Mutex::default(),
        };
        let mut plan = rig.plan(data, archive_layout());
        if let Some(hash) = hash {
            plan.artifact.hash = hash;
        }
        let done = rig
            .installer(&MemorySource::new(data))
            .install(Uuid::new_v4(), &plan, definition, &watch)
            .await;
        (done.is_ok(), watch.seen.into_inner().unwrap())
    };
    let data = zip_of(&[("server.jar", b"v1")]);
    let (old, new) = (with_arg("--old"), with_arg("--new"));
    let text = |definition: &Definition| serde_json::to_string(definition).unwrap();
    let wrong = || Some(sha256_hex(b"other"));

    // A first install that failed leaves nothing to start, also when it is tried again.
    for _ in 0..2 {
        assert!(!run(&data, &old, wrong()).await.0);
        let record = rig.record().await;
        assert_eq!(record.actual_state, "not_installed");
        assert_eq!(record.definition_json, "{}");
    }
    assert!(run(&data, &old, None).await.0);
    assert_eq!(rig.record().await.definition_json, text(&old));

    let (done, seen) = run(&data, &new, wrong()).await;
    assert!(!done);
    assert!(seen.len() > 1, "{seen:?}");
    for (phase, stored) in seen {
        assert_eq!(stored, text(&old), "{phase}");
    }
    let record = rig.record().await;
    assert_eq!(record.definition_json, text(&old));
    assert_eq!(record.actual_state, "stopped");

    assert!(run(&data, &new, None).await.0);
    assert_eq!(rig.record().await.definition_json, text(&new));
}

#[tokio::test]
async fn a_running_server_is_stopped_through_the_runtime_or_the_install_is_refused() {
    let rig = Rig::new().await;
    let data = zip_of(&[("server.jar", b"v1")]);
    let plan = rig.plan(&data, archive_layout());
    install(&rig, &data, &plan).await.unwrap();
    rig.runtime.already_running(rig.server);

    let refused = install(&rig, &data, &plan).await.unwrap_err();
    assert_eq!(refused.code(), "server_running");
    assert!(rig.runtime.state(rig.server).is_alive());

    let mut plan = plan;
    plan.stop_first = true;
    // It could not start again without a person.
    rig.runtime.first_file_missing(rig.server);
    let refused = install(&rig, &data, &plan).await.unwrap_err();
    assert_eq!(refused.code(), "first_start_needed");
    assert!(rig.runtime.state(rig.server).is_alive());
    rig.runtime.first_file_there(rig.server);
    install(&rig, &data, &plan).await.unwrap();
    assert!(rig.runtime.calls().contains(&Call::Stop(rig.server)));
    assert!(!rig.runtime.state(rig.server).is_alive());
}

// ---------------------------------------------------------------------------------------------
// Acceptance and Java

#[tokio::test]
async fn an_install_without_a_recorded_acceptance_is_refused_before_any_work() {
    let rig = Rig::new().await;
    let data = b"jar";
    let mut plan = rig.plan(
        data,
        Layout::Binary {
            path: "server.jar".into(),
        },
    );
    plan.requires_acceptance = true;
    let source = MemorySource::new(data);
    let installer = rig.installer(&source);

    let error = installer
        .install(Uuid::new_v4(), &plan, &Definition::empty(), &NoProgress)
        .await
        .unwrap_err();

    assert_eq!(error.code(), "acceptance_required");
    assert!(source.opens().is_empty(), "nothing was downloaded");
    assert!(!rig.env.root.exists(), "no directory was prepared");

    plan.acceptance = Some(Acceptance {
        by: "admin".into(),
        at: "2026-12-19T10:00:00Z".into(),
    });
    installer
        .install(Uuid::new_v4(), &plan, &Definition::empty(), &NoProgress)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_dotnet_game_needs_the_configured_dotnet() {
    let step = |os: &str| {
        serde_json::from_value::<Definition>(serde_json::json!({
            "schema_version": 1,
            "launch": [{ "key": "s", "os": os, "executable": "a.dll", "interpreter": "dotnet" }],
        }))
        .unwrap()
    };
    let (own, other) = if cfg!(windows) {
        ("windows", "linux")
    } else {
        ("linux", "windows")
    };
    let rig = Rig::new().await;
    let plan = rig.plan(
        b"dll",
        Layout::Binary {
            path: "a.dll".into(),
        },
    );
    let source = MemorySource::new(b"dll");
    let installer = rig.installer(&source);
    let run = |os| {
        let definition = step(os);
        let (installer, plan) = (&installer, &plan);
        async move {
            let id = Uuid::new_v4();
            installer.install(id, plan, &definition, &NoProgress).await
        }
    };
    assert_eq!(run(own).await.unwrap_err().code(), "dotnet_missing");
    assert!(source.opens().is_empty(), "nothing was downloaded");
    run(other).await.unwrap();
    std::fs::write(rig.dir.path().join("dotnet"), "").unwrap();
    run(own).await.unwrap();
}

fn java_definition(min: u16) -> Definition {
    let mut definition = Definition::empty();
    definition.requires = Some(gw_gamedef::Requirements {
        java_min_major: Some(min),
        ..gw_gamedef::Requirements::default()
    });
    definition
}

#[tokio::test]
async fn the_java_requirement_is_checked_against_the_configured_interpreter() {
    let rig = Rig::new().await;
    let data = b"jar";
    let plan = rig.plan(
        data,
        Layout::Binary {
            path: "server.jar".into(),
        },
    );
    let java_file = rig.dir.path().join("java");
    std::fs::write(&java_file, "").unwrap();
    let definition = java_definition(25);

    let run = |java: Option<PathBuf>, probe: Result<u16, String>| {
        let installer = rig
            .installer_with_java(&MemorySource::new(data), java)
            .with_java_probe(Arc::new(FixedJava(probe)));
        let (plan, definition) = (plan.clone(), definition.clone());
        async move {
            installer
                .install(Uuid::new_v4(), &plan, &definition, &NoProgress)
                .await
        }
    };

    let missing = run(None, Ok(25)).await.unwrap_err();
    assert_eq!(missing.code(), "java_missing");
    assert!(missing.to_string().contains("25"), "{missing}");

    let absent = run(Some(rig.dir.path().join("no-such-java")), Ok(25))
        .await
        .unwrap_err();
    assert_eq!(absent.code(), "java_missing");

    let old = run(Some(java_file.clone()), Ok(21)).await.unwrap_err();
    assert_eq!(old.code(), "java_too_old");
    assert!(
        old.to_string().contains("21") && old.to_string().contains("25"),
        "{old}"
    );

    let unreadable = run(Some(java_file.clone()), Err("no banner".into()))
        .await
        .unwrap_err();
    assert_eq!(unreadable.code(), "java_unreadable");

    assert!(!rig.env.root.exists(), "every refusal came before any work");
    run(Some(java_file), Ok(25)).await.unwrap();
}

// ---------------------------------------------------------------------------------------------
// First-run discovery

/// A runtime whose server never becomes ready; starting it writes the game's default files.
#[derive(Debug)]
struct SlowStart {
    inner: FakeRuntime,
    writes: Vec<(PathBuf, &'static str)>,
    starting: Mutex<bool>,
}

impl Runtime for SlowStart {
    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>> {
        self.inner.attach_all()
    }

    fn start<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        for (path, text) in &self.writes {
            std::fs::write(path, text).unwrap();
        }
        *self.starting.lock().unwrap() = true;
        self.inner.start(server)
    }

    fn stop<'a>(
        &'a self,
        server: &'a ServerRecord,
        graceful_timeout: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        *self.starting.lock().unwrap() = false;
        self.inner.stop(server, graceful_timeout)
    }

    fn kill<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.inner.kill(server)
    }

    fn status<'a>(
        &'a self,
        _server: &'a ServerRecord,
    ) -> BoxFuture<'a, Result<ActualState, RuntimeError>> {
        let state = if *self.starting.lock().unwrap() {
            ActualState::Starting
        } else {
            ActualState::Stopped
        };
        Box::pin(std::future::ready(Ok(state)))
    }

    fn orphans(&self) -> BoxFuture<'_, Result<Vec<Orphan>, RuntimeError>> {
        self.inner.orphans()
    }
}

fn record_for(dir: &Path, id: Uuid) -> ServerRecord {
    ServerRecord {
        server_id: id.to_string(),
        game_id: "demo".into(),
        install_dir: dir.to_string_lossy().into_owned(),
        desired_state: "stopped".into(),
        actual_state: "installing".into(),
        build_version: None,
        definition_json: serde_json::to_string(&Definition::empty()).unwrap(),
        config_hash: String::new(),
        updated_at: 0,
    }
}

#[tokio::test(start_paused = true)]
async fn the_discovery_delay_honors_the_profile_value() {
    for delay in [7u32, 30] {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let runtime = SlowStart {
            inner: FakeRuntime::new(),
            writes: vec![
                (dir.path().join("eula.txt"), "eula=false"),
                (dir.path().join("server.properties"), "motd=hi"),
            ],
            starting: Mutex::new(false),
        };
        std::fs::write(dir.path().join("server.jar"), "jar").unwrap();
        let record = record_for(dir.path(), id);
        let spec = DiscoverySpec {
            enabled: true,
            delay_secs: delay,
            stop_after: true,
        };
        let install = Confined::open_root(dir.path()).unwrap();

        let started = tokio::time::Instant::now();
        let found = Discovery::new(&runtime, &record, &spec)
            .run(&install, &NoProgress)
            .await
            .unwrap();
        let waited = started.elapsed();

        assert!(
            waited >= Duration::from_secs(u64::from(delay))
                && waited < Duration::from_secs(u64::from(delay) + 1),
            "delay {delay}: waited {waited:?}"
        );
        assert_eq!(found, vec!["eula.txt", "server.properties"]);
        assert_eq!(
            runtime.inner.calls(),
            vec![Call::Start(id), Call::Stop(id)],
            "launched and stopped through the runtime"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_ready_ends_the_discovery_wait_early() {
    let dir = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let runtime = FakeRuntime::new();
    let record = record_for(dir.path(), id);
    let spec = DiscoverySpec {
        enabled: true,
        delay_secs: 120,
        stop_after: true,
    };
    let install = Confined::open_root(dir.path()).unwrap();

    let started = tokio::time::Instant::now();
    Discovery::new(&runtime, &record, &spec)
        .run(&install, &NoProgress)
        .await
        .unwrap();

    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(runtime.calls(), vec![Call::Start(id), Call::Stop(id)]);
}

#[tokio::test(start_paused = true)]
async fn discovery_can_leave_the_server_running() {
    let dir = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let runtime = FakeRuntime::new();
    let record = record_for(dir.path(), id);
    let spec = DiscoverySpec {
        enabled: true,
        delay_secs: 20,
        stop_after: false,
    };
    let install = Confined::open_root(dir.path()).unwrap();

    Discovery::new(&runtime, &record, &spec)
        .run(&install, &NoProgress)
        .await
        .unwrap();

    assert_eq!(runtime.calls(), vec![Call::Start(id)]);
}

#[tokio::test]
async fn the_install_reports_the_files_discovery_found() {
    let rig = Rig::new().await;
    let data = zip_of(&[("server.jar", b"jar")]);
    let mut plan = rig.plan(&data, archive_layout());
    plan.discovery = Some(DiscoverySpec {
        enabled: true,
        delay_secs: 20,
        stop_after: true,
    });
    let installer = ManualInstaller::new(
        Arc::new(SlowStartAt {
            inner: FakeRuntime::new(),
            file: rig.install_dir().join("eula.txt"),
        }),
        rig.state.clone(),
        Arc::clone(&rig.env) as Arc<dyn InstallEnv>,
        Arc::new(Sources(MemorySource::new(&data))),
        InstallerConfig {
            staging_root: rig.staging_dir(),
            java: None,
            dotnet: None,
        },
    );
    let sink = Recording::default();

    let done = tokio::time::timeout(
        Duration::from_secs(60),
        installer.install(Uuid::new_v4(), &plan, &Definition::empty(), &sink),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(done.discovered_files, vec!["eula.txt"]);
    let phases = sink.phases.lock().unwrap().clone();
    assert!(phases.contains(&"downloading".to_owned()));
    assert!(phases.contains(&"verifying".to_owned()));
    assert!(phases.contains(&"discovery".to_owned()));
}

/// Becomes ready on start and writes one file.
#[derive(Debug)]
struct SlowStartAt {
    inner: FakeRuntime,
    file: PathBuf,
}

impl Runtime for SlowStartAt {
    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>> {
        self.inner.attach_all()
    }

    fn start<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        std::fs::write(&self.file, "eula=false").unwrap();
        self.inner.start(server)
    }

    fn stop<'a>(
        &'a self,
        server: &'a ServerRecord,
        graceful_timeout: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.inner.stop(server, graceful_timeout)
    }

    fn kill<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        self.inner.kill(server)
    }

    fn status<'a>(
        &'a self,
        server: &'a ServerRecord,
    ) -> BoxFuture<'a, Result<ActualState, RuntimeError>> {
        self.inner.status(server)
    }

    fn orphans(&self) -> BoxFuture<'_, Result<Vec<Orphan>, RuntimeError>> {
        self.inner.orphans()
    }
}

// ---------------------------------------------------------------------------------------------
// HTTP sources against a local stub

/// A tiny HTTP/1.1 server: `reply` gets the request head and the connection number and
/// returns the raw bytes to send, then the connection closes.
struct Stub {
    port: u16,
    connections: Arc<AtomicUsize>,
}

impl Stub {
    async fn start(reply: impl Fn(&str, usize) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let (count, reply) = (Arc::clone(&connections), Arc::new(reply));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let number = count.fetch_add(1, Ordering::SeqCst);
                let reply = Arc::clone(&reply);
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 8192];
                    let mut read = 0;
                    while !buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf[read..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => read += n,
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..read]).to_string();
                    let _ = stream.write_all(&reply(&head, number)).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { port, connections }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

fn http(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (name, value) in headers {
        for part in [*name, ": ", value.as_str(), "\r\n"] {
            out.push_str(part);
        }
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn range_start(head: &str) -> Option<u64> {
    head.lines().find_map(|line| {
        let value = line
            .strip_prefix("range: ")
            .or_else(|| line.strip_prefix("Range: "))?;
        value
            .strip_prefix("bytes=")?
            .trim_end_matches('-')
            .parse()
            .ok()
    })
}

#[tokio::test]
async fn the_server_source_resumes_with_a_range_request() {
    let data: Vec<u8> = (0..100u8).collect();
    let body = data.clone();
    let stub = Stub::start(move |head, _| match range_start(head) {
        None => http(
            "200 OK",
            &[("Content-Length", body.len().to_string())],
            &body[..40],
        ),
        Some(start) => {
            let start = usize::try_from(start).unwrap();
            http(
                "206 Partial Content",
                &[
                    ("Content-Length", (body.len() - start).to_string()),
                    (
                        "Content-Range",
                        format!("bytes {start}-{}/{}", body.len() - 1, body.len()),
                    ),
                ],
                &body[start..],
            )
        }
    })
    .await;
    let staging_dir = tempfile::tempdir().unwrap();
    let staging = Confined::open_root(staging_dir.path()).unwrap();
    let source = ServerSource::plain(stub.url("/woven/v1/files/x"));

    let size = Downloader::new()
        .retry_delay(Duration::ZERO)
        .fetch(&source, &staging, "artifact", 1024, &NoProgress)
        .await
        .unwrap();

    assert_eq!(size, 100);
    assert_eq!(
        std::fs::read(staging_dir.path().join("artifact")).unwrap(),
        data
    );
    assert_eq!(stub.connections(), 2);
}

#[tokio::test]
async fn a_source_that_ignores_the_range_restarts_the_file() {
    let data: Vec<u8> = (0..100u8).collect();
    let body = data.clone();
    let stub = Stub::start(move |_, number| {
        let cut = if number == 0 { 30 } else { body.len() };
        http(
            "200 OK",
            &[("Content-Length", body.len().to_string())],
            &body[..cut],
        )
    })
    .await;
    let staging_dir = tempfile::tempdir().unwrap();
    let staging = Confined::open_root(staging_dir.path()).unwrap();
    let source = ServerSource::plain(stub.url("/f"));

    Downloader::new()
        .retry_delay(Duration::ZERO)
        .fetch(&source, &staging, "artifact", 1024, &NoProgress)
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(staging_dir.path().join("artifact")).unwrap(),
        data
    );
}

struct MapLookup(HashMap<String, Vec<IpAddr>>);

impl Lookup for MapLookup {
    fn lookup(&self, host: &str) -> LookupFuture {
        let answer = self.0.get(host).cloned().unwrap_or_default();
        Box::pin(async move { Ok(answer) })
    }
}

fn vendor_client(
    allow_ssrf: &[&str],
    hosts: &[&str],
    lookup: HashMap<String, Vec<IpAddr>>,
) -> gw_common::net::NetClient {
    let (list, ignored) = HostAllowlist::parse(allow_ssrf);
    assert!(ignored.is_empty(), "{ignored:?}");
    NetClientBuilder::new(SharedAllowlist::new(list))
        .caller_hosts(CallerHosts::new(hosts))
        .lookup(Arc::new(MapLookup(lookup)))
        .build()
        .unwrap()
}

async fn vendor_fetch(source: &VendorSource, staging: &Confined) -> Result<u64, InstallError> {
    Downloader::new()
        .retry_delay(Duration::ZERO)
        .fetch(source, staging, "artifact", 1024, &NoProgress)
        .await
}

#[tokio::test]
async fn a_vendor_download_through_the_guarded_client_works() {
    let stub =
        Stub::start(|_, _| http("200 OK", &[("Content-Length", "5".into())], b"hello")).await;
    let hosts = vec!["127.0.0.1".to_owned()];
    let client = vendor_client(&["127.0.0.1"], &["127.0.0.1"], HashMap::new());
    let source = VendorSource::plain_http(client, &stub.url("/a"), &hosts).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let staging = Confined::open_root(dir.path()).unwrap();

    assert_eq!(vendor_fetch(&source, &staging).await.unwrap(), 5);
}

#[tokio::test]
async fn a_vendor_redirect_to_a_host_outside_the_allowlist_fails_before_any_byte_is_written() {
    let stub = Stub::start(|_, _| {
        http(
            "302 Found",
            &[
                ("Location", "http://other.example.test/payload".into()),
                ("Content-Length", "0".into()),
            ],
            b"",
        )
    })
    .await;
    let hosts = vec!["127.0.0.1".to_owned()];
    let client = vendor_client(&["127.0.0.1"], &["127.0.0.1"], HashMap::new());
    let source = VendorSource::plain_http(client, &stub.url("/a"), &hosts).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let staging = Confined::open_root(dir.path()).unwrap();

    let error = vendor_fetch(&source, &staging).await.unwrap_err();

    assert_eq!(error.code(), "download_not_allowed", "{error}");
    assert_eq!(stub.connections(), 1, "the redirect was not followed");
    assert_eq!(files_below(dir.path()), Vec::<String>::new());
}

#[tokio::test]
async fn a_vendor_redirect_to_a_private_address_fails_before_any_byte_is_written() {
    // The redirect target is on the allowed host list but resolves to a private address.
    let stub = Stub::start(|_, _| {
        http(
            "302 Found",
            &[
                ("Location", "http://cdn.example.test:9/payload".into()),
                ("Content-Length", "0".into()),
            ],
            b"",
        )
    })
    .await;
    let hosts = vec!["127.0.0.1".to_owned(), "cdn.example.test".to_owned()];
    let lookup = HashMap::from([(
        "cdn.example.test".to_owned(),
        vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))],
    )]);
    let client = vendor_client(&["127.0.0.1"], &["127.0.0.1", "cdn.example.test"], lookup);
    let source = VendorSource::plain_http(client, &stub.url("/a"), &hosts).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let staging = Confined::open_root(dir.path()).unwrap();

    let error = vendor_fetch(&source, &staging).await.unwrap_err();

    assert_eq!(error.code(), "download_not_allowed", "{error}");
    assert_eq!(files_below(dir.path()), Vec::<String>::new());

    // The same for a redirect that names a private address directly.
    let stub = Stub::start(|_, _| {
        http(
            "302 Found",
            &[
                ("Location", "http://169.254.169.254/latest".into()),
                ("Content-Length", "0".into()),
            ],
            b"",
        )
    })
    .await;
    let hosts = vec!["127.0.0.1".to_owned(), "169.254.169.254".to_owned()];
    let client = vendor_client(
        &["127.0.0.1"],
        &["127.0.0.1", "169.254.169.254"],
        HashMap::new(),
    );
    let source = VendorSource::plain_http(client, &stub.url("/a"), &hosts).unwrap();
    let error = vendor_fetch(&source, &staging).await.unwrap_err();
    assert_eq!(error.code(), "download_not_allowed", "{error}");
    assert_eq!(files_below(dir.path()), Vec::<String>::new());
}

#[tokio::test]
async fn a_vendor_url_must_be_https_and_on_the_allowed_hosts() {
    let client = vendor_client(&[], &["downloads.example.test"], HashMap::new());
    let hosts = vec!["downloads.example.test".to_owned()];

    for url in [
        "http://downloads.example.test/a.jar",
        "ftp://downloads.example.test/a.jar",
        "https://evil.example.test/a.jar",
        "https://downloads.example.test.evil.test/a.jar",
        "not a url",
    ] {
        let error = VendorSource::new(client.clone(), url, &hosts).unwrap_err();
        assert_eq!(error.code(), "download_not_allowed", "{url}");
    }
    VendorSource::new(client, "https://downloads.example.test/a.jar", &hosts).unwrap();
}
