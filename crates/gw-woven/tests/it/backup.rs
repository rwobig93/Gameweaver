//! Backup archives on a host: untrusted reads of the server directory (hard links skipped and
//! reported), hash, restore into a fresh server, refusal of a corrupted archive before any
//! file changes, quiesce order, chunked reads, and the `backup-task` child process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_common::paths::Confined;
use gw_protocol::backup::{Quiesce, QuiesceVia};
use gw_woven::backup::{
    BackupLayout, BackupWorker, ChildTask, CreateRequest, ExtractRequest, OwnerId, codes, create,
    restore,
};
use gw_woven::console::{StdinError, StdinLink};
use gw_woven::exec::handlers::backup::{QuiesceLinks, QuiesceTarget, run_quiesced};
use uuid::Uuid;

struct Rig {
    _dir: tempfile::TempDir,
    root: PathBuf,
    layout: BackupLayout,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let layout = BackupLayout {
            backups_root: root.join("backups"),
            staging_root: root.join("state").join("staging"),
        };
        fs::create_dir_all(root.join("servers")).unwrap();
        Self {
            _dir: dir,
            root,
            layout,
        }
    }

    fn server(&self, name: &str) -> PathBuf {
        let dir = self.root.join("servers").join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request(&self, server_id: Uuid, backup_id: Uuid, dir: &Path) -> CreateRequest {
        CreateRequest {
            layout: self.layout.clone(),
            server_id,
            backup_id,
            server_dir: dir.to_path_buf(),
            include: vec![
                "world".to_owned(),
                "server.properties".to_owned(),
                "missing.txt".to_owned(),
            ],
            exclude: vec!["session.lock".to_owned()],
            owners: OwnerId::for_host(None),
        }
    }

    fn archive(&self, server_id: Uuid, backup_id: Uuid) -> PathBuf {
        self.layout
            .backups_root
            .join(server_id.to_string())
            .join(format!("{backup_id}.tar.zst"))
    }
}

fn write(path: &Path, content: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A server directory with a world, a config file, an excluded lock file and a file hard
/// linked to one outside the included paths.
fn source_server(rig: &Rig) -> PathBuf {
    let dir = rig.server("source");
    write(&dir.join("world/level.dat"), b"level");
    write(&dir.join("world/region/r.0.0.mca"), &vec![7_u8; 300_000]);
    write(&dir.join("world/session.lock"), b"lock");
    write(&dir.join("server.properties"), b"motd=backed up\n");
    write(&dir.join("secret.txt"), b"not for the game");
    fs::hard_link(dir.join("secret.txt"), dir.join("world/linked.dat")).unwrap();
    dir
}

fn extract_request(
    rig: &Rig,
    source: Uuid,
    backup: Uuid,
    sha256: &str,
    dir: &Path,
) -> ExtractRequest {
    ExtractRequest {
        layout: rig.layout.clone(),
        source_server_id: source,
        backup_id: backup,
        sha256: sha256.to_owned(),
        server_dir: dir.to_path_buf(),
    }
}

/// Files that Windows deduplicated are named as such, also when a full list of other skipped
/// entries came first.
#[cfg(windows)]
#[test]
fn a_backup_always_reports_a_deduplicated_file() {
    use gw_protocol::backup::{MAX_BACKUP_SKIPPED, SKIPPED_DEDUPLICATED};
    const REPARSE_TAG_DEDUP: u32 = 0x8000_0013;
    let rig = Rig::new();
    let dir = rig.server("source");
    for file in ["world/level.dat", "world/old.dat", "server.properties"] {
        write(&dir.join(file), b"content");
    }
    for file in ["world/old.dat", "server.properties"] {
        gw_common::fs_meta::set_reparse_tag(&dir.join(file), REPARSE_TAG_DEDUP).unwrap();
    }
    let report = |request: &CreateRequest| {
        let report = create::create(request).unwrap();
        let found: Vec<String> = report
            .skipped
            .iter()
            .filter(|s| s.reason == SKIPPED_DEDUPLICATED)
            .map(|s| s.path.clone())
            .collect();
        (report, found)
    };
    let mut request = rig.request(Uuid::new_v4(), Uuid::new_v4(), &dir);
    let (first, found) = report(&request);
    assert_eq!(found, ["world/old.dat", "server.properties"]);
    assert_eq!((first.files, first.skipped_total), (1, 3));

    request.include = (0..MAX_BACKUP_SKIPPED)
        .map(|n| format!("missing-{n}"))
        .chain(["world".to_owned(), "server.properties".to_owned()])
        .collect();
    let (full, found) = report(&request);
    assert_eq!(found, ["world/old.dat"]);
    assert_eq!(full.skipped.len(), MAX_BACKUP_SKIPPED);
    assert_eq!(full.skipped_total, MAX_BACKUP_SKIPPED as u64 + 2);
}

#[test]
fn archive_skips_hard_links_and_restores_into_a_fresh_server() {
    let rig = Rig::new();
    let source_dir = source_server(&rig);
    let (source, backup) = (Uuid::new_v4(), Uuid::new_v4());
    let report = create::create(&rig.request(source, backup, &source_dir)).unwrap();

    let archive = rig.archive(source, backup);
    let bytes = fs::read(&archive).unwrap();
    assert_eq!(report.size_bytes, bytes.len() as u64);
    let digest = digest_reader(&bytes[..], HashAlgorithm::Sha256).unwrap();
    assert_eq!(report.sha256, digest.to_hex());
    assert_eq!(
        report.files, 3,
        "level.dat, the region file and server.properties"
    );
    let reason = |path: &str| {
        report
            .skipped
            .iter()
            .find(|s| s.path == path)
            .map(|s| s.reason.clone())
    };
    assert_eq!(reason("world/linked.dat").as_deref(), Some("hard_linked"));
    assert_eq!(reason("missing.txt").as_deref(), Some("missing"));
    assert_eq!(
        reason("world/session.lock"),
        None,
        "excluded entries are not reported"
    );
    assert_eq!(report.skipped_total, 2);
    assert!(
        !rig.layout
            .backups_root
            .join(source.to_string())
            .join(format!("{backup}.tar.zst.partial"))
            .exists()
    );

    let target_dir = rig.server("fresh");
    write(&target_dir.join("server.properties"), b"motd=old\n");
    write(&target_dir.join("world/old.dat"), b"old world");
    write(&target_dir.join("keep.txt"), b"not included");
    let unpacked = restore::extract(&extract_request(
        &rig,
        source,
        backup,
        &report.sha256,
        &target_dir,
    ))
    .unwrap();
    assert_eq!(unpacked.files, 3);
    let server = Confined::open_root(&target_dir).unwrap();
    restore::swap(
        &server,
        &unpacked.staging,
        backup,
        &[
            "world".to_owned(),
            "server.properties".to_owned(),
            "missing.txt".to_owned(),
        ],
    )
    .unwrap();

    assert_eq!(
        fs::read(target_dir.join("world/level.dat")).unwrap(),
        b"level"
    );
    assert_eq!(
        fs::read(target_dir.join("world/region/r.0.0.mca")).unwrap(),
        vec![7_u8; 300_000]
    );
    assert_eq!(
        fs::read(target_dir.join("server.properties")).unwrap(),
        b"motd=backed up\n"
    );
    assert_eq!(
        fs::read(target_dir.join("keep.txt")).unwrap(),
        b"not included"
    );
    assert!(!target_dir.join("world/old.dat").exists());
    assert!(!target_dir.join("world/linked.dat").exists());
    assert!(!target_dir.join("world/session.lock").exists());
    let leftovers: Vec<_> = fs::read_dir(target_dir.join(".gameweaver")).map_or_else(
        |_| Vec::new(),
        |d| d.flatten().map(|e| e.file_name()).collect(),
    );
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// Sets the change time of `path` to `secs` and half a second after the epoch.
fn set_time(path: &Path, secs: u64) {
    let time = SystemTime::UNIX_EPOCH + Duration::from_millis(secs * 1000 + 500);
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn time(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

#[test]
fn a_restore_brings_back_which_save_is_the_newest() {
    let rig = Rig::new();
    let source_dir = rig.server("source");
    // The order of the names is not the order of the times.
    let saves = [("a.zip", 3000), ("b.zip", 1000), ("c.zip", 2000)];
    for (name, secs) in saves {
        let path = source_dir.join("world").join(name);
        write(&path, name.as_bytes());
        set_time(&path, 1_600_000_000 + secs);
    }
    write(&source_dir.join("world/future.zip"), b"future");
    set_time(&source_dir.join("world/future.zip"), 32_503_680_000);
    let (source, backup) = (Uuid::new_v4(), Uuid::new_v4());
    let mut request = rig.request(source, backup, &source_dir);
    request.include = vec!["world".to_owned()];
    let report = create::create(&request).unwrap();

    let target_dir = rig.server("fresh");
    write(&target_dir.join("world/a.zip"), b"now");
    let extract = extract_request(&rig, source, backup, &report.sha256, &target_dir);
    let unpacked = restore::extract(&extract).unwrap();
    let server = Confined::open_root(&target_dir).unwrap();
    restore::swap(&server, &unpacked.staging, backup, &request.include).unwrap();

    for (name, secs) in saves {
        let stored = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000 + secs);
        assert_eq!(time(&target_dir.join("world").join(name)), stored, "{name}");
    }
    let now = SystemTime::now() + Duration::from_secs(2);
    assert!(time(&target_dir.join("world/future.zip")) < now);
}

#[test]
fn a_path_the_archive_does_not_hold_stays_as_it_is() {
    let rig = Rig::new();
    let source_dir = source_server(&rig);
    let (source, backup) = (Uuid::new_v4(), Uuid::new_v4());
    let mut request = rig.request(source, backup, &source_dir);
    // Nothing is at one path; the other is left out on purpose.
    request.include = ["world", "new-world", "server.properties"]
        .map(str::to_owned)
        .into();
    request.exclude = vec!["server.properties".to_owned()];
    let report = create::create(&request).unwrap();

    let target_dir = rig.server("live");
    write(&target_dir.join("world/level.dat"), b"old");
    write(&target_dir.join("new-world/level.dat"), b"live");
    write(&target_dir.join("server.properties"), b"motd=live\n");
    let unpacked = restore::extract(&extract_request(
        &rig,
        source,
        backup,
        &report.sha256,
        &target_dir,
    ))
    .unwrap();
    let server = Confined::open_root(&target_dir).unwrap();
    restore::swap(&server, &unpacked.staging, backup, &request.include).unwrap();
    let read = |path: &str| fs::read(target_dir.join(path)).unwrap();
    assert_eq!(read("world/level.dat"), b"level");
    assert_eq!(read("new-world/level.dat"), b"live");
    assert_eq!(read("server.properties"), b"motd=live\n");
}

#[test]
fn a_corrupted_archive_fails_before_touching_files() {
    let rig = Rig::new();
    let source_dir = source_server(&rig);
    let (source, backup) = (Uuid::new_v4(), Uuid::new_v4());
    let report = create::create(&rig.request(source, backup, &source_dir)).unwrap();
    let archive = rig.archive(source, backup);
    let mut bytes = fs::read(&archive).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    fs::write(&archive, &bytes).unwrap();

    let target_dir = rig.server("target");
    write(&target_dir.join("world/level.dat"), b"current");
    let error = restore::extract(&extract_request(
        &rig,
        source,
        backup,
        &report.sha256,
        &target_dir,
    ))
    .unwrap_err();
    assert_eq!(error.code, codes::BACKUP_CORRUPT);
    assert_eq!(
        fs::read(target_dir.join("world/level.dat")).unwrap(),
        b"current"
    );
    assert!(!target_dir.join(".gameweaver").exists());

    let missing = restore::extract(&extract_request(
        &rig,
        source,
        Uuid::new_v4(),
        &report.sha256,
        &target_dir,
    ))
    .unwrap_err();
    assert_eq!(missing.code, codes::BACKUP_NOT_FOUND);
}

#[test]
fn chunks_cover_the_archive_and_delete_is_idempotent() {
    let rig = Rig::new();
    let source_dir = source_server(&rig);
    let (source, backup) = (Uuid::new_v4(), Uuid::new_v4());
    let report = create::create(&rig.request(source, backup, &source_dir)).unwrap();
    let mut whole = Vec::new();
    let mut offset = 0;
    loop {
        let (chunk, eof) = rig.layout.read_chunk(source, backup, offset, 1000).unwrap();
        offset += chunk.len() as u64;
        whole.extend(chunk);
        if eof {
            break;
        }
    }
    assert_eq!(whole.len() as u64, report.size_bytes);
    assert_eq!(whole, fs::read(rig.archive(source, backup)).unwrap());
    assert!(rig.layout.delete(source, backup).unwrap());
    assert!(!rig.layout.delete(source, backup).unwrap());
    assert_eq!(
        rig.layout
            .read_chunk(source, backup, 0, 10)
            .unwrap_err()
            .code,
        codes::BACKUP_NOT_FOUND
    );
}

/// Records console lines, and the archive step, in one log.
#[derive(Debug, Default)]
struct Recorder(Mutex<Vec<String>>);

impl StdinLink for Recorder {
    fn send_stdin<'a>(
        &'a self,
        _server_id: Uuid,
        line: &'a str,
    ) -> BoxFuture<'a, Result<(), StdinError>> {
        self.0.lock().unwrap().push(line.to_owned());
        Box::pin(async { Ok(()) })
    }
}

fn target(channel: Uuid) -> QuiesceTarget {
    QuiesceTarget {
        step: "game".to_owned(),
        channel,
    }
}

/// Records which console got which line.
#[derive(Debug, Default)]
struct Consoles(Mutex<Vec<(Uuid, String)>>);

impl StdinLink for Consoles {
    fn send_stdin<'a>(
        &'a self,
        channel: Uuid,
        line: &'a str,
    ) -> BoxFuture<'a, Result<(), StdinError>> {
        self.0.lock().unwrap().push((channel, line.to_owned()));
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn every_named_step_gets_the_quiesce_commands() {
    let consoles = Consoles::default();
    let (surface, caves) = (Uuid::new_v4(), Uuid::new_v4());
    let quiesce = Quiesce {
        before: vec!["save".to_owned()],
        after: vec!["resume".to_owned()],
        ..Quiesce::default()
    };
    let result = run_quiesced(
        QuiesceLinks {
            stdin: Some(&consoles),
            rcon: None,
        },
        &[target(surface), target(caves)],
        Some(&quiesce),
        std::future::pending(),
        async { Ok(()) },
    )
    .await;
    assert!(result.is_ok());
    let sent = consoles.0.lock().unwrap().clone();
    let expected = [
        (surface, "save"),
        (caves, "save"),
        (surface, "resume"),
        (caves, "resume"),
    ];
    assert_eq!(sent, expected.map(|(id, line)| (id, line.to_owned())));
}

#[tokio::test]
async fn quiesce_commands_are_sent_in_order() {
    let recorder = Arc::new(Recorder::default());
    let quiesce = Quiesce {
        before: vec!["save-off".to_owned(), "save-all flush".to_owned()],
        after: vec!["save-on".to_owned()],
        wait_secs: 0,
        via: QuiesceVia::Console,
        steps: Vec::new(),
    };
    let log = Arc::clone(&recorder);
    let result = run_quiesced(
        QuiesceLinks {
            stdin: Some(recorder.as_ref() as &dyn StdinLink),
            rcon: None,
        },
        &[target(Uuid::new_v4())],
        Some(&quiesce),
        std::future::pending(),
        async move {
            log.0.lock().unwrap().push("ARCHIVE".to_owned());
            Ok(())
        },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(
        *recorder.0.lock().unwrap(),
        ["save-off", "save-all flush", "ARCHIVE", "save-on"]
    );

    let failing = Arc::new(Recorder::default());
    let result: Result<((), _), _> = run_quiesced(
        QuiesceLinks {
            stdin: Some(failing.as_ref() as &dyn StdinLink),
            rcon: None,
        },
        &[target(Uuid::new_v4())],
        Some(&quiesce),
        std::future::pending(),
        async {
            Err(gw_woven::exec::CommandError::new(
                "backup_failed",
                "disk full",
            ))
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        *failing.0.lock().unwrap(),
        ["save-off", "save-all flush", "save-on"],
        "the game's saves are resumed after a failed archive"
    );
}

#[derive(Debug, Default)]
struct RconRecorder(Mutex<Vec<String>>);

impl gw_woven::runtime::native::RconStop for RconRecorder {
    fn send<'a>(&'a self, _server_id: Uuid, command: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.0.lock().unwrap().push(command.to_owned());
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn quiesce_commands_go_over_rcon_when_the_plan_asks_for_it() {
    let console = Arc::new(Recorder::default());
    let rcon = Arc::new(RconRecorder::default());
    let quiesce = Quiesce {
        before: vec!["save-off".to_owned(), "save-all".to_owned()],
        after: vec!["save-on".to_owned()],
        wait_secs: 0,
        via: QuiesceVia::Rcon,
        steps: Vec::new(),
    };
    let log = Arc::clone(&rcon);
    let result = run_quiesced(
        QuiesceLinks {
            stdin: Some(console.as_ref() as &dyn StdinLink),
            rcon: Some(rcon.as_ref() as &dyn gw_woven::runtime::native::RconStop),
        },
        &[target(Uuid::new_v4())],
        Some(&quiesce),
        std::future::pending(),
        async move {
            log.0.lock().unwrap().push("ARCHIVE".to_owned());
            Ok(())
        },
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(
        *rcon.0.lock().unwrap(),
        ["save-off", "save-all", "ARCHIVE", "save-on"]
    );
    assert!(
        console.0.lock().unwrap().is_empty(),
        "nothing goes to the console"
    );

    // Without an RCON link nothing is sent and the saves were never paused.
    let unpaused = Arc::new(RconRecorder::default());
    let ran = Arc::new(Mutex::new(false));
    let flag = Arc::clone(&ran);
    let result = run_quiesced(
        QuiesceLinks {
            stdin: Some(console.as_ref() as &dyn StdinLink),
            rcon: None,
        },
        &[target(Uuid::new_v4())],
        Some(&quiesce),
        std::future::pending(),
        async move {
            *flag.lock().unwrap() = true;
            Ok(())
        },
    )
    .await;
    let ((), unsent) = result.unwrap();
    assert!(*ran.lock().unwrap());
    let told: Vec<_> = unsent
        .iter()
        .map(|u| (u.command.as_str(), u.reason.as_str()))
        .collect();
    assert_eq!(
        told,
        [
            ("save-off", "rcon_unavailable"),
            ("save-all", "rcon_unavailable")
        ]
    );
    assert!(unpaused.0.lock().unwrap().is_empty());
    assert!(console.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_backup_task_child_writes_and_unpacks_archives() {
    use gw_woven::runtime::isolation::{IsolationConfig, IsolationLauncher, IsolationMode};

    let rig = Rig::new();
    let source_dir = source_server(&rig);
    let state_dir = rig.root.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let isolation = IsolationConfig {
        mode: IsolationMode::None,
        servers_root: rig.root.join("servers"),
        backups_root: rig.layout.backups_root.clone(),
        state_dir: state_dir.clone(),
        runtime_dir: rig.root.join("run"),
        secret_dir: rig.root.join("secret"),
        woven_root: rig.root.clone(),
        shim_source: PathBuf::new(),
    };
    let launcher = Arc::new(IsolationLauncher::new(isolation).unwrap());
    let worker = ChildTask::new(
        launcher,
        PathBuf::from(env!("CARGO_BIN_EXE_gw-woven")),
        state_dir,
    );
    let (source, backup) = (Uuid::new_v4(), Uuid::new_v4());
    let report = worker
        .create(rig.request(source, backup, &source_dir))
        .await
        .unwrap();
    assert_eq!(report.files, 3);
    let target_dir = rig.server("child-target");
    let unpacked = worker
        .extract(extract_request(
            &rig,
            source,
            backup,
            &report.sha256,
            &target_dir,
        ))
        .await
        .unwrap();
    assert_eq!(unpacked.files, 3);
    let wrong = worker
        .extract(extract_request(
            &rig,
            source,
            backup,
            &"0".repeat(64),
            &target_dir,
        ))
        .await
        .unwrap_err();
    assert_eq!(wrong.code, codes::BACKUP_CORRUPT);
}
