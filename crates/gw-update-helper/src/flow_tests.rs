//! End-to-end apply, rollback and recover tests with a fake platform, fake installs in temp
//! dirs and a simulated component writing its reports to the spool.
//!
//! Signed-manifest checks run through `Helper::run` with the signed fixtures (signed by the
//! test keys). The apply engine tests start after verification with a plan built here,
//! because their artifacts are generated per test and cannot carry a release signature.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use gw_common::fs_meta::{self, FileOwner};
use gw_common::paths::Confined;
use gw_update::records::{
    CachedPrevious, DbKind, DbSnapshot, HealthReport, HelperState, Phase, PublishedStatus, Record,
    RestoreReport, UpdateAction, UpdateRequest,
};
use gw_update::{InstallKind, Target, Version};
use jiff::Timestamp;

use crate::apply::{ATTEMPT_DIR, SignedListing, dir_hash, file_hash};
use crate::health::Timing;
use crate::helper::{Config, Helper, RunOutcome};
use crate::layout::{InstallLayout, Layout, install_layout};
use crate::platform::{PackageMeta, Platform, PlatformError, parse_version_output};
use crate::request::{ApplyPlan, HelperComponent, LoadedRequest, Refusal, StagedFile};
use crate::seed::{SeedProof, SeedRequest};
use crate::spool::{DEFAULT_MAX_FILE_BYTES, SpoolDir, SpoolPolicy};
use crate::state::{InstalledPackage, PlainSecurer};

const LINUX: &str = "x86_64-unknown-linux-musl";
const WINDOWS: &str = "x86_64-pc-windows-msvc";
const HEALTH_TIMEOUT: Duration = Duration::from_millis(1500);

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn fixture(rel: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../gw-update/tests/fixtures/manifests")
        .join(rel);
    fs::read(path).unwrap()
}

/// What the simulated component does when it is started.
struct FakeInner {
    component: HelperComponent,
    kind: InstallKind,
    install: InstallLayout,
    install_root: PathBuf,
    spool: PathBuf,
    status_file: PathBuf,
    work_dir: PathBuf,
    running: bool,
    healthy: BTreeSet<Version>,
    restore_ok: bool,
    restore_delay: Duration,
    packages: BTreeMap<String, Version>,
    calls: Vec<String>,
    installer_temps: Vec<(PathBuf, bool, bool)>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<FakeInner>>);

impl Fake {
    fn with<T>(&self, f: impl FnOnce(&mut FakeInner) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    fn calls(&self) -> Vec<String> {
        self.with(|f| f.calls.clone())
    }

    fn healthy(&self, version: &str) {
        self.with(|f| f.healthy.insert(v(version)));
    }

    fn package(&self, name: &str) -> Option<Version> {
        self.with(|f| f.packages.get(name).cloned())
    }
}

fn read_meta(path: &Path) -> Result<(String, Version), PlatformError> {
    let text = fs::read_to_string(path).map_err(|e| PlatformError::new(e.to_string()))?;
    let mut words = text.split_whitespace();
    if words.clone().next() == Some("nsis") {
        words.next();
    }
    let name = words.next().unwrap_or_default().to_owned();
    let version = words
        .next()
        .and_then(|w| Version::parse(w).ok())
        .ok_or_else(|| PlatformError::new("no version"))?;
    Ok((name, version))
}

fn simulate_component(fake: Fake) {
    std::thread::spawn(move || {
        let (spool, status_file, version, healthy, restore_ok, restore_delay) = fake.with(|f| {
            let version = installed(f).ok();
            (
                f.spool.clone(),
                f.status_file.clone(),
                version,
                f.healthy.clone(),
                f.restore_ok,
                f.restore_delay,
            )
        });
        let Some(version) = version else { return };
        std::thread::sleep(Duration::from_millis(20));
        let spool = Confined::open_root(&spool).unwrap();
        let status = fs::read(&status_file)
            .ok()
            .and_then(|b| PublishedStatus::from_reader(b.as_slice()).ok());
        if let Some(attempt) = status.and_then(|s| s.attempt)
            && attempt.phase() == Phase::Restoring
            && attempt.db_restore_required()
        {
            std::thread::sleep(restore_delay);
            RestoreReport {
                snapshot_sha256: attempt.db_snapshot.unwrap().sha256,
                restored_at: Timestamp::now(),
                ok: restore_ok,
                error: None,
            }
            .store(&spool)
            .unwrap();
            if !restore_ok {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if healthy.contains(&version) {
            HealthReport {
                version,
                confirmed_at: Timestamp::now(),
            }
            .store(&spool)
            .unwrap();
        }
    });
}

fn installed(f: &FakeInner) -> Result<Version, PlatformError> {
    match f.kind {
        InstallKind::Tarball | InstallKind::Zip => {
            let text = fs::read_to_string(&f.install.version_binary)
                .map_err(|e| PlatformError::new(e.to_string()))?;
            parse_version_output(&text).ok_or_else(|| PlatformError::new("no version"))
        }
        _ => f
            .packages
            .get(f.component.package())
            .cloned()
            .ok_or_else(|| PlatformError::new("not installed")),
    }
}

impl Platform for Fake {
    fn stop_component(&self) -> Result<(), PlatformError> {
        self.with(|f| {
            f.running = false;
            f.calls.push("stop".into());
        });
        Ok(())
    }

    fn start_component(&self) -> Result<(), PlatformError> {
        self.with(|f| {
            f.running = true;
            f.calls.push("start".into());
        });
        simulate_component(self.clone());
        Ok(())
    }

    fn component_running(&self) -> Result<bool, PlatformError> {
        Ok(self.with(|f| f.running))
    }

    fn installed_version(&self) -> Result<Version, PlatformError> {
        self.with(|f| installed(f))
    }

    fn install_packages(&self, packages: &[&Path], downgrade: bool) -> Result<(), PlatformError> {
        let metas: Vec<_> = packages
            .iter()
            .map(|p| read_meta(p))
            .collect::<Result<_, _>>()?;
        self.with(|f| {
            let names: Vec<_> = metas.iter().map(|(n, v)| format!("{n}={v}")).collect();
            f.calls
                .push(format!("install {} downgrade={downgrade}", names.join(" ")));
            for (name, version) in metas {
                f.packages.insert(name, version);
            }
        });
        Ok(())
    }

    fn package_metadata(&self, package: &Path) -> Result<PackageMeta, PlatformError> {
        let (name, version) = read_meta(package)?;
        Ok(PackageMeta { name, version })
    }

    fn installed_package_version(&self, name: &str) -> Result<Option<Version>, PlatformError> {
        Ok(self.with(|f| f.packages.get(name).cloned()))
    }

    fn run_installer(
        &self,
        installer: &Path,
        args: &[&str],
        temp_dir: &Path,
    ) -> Result<(), PlatformError> {
        let (name, version) = read_meta(installer)?;
        let empty = fs::read_dir(temp_dir).is_ok_and(|mut d| d.next().is_none());
        self.with(|f| {
            let inside = temp_dir.starts_with(&f.work_dir);
            f.installer_temps
                .push((temp_dir.to_path_buf(), empty, inside));
            f.calls
                .push(format!("installer {name}={version} {}", args.join(" ")));
            let current = f.packages.get(&name).cloned();
            if current.is_some_and(|c| c > version) && !args.contains(&"/ALLOWDOWNGRADE=1") {
                return Err(PlatformError::new("downgrade refused"));
            }
            f.packages.insert(name, version);
            f.running = true;
            Ok(())
        })?;
        simulate_component(self.clone());
        Ok(())
    }

    fn install_helper(&self, exe: &Path, version: &Version) -> Result<(), PlatformError> {
        self.with(|f| {
            let dir = f
                .install_root
                .join("UpdateHelper")
                .join("bin")
                .join(version.to_string());
            fs::create_dir_all(&dir).unwrap();
            fs::copy(exe, dir.join("gw-update-helper.exe")).unwrap();
            f.calls.push(format!("helper {version}"));
        });
        Ok(())
    }
}

/// A component install in a temp dir with its spool, state root and fake platform.
struct Rig {
    _dir: tempfile::TempDir,
    component: HelperComponent,
    kind: InstallKind,
    target: Target,
    layout: Layout,
    install_root: PathBuf,
    install: InstallLayout,
    owner: FileOwner,
    fake: Fake,
    cancel: Arc<AtomicBool>,
}

fn current_owner(dir: &Path) -> FileOwner {
    let probe = dir.join("owner-probe");
    fs::write(&probe, b"x").unwrap();
    let owner = fs_meta::owner(&fs::File::open(&probe).unwrap()).unwrap();
    fs::remove_file(probe).unwrap();
    owner
}

#[cfg(unix)]
fn system_owners(own: &FileOwner) -> Vec<FileOwner> {
    vec![own.clone(), FileOwner::from_uid(0)]
}

#[cfg(windows)]
fn system_owners(own: &FileOwner) -> Vec<FileOwner> {
    vec![own.clone()]
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn bundle_files(version: &str) -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "woven-bundle.json".into(),
            format!("{{\"version\":\"{version}\"}}").into_bytes(),
        ),
        (
            "sub/gameweaver-woven.deb".into(),
            format!("woven deb {version}").into_bytes(),
        ),
    ]
}

impl Rig {
    fn new(component: HelperComponent, kind: InstallKind) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let target = Target::from_triple(if matches!(kind, InstallKind::Zip | InstallKind::Nsis) {
            WINDOWS
        } else {
            LINUX
        })
        .unwrap();
        let install_root = base.join("install");
        fs::create_dir_all(&install_root).unwrap();
        let spool = base.join("spool");
        fs::create_dir_all(&spool).unwrap();
        let kind_file = base.join("install-kind");
        fs::write(&kind_file, kind.as_str()).unwrap();
        let layout = Layout::new(
            component,
            base.join("state"),
            spool.clone(),
            vec![kind_file],
        );
        let install = install_layout(component, kind, &install_root);
        let owner = current_owner(&base);
        let fake = Fake(Arc::new(Mutex::new(FakeInner {
            component,
            kind,
            install: install.clone(),
            install_root: install_root.clone(),
            spool,
            status_file: layout.status_file(),
            work_dir: layout.work_dir.clone(),
            running: true,
            healthy: BTreeSet::new(),
            restore_ok: true,
            restore_delay: Duration::from_millis(10),
            packages: BTreeMap::new(),
            calls: Vec::new(),
            installer_temps: Vec::new(),
        })));
        let rig = Self {
            _dir: dir,
            component,
            kind,
            target,
            layout,
            install_root,
            install,
            owner,
            fake,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        rig.install_version("1.2.0");
        rig
    }

    /// Writes the files of `version` as an installer would.
    fn install_version(&self, version: &str) {
        let bin = self.component.binary();
        for slot in &self.install.binaries {
            let body = if slot.installed == self.install.version_binary {
                format!("{bin} {version}\n")
            } else {
                format!("{} {version}\n", slot.archive)
            };
            write(&slot.installed, body.as_bytes());
        }
        if let Some((dir, _)) = &self.install.bundle {
            for (rel, body) in bundle_files(version) {
                write(&dir.join(rel), &body);
            }
        }
        if matches!(
            self.kind,
            InstallKind::Deb | InstallKind::Rpm | InstallKind::Nsis
        ) {
            self.fake.with(|f| {
                f.packages
                    .insert(self.component.package().into(), v(version));
                f.packages
                    .insert(crate::request::HELPER_PACKAGE.into(), v(version));
            });
        }
    }

    fn config(&self) -> Config {
        let system = system_owners(&self.owner);
        Config {
            layout: self.layout.clone(),
            install_root: self.install_root.clone(),
            target: self.target,
            spool_policy: SpoolPolicy {
                component_owner: self.owner.clone(),
                system_owners: system,
                extra_file_owners: Vec::new(),
                max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            },
            trusted_owners: vec![self.owner.clone()],
            timing: Timing {
                health_timeout: HEALTH_TIMEOUT,
                poll: Duration::from_millis(10),
                restore_stopped_grace: Duration::from_millis(500),
            },
        }
    }

    fn helper(&self) -> Helper {
        let fake = self.fake.clone();
        Helper::new(
            self.config(),
            Box::new(PlainSecurer),
            Box::new(move |_, _| Box::new(fake.clone())),
            Arc::clone(&self.cancel),
        )
    }

    fn run(&self) -> RunOutcome {
        self.helper().run().unwrap()
    }

    fn state(&self) -> HelperState {
        HelperState::from_reader(fs::File::open(self.layout.work_dir.join("state.json")).unwrap())
            .unwrap()
    }

    fn status(&self) -> PublishedStatus {
        PublishedStatus::from_reader(fs::File::open(self.layout.status_file()).unwrap()).unwrap()
    }

    fn phase(&self) -> Phase {
        self.status().attempt.unwrap().phase()
    }

    fn spool_path(&self) -> &Path {
        &self.layout.spool_dir
    }

    fn put_spool(&self, name: &str, bytes: &[u8]) {
        fs::write(self.spool_path().join(name), bytes).unwrap();
    }

    fn request(
        &self,
        action: UpdateAction,
        to: &str,
        snapshot: Option<DbSnapshot>,
    ) -> UpdateRequest {
        UpdateRequest {
            schema: 1,
            component: self.component.component(),
            action,
            to: v(to),
            artifact: (action == UpdateAction::Apply).then(|| "artifact.bin".into()),
            manifest: (action == UpdateAction::Apply).then(|| "manifest.json".into()),
            signature: (action == UpdateAction::Apply).then(|| "manifest.json.minisig2".into()),
            db_snapshot: snapshot,
            ack_no_db_rollback: None,
            health_timeout_secs: None,
        }
    }

    fn put_request(&self, request: &UpdateRequest) {
        self.put_spool(
            UpdateRequest::FILE_NAME,
            &serde_json::to_vec_pretty(request).unwrap(),
        );
    }

    /// The release artifact of `version` for this kind.
    fn artifact(&self, version: &str) -> Vec<u8> {
        let bin = self.component.binary();
        let top = format!("gameweaver-{}-{version}", self.component);
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for slot in &self.install.binaries {
            let body = if slot.installed == self.install.version_binary {
                format!("{bin} {version}\n")
            } else {
                format!("{} {version}\n", slot.archive)
            };
            files.push((slot.archive.clone(), body.into_bytes()));
        }
        if let Some((_, rel)) = &self.install.bundle {
            for (name, body) in bundle_files(version) {
                files.push((format!("{rel}/{name}"), body));
            }
        }
        if let Some(rel) = &self.install.helper_in_archive {
            files.push((rel.clone(), format!("helper {version}").into_bytes()));
        }
        match self.kind {
            InstallKind::Tarball => {
                let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
                    Vec::new(),
                    flate2::Compression::fast(),
                ));
                for (rel, body) in files {
                    let mut header = tar::Header::new_gnu();
                    header.set_size(body.len() as u64);
                    header.set_mode(0o755);
                    header.set_cksum();
                    builder
                        .append_data(&mut header, format!("{top}/{rel}"), body.as_slice())
                        .unwrap();
                }
                builder.into_inner().unwrap().finish().unwrap()
            }
            InstallKind::Zip => {
                let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                for (rel, body) in files {
                    w.start_file(format!("{top}/{rel}"), opts).unwrap();
                    w.write_all(&body).unwrap();
                }
                w.finish().unwrap().into_inner()
            }
            InstallKind::Deb | InstallKind::Rpm => {
                format!("{} {version}", self.component.package()).into_bytes()
            }
            InstallKind::Nsis => {
                format!("nsis {} {version}", self.component.package()).into_bytes()
            }
        }
    }

    /// Runs an apply from the point where verification succeeded.
    fn apply_verified(&self, to: &str, snapshot: Option<DbSnapshot>) -> RunOutcome {
        let mut helper = self.helper();
        let session = helper.open_session().unwrap();
        let ctx = helper.ctx(&session);
        let mut state = session.store.load(self.component, self.kind).unwrap();
        let installed = ctx.platform.installed_version().unwrap();
        let loaded = LoadedRequest {
            request: self.request(UpdateAction::Apply, to, snapshot),
            digest: "0".repeat(64),
            health_timeout: None,
        };
        Helper::begin(&ctx, &mut state, &loaded, &installed).unwrap();
        let attempt = session.store.fresh_dir(ATTEMPT_DIR).unwrap();
        let put_staged = |name: &str, bytes: Vec<u8>| {
            let path = attempt.join(name);
            fs::write(&path, bytes).unwrap();
            StagedFile {
                sha256: file_hash(&path).unwrap(),
                path,
            }
        };
        let artifact = put_staged("artifact.bin", self.artifact(to));
        let helper_package = matches!(self.kind, InstallKind::Deb | InstallKind::Rpm).then(|| {
            put_staged(
                "helper.pkg",
                format!("{} {to}", crate::request::HELPER_PACKAGE).into_bytes(),
            )
        });
        let plan = ApplyPlan::for_tests(installed, v(to), artifact, helper_package);
        let spool = SpoolDir::open(self.spool_path(), &self.config().spool_policy).unwrap();
        helper
            .apply_verified(&ctx, &mut state, &plan, &spool)
            .unwrap()
    }

    /// Seeds the cache a previous confirmed package update would have left.
    fn seed_installed_package(&self, version: &str) {
        let dir = self.layout.work_dir.join("installed");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("installed-{version}.pkg"));
        let body = if self.kind == InstallKind::Nsis {
            format!("nsis {} {version}", self.component.package())
        } else {
            format!("{} {version}", self.component.package())
        };
        fs::write(&path, body).unwrap();
        let record = InstalledPackage {
            file: CachedPrevious {
                version: v(version),
                kind: self.kind,
                sha256: file_hash(&path).unwrap(),
                path: path.to_string_lossy().into_owned(),
            },
        };
        record
            .store(&Confined::open_root(&self.layout.work_dir).unwrap())
            .unwrap();
    }

    fn install_snapshot(&self) -> String {
        let mut paths = self
            .install
            .binaries
            .iter()
            .map(|b| b.installed.clone())
            .collect::<Vec<_>>();
        if let Some((dir, _)) = &self.install.bundle {
            paths.push(dir.clone());
        }
        paths
            .iter()
            .map(|p| {
                if p.is_dir() {
                    dir_hash(p).unwrap()
                } else {
                    file_hash(p).unwrap()
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    fn prepare_dirs(&self) {
        fs::create_dir_all(&self.layout.work_dir).unwrap();
    }
}

fn snapshot() -> DbSnapshot {
    DbSnapshot {
        kind: DbKind::Sqlite,
        path: "/var/lib/gameweaver/updates/db-before-1.3.0.sqlite".into(),
        sha256: "ab".repeat(32),
        taken_at: Timestamp::now(),
        audit_high_water: 42,
    }
}

/// File names, sizes and modification times in the spool, without the reports the
/// simulated component writes there itself.
fn spool_listing(path: &Path) -> Vec<(String, u64, SystemTime)> {
    let mut out: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name != "health.json" && name != "restore.json"
        })
        .map(|e| {
            let meta = e.metadata().unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                meta.len(),
                meta.modified().unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn tarball_server_update_swaps_binary_and_bundle_and_confirms() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let before = rig.install_snapshot();
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::Confirmed)
    );
    let bin = &rig.install.version_binary;
    assert_eq!(fs::read_to_string(bin).unwrap(), "gw-server 1.3.0\n");
    let (bundle, _) = rig.install.bundle.clone().unwrap();
    assert_eq!(
        fs::read_to_string(bundle.join("woven-bundle.json")).unwrap(),
        "{\"version\":\"1.3.0\"}"
    );
    let aside = bundle.with_file_name("woven-bundle.previous");
    assert_eq!(
        fs::read_to_string(aside.join("woven-bundle.json")).unwrap(),
        "{\"version\":\"1.2.0\"}"
    );
    let state = rig.state();
    let cached = state.cached_previous.unwrap();
    assert_eq!(cached.version, v("1.2.0"));
    assert_eq!(cached.sha256, dir_hash(Path::new(&cached.path)).unwrap());
    assert_ne!(rig.install_snapshot(), before);
    assert_eq!(rig.fake.calls(), ["stop", "start"]);
}

#[test]
fn tarball_server_rolls_back_byte_for_byte_and_restores_the_database_first() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let before = rig.install_snapshot();
    let (bundle, _) = rig.install.bundle.clone().unwrap();
    let bundle_before = dir_hash(&bundle).unwrap();
    rig.fake.healthy("1.2.0");
    let started = Instant::now();
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::RolledBack)
    );
    assert!(started.elapsed() >= HEALTH_TIMEOUT);
    assert_eq!(rig.install_snapshot(), before);
    assert_eq!(dir_hash(&bundle).unwrap(), bundle_before);
    let attempt = rig.status().attempt.unwrap();
    assert_eq!(attempt.phase(), Phase::RolledBack);
    assert!(attempt.db_restore_required());
    assert_eq!(attempt.db_restored(), Some(true));
    assert!(rig.status().trust.is_failed(&v("1.3.0")));
    assert_eq!(rig.fake.calls(), ["stop", "start", "stop", "start"]);
    assert!(
        attempt
            .reason()
            .is_some_and(|r| r.contains("did not confirm health")),
        "the rollback keeps its reason: {:?}",
        attempt.reason()
    );
    assert!(rig.state().cached_previous.is_none());
}

#[test]
fn zip_server_update_installs_the_helper_version_and_rolls_back_the_bundle() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Zip);
    let (bundle, _) = rig.install.bundle.clone().unwrap();
    let bundle_before = dir_hash(&bundle).unwrap();
    let before = rig.install_snapshot();
    rig.fake.healthy("1.2.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::RolledBack)
    );
    assert_eq!(rig.install_snapshot(), before);
    assert_eq!(dir_hash(&bundle).unwrap(), bundle_before);
    assert!(rig.fake.calls().contains(&"helper 1.3.0".to_owned()));
    assert!(
        rig.install_root
            .join("UpdateHelper/bin/1.3.0/gw-update-helper.exe")
            .is_file(),
        "the new helper stays installed after a rollback"
    );
    let attempt = rig.status().attempt.unwrap();
    assert!(!attempt.db_restore_required());
    assert_eq!(
        attempt.db_restored(),
        Some(false),
        "no snapshot: the database was not restored"
    );
    assert!(rig.status().trust.is_failed(&v("1.3.0")));
}

#[test]
fn deb_woven_update_installs_both_packages_and_rollback_keeps_the_newer_helper() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    rig.prepare_dirs();
    rig.seed_installed_package("1.2.0");
    rig.fake.healthy("1.2.0");
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::RolledBack)
    );
    let calls = rig.fake.calls();
    assert_eq!(
        calls,
        [
            "stop",
            "install gameweaver-woven=1.3.0 gameweaver-update-helper=1.3.0 downgrade=false",
            "start",
            "stop",
            "install gameweaver-woven=1.2.0 downgrade=true",
            "start",
        ]
    );
    assert_eq!(rig.fake.package("gameweaver-woven"), Some(v("1.2.0")));
    assert_eq!(
        rig.fake.package("gameweaver-update-helper"),
        Some(v("1.3.0"))
    );
    let attempt = rig.status().attempt.unwrap();
    assert!(attempt.db_restore_required());
}

#[test]
fn package_update_skips_a_helper_package_that_is_already_installed() {
    for kind in [InstallKind::Deb, InstallKind::Rpm] {
        let rig = Rig::new(HelperComponent::Server, kind);
        rig.prepare_dirs();
        rig.seed_installed_package("1.2.0");
        rig.fake.healthy("1.3.0");
        rig.fake.with(|f| {
            f.packages
                .insert("gameweaver-update-helper".into(), v("1.3.0"))
        });
        assert_eq!(
            rig.apply_verified("1.3.0", None),
            RunOutcome::Ended(Phase::Confirmed)
        );
        assert_eq!(
            rig.fake.calls()[1],
            "install gameweaver-server=1.3.0 downgrade=false"
        );
    }
}

#[test]
fn package_update_never_downgrades_a_newer_installed_helper() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    rig.prepare_dirs();
    rig.seed_installed_package("1.2.0");
    rig.fake.healthy("1.3.0");
    rig.fake.with(|f| {
        f.packages
            .insert("gameweaver-update-helper".into(), v("1.4.0"))
    });
    rig.apply_verified("1.3.0", None);
    assert_eq!(
        rig.fake.calls()[1],
        "install gameweaver-woven=1.3.0 downgrade=false"
    );
    assert_eq!(
        rig.fake.package("gameweaver-update-helper"),
        Some(v("1.4.0"))
    );
}

#[test]
fn rpm_server_update_confirms_and_caches_the_installed_package() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Rpm);
    rig.prepare_dirs();
    rig.seed_installed_package("1.2.0");
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    let installed = InstalledPackage::load(&Confined::open_root(&rig.layout.work_dir).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(installed.file.version, v("1.3.0"));
    assert_eq!(rig.state().cached_previous.unwrap().version, v("1.2.0"));
}

#[test]
fn rpm_server_rollback_reinstalls_the_old_package_with_downgrade() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Rpm);
    rig.prepare_dirs();
    rig.seed_installed_package("1.2.0");
    rig.fake.healthy("1.2.0");
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::RolledBack)
    );
    assert!(
        rig.fake
            .calls()
            .contains(&"install gameweaver-server=1.2.0 downgrade=true".to_owned())
    );
    assert_eq!(
        rig.fake.package("gameweaver-update-helper"),
        Some(v("1.3.0"))
    );
    assert!(rig.status().attempt.unwrap().db_restore_required());
}

#[test]
fn package_update_without_a_cached_previous_package_is_refused_untouched() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    rig.fake.healthy("1.3.0");
    let outcome = rig.apply_verified("1.3.0", None);
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("not in the update helper's cache") && r.contains("seed-package --component woven")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
    assert_eq!(rig.fake.package("gameweaver-woven"), Some(v("1.2.0")));
}

#[test]
fn nsis_runs_installers_with_a_private_temp_dir_and_rolls_back_with_allow_downgrade() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Nsis);
    rig.prepare_dirs();
    rig.seed_installed_package("1.2.0");
    rig.fake.healthy("1.2.0");
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::RolledBack)
    );
    let calls = rig.fake.calls();
    assert!(
        calls.contains(&"installer gameweaver-server=1.3.0 /S".to_owned()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"installer gameweaver-server=1.2.0 /S /ALLOWDOWNGRADE=1".to_owned()),
        "{calls:?}"
    );
    let temps = rig.fake.with(|f| f.installer_temps.clone());
    assert_eq!(temps.len(), 2);
    for (path, empty, inside) in &temps {
        assert!(*empty && *inside, "{path:?}");
        assert!(
            !path.exists(),
            "the installer temp dir is deleted afterwards"
        );
    }
    assert_ne!(temps[0].0, temps[1].0);
    assert_eq!(rig.fake.package("gameweaver-server"), Some(v("1.2.0")));
    assert!(rig.status().attempt.unwrap().db_restore_required());
}

#[test]
fn health_waits_for_a_slow_restore_before_its_timer_starts() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    rig.fake.healthy("1.2.0");
    rig.fake.with(|f| f.restore_delay = HEALTH_TIMEOUT * 2);
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::RolledBack)
    );
    assert_eq!(rig.status().attempt.unwrap().db_restored(), Some(true));
}

#[test]
fn a_failed_restore_ends_failed_and_leaves_woven_stopped() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    rig.fake.healthy("1.2.0");
    rig.fake.with(|f| f.restore_ok = false);
    assert_eq!(
        rig.apply_verified("1.3.0", Some(snapshot())),
        RunOutcome::Ended(Phase::Failed)
    );
    let status = rig.status();
    assert_eq!(status.attempt.as_ref().unwrap().db_restored(), Some(false));
    assert!(status.trust.is_failed(&v("1.3.0")));
    assert_eq!(rig.fake.calls().last().map(String::as_str), Some("stop"));
    assert!(!rig.fake.with(|f| f.running));
}

#[test]
fn woven_updates_never_touch_anything_but_the_woven_service() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    assert_eq!(rig.fake.calls(), ["stop", "start"]);
}

#[test]
fn recover_resumes_an_applied_attempt_and_confirms() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let cancel = Arc::clone(&rig.cancel);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        cancel.store(true, Ordering::SeqCst);
    });
    assert_eq!(rig.apply_verified("1.3.0", None), RunOutcome::Cancelled);
    stopper.join().unwrap();
    assert_eq!(rig.phase(), Phase::Applied);
    rig.cancel.store(false, Ordering::SeqCst);
    // The component writes its health once it is up again after the interruption.
    rig.fake.healthy("1.3.0");
    let fake = rig.fake.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        fake.start_component().unwrap();
    });
    assert_eq!(rig.run(), RunOutcome::Ended(Phase::Confirmed));
}

#[test]
fn recover_rolls_back_an_applied_attempt_that_never_confirms() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let before = rig.install_snapshot();
    let cancel = Arc::clone(&rig.cancel);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        cancel.store(true, Ordering::SeqCst);
    });
    assert_eq!(rig.apply_verified("1.3.0", None), RunOutcome::Cancelled);
    stopper.join().unwrap();
    rig.cancel.store(false, Ordering::SeqCst);
    rig.fake.healthy("1.2.0");
    assert_eq!(rig.run(), RunOutcome::Ended(Phase::RolledBack));
    assert_eq!(rig.install_snapshot(), before);
}

#[test]
fn recover_marks_a_staged_attempt_interrupted_with_nothing_changed() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let before = rig.install_snapshot();
    {
        let mut helper = rig.helper();
        let session = helper.open_session().unwrap();
        let ctx = helper.ctx(&session);
        let mut state = session.store.load(rig.component, rig.kind).unwrap();
        let loaded = LoadedRequest {
            request: rig.request(UpdateAction::Apply, "1.3.0", None),
            digest: "0".repeat(64),
            health_timeout: None,
        };
        Helper::begin(&ctx, &mut state, &loaded, &v("1.2.0")).unwrap();
    }
    assert_eq!(rig.phase(), Phase::Staged);
    assert_eq!(rig.run(), RunOutcome::Ended(Phase::Interrupted));
    assert_eq!(rig.install_snapshot(), before);
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
}

#[test]
fn rollback_action_restores_the_cached_version_and_never_writes_the_spool() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let before = rig.install_snapshot();
    rig.fake.healthy("1.3.0");
    rig.fake.healthy("1.2.0");
    rig.put_spool("keep.txt", b"service file");
    let listing = spool_listing(rig.spool_path());
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    rig.put_request(&rig.request(UpdateAction::Rollback, "1.2.0", None));
    let listing_with_request = spool_listing(rig.spool_path());
    assert_eq!(rig.run(), RunOutcome::Ended(Phase::RolledBack));
    assert_eq!(rig.install_snapshot(), before);
    let status = rig.status();
    assert_eq!(
        status.attempt.as_ref().unwrap().action,
        UpdateAction::Rollback
    );
    assert!(status.trust.is_failed(&v("1.3.0")));
    assert!(rig.state().cached_previous.is_none());
    assert_eq!(spool_listing(rig.spool_path()), listing_with_request);
    assert!(listing.iter().all(|e| listing_with_request.contains(e)));
    // The same request left in the spool is not run again.
    assert_eq!(rig.run(), RunOutcome::Idle);
}

#[test]
fn rollback_below_the_highest_floor_is_refused_untouched() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    let after_update = rig.install_snapshot();
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(rig.layout.work_dir.join("state.json")).unwrap()).unwrap();
    state["trust"]["highest_floor"] = serde_json::json!({ "B5F2663E7EDC6CE1": "1.3.0" });
    fs::write(
        rig.layout.work_dir.join("state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    rig.put_request(&rig.request(UpdateAction::Rollback, "1.2.0", None));
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("minimum allowed")),
        "{outcome:?}"
    );
    assert_eq!(rig.install_snapshot(), after_update);
    assert_eq!(rig.fake.calls(), ["stop", "start"]);
    assert_eq!(rig.phase(), Phase::Failed);
}

#[test]
fn rollback_to_a_version_the_request_names_but_the_cache_does_not_is_refused() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    rig.put_request(&rig.request(UpdateAction::Rollback, "1.1.0", None));
    assert!(
        matches!(rig.run(), RunOutcome::Refused(r) if r.contains("cached previous version is 1.2.0"))
    );
    // A tampered cache is refused too.
    let cached = rig.state().cached_previous.unwrap();
    fs::write(
        Path::new(&cached.path).join("bin/gw-server"),
        b"gw-server 0.0.1\n",
    )
    .unwrap();
    rig.put_request(&rig.request(UpdateAction::Rollback, "1.2.0", None));
    assert!(matches!(rig.run(), RunOutcome::Refused(r) if r.contains("recorded SHA-256")));
    assert_eq!(rig.fake.calls(), ["stop", "start"]);
}

#[test]
fn a_request_for_the_other_component_is_refused() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let mut request = rig.request(UpdateAction::Rollback, "1.2.0", None);
    request.component = gw_update::Component::Woven;
    rig.put_request(&request);
    assert!(
        matches!(rig.run(), RunOutcome::Refused(r) if r.contains("this helper updates server"))
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
}

#[test]
fn install_kind_comes_from_the_install_kind_file_and_must_fit_the_target() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    fs::write(&rig.layout.install_kind_files[0], "nsis").unwrap();
    assert!(rig.helper().run().is_err());
    fs::write(&rig.layout.install_kind_files[0], "flatpak").unwrap();
    assert!(rig.helper().run().is_err());
    fs::remove_file(&rig.layout.install_kind_files[0]).unwrap();
    assert!(rig.helper().run().is_err());
}

#[test]
fn a_spool_owned_by_another_account_is_refused() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    rig.put_request(&rig.request(UpdateAction::Rollback, "1.2.0", None));
    #[cfg(unix)]
    let foreign = FileOwner::from_uid(4_000_000);
    #[cfg(windows)]
    let foreign = FileOwner::from_sid("S-1-5-80-1-2-3-4-5").unwrap();
    let mut config = rig.config();
    config.spool_policy.component_owner = foreign;
    let fake = rig.fake.clone();
    let helper = Helper::new(
        config,
        Box::new(PlainSecurer),
        Box::new(move |_, _| Box::new(fake.clone())),
        Arc::clone(&rig.cancel),
    );
    let outcome = helper.run().unwrap();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("owned by")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
}

// Signed-manifest checks through `Helper::run`, with the signed fixtures.

impl Rig {
    fn signed_request(&self, manifest: &str, to: &str, artifact: &[u8], tamper_manifest: bool) {
        let mut bytes = fixture(manifest);
        if tamper_manifest {
            let at = bytes.iter().position(|b| *b == b'1').unwrap();
            bytes[at] = b'2';
        }
        self.put_spool("manifest.json", &bytes);
        self.put_spool(
            "manifest.json.minisig2",
            &fixture(&format!("{manifest}.minisig2")),
        );
        self.put_spool("artifact.bin", artifact);
        self.put_request(&self.request(UpdateAction::Apply, to, None));
    }
}

#[test]
fn a_tampered_manifest_is_refused_before_anything_is_stopped() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let before = rig.install_snapshot();
    rig.signed_request("release-1.3.0.json", "1.3.0", b"artifact", true);
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("signature")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
    assert_eq!(rig.install_snapshot(), before);
    assert_eq!(rig.status().trust.effective_highest_seen(), None);
    assert_eq!(rig.phase(), Phase::Failed);
}

#[test]
fn a_tampered_artifact_is_refused_but_the_signed_manifest_is_recorded() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    rig.signed_request(
        "release-1.3.0.json",
        "1.3.0",
        b"not the release artifact",
        false,
    );
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("artifact")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
    assert_eq!(
        rig.status().trust.effective_highest_seen(),
        Some(&v("1.3.0"))
    );
}

#[test]
fn an_older_signed_manifest_is_refused_after_the_spool_and_view_were_wiped() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    rig.signed_request("release-1.4.0-next.json", "1.4.0", b"junk", false);
    assert!(matches!(rig.run(), RunOutcome::Refused(_)));
    // A compromised service wipes its spool and its copy of the status.
    for entry in fs::read_dir(rig.spool_path()).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
    fs::remove_file(rig.layout.status_file()).unwrap();
    rig.signed_request("release-1.3.0.json", "1.3.0", b"junk", false);
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("already seen")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
}

#[test]
fn a_bundle_manifest_is_refused_for_a_server_update() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    rig.signed_request("woven-bundle-1.3.0.json", "1.3.0", b"junk", false);
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("woven-bundle")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
}

#[test]
fn a_woven_artifact_for_another_kind_or_target_is_refused_before_anything_is_stopped() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Rpm);
    rig.signed_request("woven-bundle-1.3.0.json", "1.3.0", b"junk", false);
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("no woven-rpm-x86_64-unknown-linux-musl")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());

    let mut rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    rig.target = Target::from_triple("aarch64-unknown-linux-musl").unwrap();
    rig.signed_request("woven-bundle-1.3.0.json", "1.3.0", b"junk", false);
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("no woven-tarball-aarch64")),
        "{outcome:?}"
    );
    assert_eq!(rig.fake.calls(), Vec::<String>::new());
}

#[test]
fn a_bundle_manifest_is_accepted_for_woven_up_to_the_artifact_hash() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    rig.signed_request("woven-bundle-1.3.0.json", "1.3.0", b"junk", false);
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("artifact artifact.bin was refused")),
        "{outcome:?}"
    );
    assert_eq!(
        rig.status().trust.effective_highest_seen(),
        Some(&v("1.3.0"))
    );
}

#[test]
fn a_hard_linked_request_is_refused() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
    let elsewhere = rig.layout.state_root.parent().unwrap().join("outside.json");
    fs::write(
        &elsewhere,
        serde_json::to_vec(&rig.request(UpdateAction::Rollback, "1.2.0", None)).unwrap(),
    )
    .unwrap();
    fs::hard_link(&elsewhere, rig.spool_path().join(UpdateRequest::FILE_NAME)).unwrap();
    let outcome = rig.run();
    assert!(
        matches!(&outcome, RunOutcome::Refused(r) if r.contains("hard link")),
        "{outcome:?}"
    );
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    let status = std::process::Command::new("cmd.exe")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn a_spool_or_parent_replaced_by_a_link_is_refused_and_nothing_is_written_there() {
    for replace_parent in [false, true] {
        let rig = Rig::new(HelperComponent::Server, InstallKind::Tarball);
        let elsewhere = rig.layout.state_root.parent().unwrap().join("elsewhere");
        fs::create_dir_all(elsewhere.join("spool")).unwrap();
        fs::write(
            elsewhere.join("spool").join(UpdateRequest::FILE_NAME),
            serde_json::to_vec(&rig.request(UpdateAction::Rollback, "1.2.0", None)).unwrap(),
        )
        .unwrap();
        let listing = spool_listing(&elsewhere.join("spool"));
        let mut layout = rig.layout.clone();
        if replace_parent {
            // The spool sits below a parent the service could replace.
            let parent = rig.layout.state_root.parent().unwrap().join("svc");
            link_dir(&elsewhere, &parent);
            layout.spool_dir = parent.join("spool");
        } else {
            fs::remove_dir(rig.spool_path()).unwrap();
            link_dir(&elsewhere.join("spool"), rig.spool_path());
        }
        let fake = rig.fake.clone();
        let config = Config {
            layout,
            ..rig.config()
        };
        let helper = Helper::new(
            config,
            Box::new(PlainSecurer),
            Box::new(move |_, _| Box::new(fake.clone())),
            Arc::clone(&rig.cancel),
        );
        let outcome = helper.run().unwrap();
        assert!(
            matches!(&outcome, RunOutcome::Refused(r) if r.contains("link")),
            "{outcome:?}"
        );
        assert_eq!(spool_listing(&elsewhere.join("spool")), listing);
        assert_eq!(rig.fake.calls(), Vec::<String>::new());
    }
}

#[test]
fn work_dir_holds_state_and_status_mirrors_it() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    let state = rig.state();
    assert_eq!(state.published(), rig.status());
    assert!(rig.layout.status_file().ends_with("status/woven.json"));
    assert!(rig.layout.work_dir.ends_with("woven"));
}

// Seeding the installed package (`seed-package`): verification with the signed fixtures,
// caching after verification with listings built here (the fixtures' artifacts cannot be
// reproduced).

impl Rig {
    fn base(&self) -> PathBuf {
        self.layout.state_root.parent().unwrap().to_path_buf()
    }

    /// A downloaded file outside the work dir.
    fn download(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.base().join("downloads").join(name);
        write(&path, bytes);
        path
    }

    fn package_file(&self, name: &str, version: &str) -> PathBuf {
        self.download(
            name,
            format!("{} {version}", self.component.package()).as_bytes(),
        )
    }

    fn seed_listed(
        &self,
        listing: &SignedListing,
        package: &Path,
    ) -> Result<CachedPrevious, Refusal> {
        let mut helper = self.helper();
        let session = helper.open_session().unwrap();
        let ctx = helper.ctx(&session);
        let installed = ctx.platform.installed_version().unwrap();
        helper.seed_verified(&ctx, listing, package, &installed)
    }

    fn seed(&self, package: &Path, proof: SeedProof) -> Result<CachedPrevious, String> {
        self.helper()
            .seed(&SeedRequest::new(package.to_path_buf(), proof, None))
            .map_err(|e| e.to_string())
    }

    fn installed_record(&self) -> Option<InstalledPackage> {
        fs::create_dir_all(&self.layout.work_dir).unwrap();
        InstalledPackage::load(&Confined::open_root(&self.layout.work_dir).unwrap()).unwrap()
    }
}

fn entry_for(path: &Path, name: &str) -> SignedListing {
    SignedListing::Entry {
        name: name.to_owned(),
        sha256: file_hash(path).unwrap(),
        size: fs::metadata(path).unwrap().len(),
    }
}

#[test]
fn a_seeded_package_install_rolls_back_with_the_seeded_package() {
    for kind in [InstallKind::Deb, InstallKind::Rpm] {
        let rig = Rig::new(HelperComponent::Woven, kind);
        let package = rig.package_file("gameweaver-woven-1.2.0.pkg", "1.2.0");
        let cached = rig
            .seed_listed(&entry_for(&package, "gameweaver-woven-1.2.0.pkg"), &package)
            .unwrap();
        let ext = if kind == InstallKind::Deb {
            "deb"
        } else {
            "rpm"
        };
        assert_eq!(cached.version, v("1.2.0"));
        assert_eq!(
            Path::new(&cached.path),
            rig.layout
                .work_dir
                .join("installed")
                .join(format!("installed-1.2.0.{ext}"))
        );
        assert_eq!(cached.sha256, file_hash(&package).unwrap());
        assert!(!rig.layout.work_dir.join("seed").exists());

        rig.fake.healthy("1.2.0");
        assert_eq!(
            rig.apply_verified("1.3.0", None),
            RunOutcome::Ended(Phase::RolledBack),
            "{kind:?}"
        );
        assert!(
            rig.fake
                .calls()
                .contains(&"install gameweaver-woven=1.2.0 downgrade=true".to_owned()),
            "{kind:?}: {:?}",
            rig.fake.calls()
        );
        assert_eq!(rig.fake.package("gameweaver-woven"), Some(v("1.2.0")));
    }
}

#[test]
fn a_package_listed_in_signed_sums_is_seeded_for_the_server_and_confirmed_updates_replace_it() {
    let rig = Rig::new(HelperComponent::Server, InstallKind::Rpm);
    let package = rig.package_file("gameweaver-server-1.2.0-x86_64.rpm", "1.2.0");
    let sums = format!(
        "{}  other.rpm\n{}  gameweaver-server-1.2.0-x86_64.rpm\n",
        "b".repeat(64),
        file_hash(&package).unwrap()
    );
    rig.seed_listed(&SignedListing::Sums(sums), &package)
        .unwrap();
    assert_eq!(rig.installed_record().unwrap().file.version, v("1.2.0"));
    rig.fake.healthy("1.3.0");
    assert_eq!(
        rig.apply_verified("1.3.0", None),
        RunOutcome::Ended(Phase::Confirmed)
    );
    assert_eq!(rig.state().cached_previous.unwrap().version, v("1.2.0"));
    assert_eq!(rig.installed_record().unwrap().file.version, v("1.3.0"));
}

#[test]
fn a_package_that_is_not_the_installed_one_is_not_seeded() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    let older = rig.package_file("old.deb", "1.1.0");
    let err = rig
        .seed_listed(&entry_for(&older, "old.deb"), &older)
        .unwrap_err();
    assert!(err.0.contains("expected gameweaver-woven 1.2.0"), "{err}");
    let listed = rig.package_file("listed.deb", "1.2.0");
    let other = rig.download("other.deb", b"gameweaver-woven 1.2.0 tampered");
    let err = rig
        .seed_listed(&entry_for(&listed, "listed.deb"), &other)
        .unwrap_err();
    assert!(err.0.contains("does not match its entry"), "{err}");
    let err = rig
        .seed_listed(
            &SignedListing::Sums(format!("{}  x.deb\n", "a".repeat(64))),
            &listed,
        )
        .unwrap_err();
    assert!(err.0.contains("not listed"), "{err}");
    assert_eq!(rig.installed_record(), None);
}

#[test]
fn seed_inputs_must_be_regular_files_and_the_cache_name_is_fixed() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    let dir = rig.base().join("downloads").join("a-dir.deb");
    fs::create_dir_all(&dir).unwrap();
    let err = rig
        .seed_listed(&SignedListing::Sums(String::new()), &dir)
        .unwrap_err();
    assert!(
        err.0.contains("not a regular file") || err.0.contains("cannot open"),
        "{err}"
    );
    let odd = rig.package_file("..evil name..deb", "1.2.0");
    let cached = rig.seed_listed(&entry_for(&odd, "x.deb"), &odd).unwrap();
    assert_eq!(
        Path::new(&cached.path),
        rig.layout
            .work_dir
            .join("installed")
            .join("installed-1.2.0.deb")
    );
    let names: Vec<_> = fs::read_dir(rig.layout.work_dir.join("installed"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["installed-1.2.0.deb"]);
}

#[cfg(unix)]
#[test]
fn a_linked_seed_input_is_refused() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    let package = rig.package_file("real.deb", "1.2.0");
    let link = rig.base().join("downloads").join("link.deb");
    std::os::unix::fs::symlink(&package, &link).unwrap();
    let err = rig
        .seed_listed(&entry_for(&package, "real.deb"), &link)
        .unwrap_err();
    assert!(err.0.contains("a link"), "{err}");
    assert_eq!(rig.installed_record(), None);
}

#[test]
fn seed_proofs_must_carry_a_valid_release_signature() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    let package = rig.package_file("gameweaver-woven_1.2.0_amd64.deb", "1.2.0");
    // A signed file that does not list the package: the signature passes, the lookup fails.
    let sums = rig.download("SHA256SUMS", &fixture("release-1.3.0.json"));
    rig.download(
        "SHA256SUMS.minisig2",
        &fixture("release-1.3.0.json.minisig2"),
    );
    let err = rig
        .seed(&package, SeedProof::Sums(sums.clone()))
        .unwrap_err();
    assert!(err.contains("not listed"), "{err}");

    let mut tampered = fixture("release-1.3.0.json");
    let at = tampered.iter().position(|b| *b == b'1').unwrap();
    tampered[at] = b'2';
    fs::write(&sums, tampered).unwrap();
    let err = rig
        .seed(&package, SeedProof::Sums(sums.clone()))
        .unwrap_err();
    assert!(err.contains("signature of SHA256SUMS was refused"), "{err}");

    fs::remove_file(rig.base().join("downloads").join("SHA256SUMS.minisig2")).unwrap();
    let err = rig.seed(&package, SeedProof::Sums(sums)).unwrap_err();
    assert!(err.contains("cannot open"), "{err}");
    assert_eq!(rig.installed_record(), None);
    assert!(!rig.layout.work_dir.join("seed").exists());
}

#[test]
fn a_bundle_manifest_proves_only_the_installed_woven_version() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    let manifest = rig.download("woven-bundle.json", &fixture("woven-bundle-1.3.0.json"));
    rig.download(
        "woven-bundle.json.minisig2",
        &fixture("woven-bundle-1.3.0.json.minisig2"),
    );
    let package = rig.package_file("gameweaver-woven_1.2.0_amd64.deb", "1.2.0");
    let err = rig
        .seed(&package, SeedProof::BundleManifest(manifest.clone()))
        .unwrap_err();
    assert!(err.contains("bundle manifest was refused"), "{err}");

    // Installed 1.3.0: the signed manifest is accepted and its deb entry is compared.
    rig.install_version("1.3.0");
    let package = rig.package_file("gameweaver-woven_1.3.0_amd64.deb", "1.3.0");
    let err = rig
        .seed(&package, SeedProof::BundleManifest(manifest.clone()))
        .unwrap_err();
    assert!(err.contains("does not match its entry"), "{err}");
    assert_eq!(rig.installed_record(), None);

    let server = Rig::new(HelperComponent::Server, InstallKind::Deb);
    let manifest = server.download("woven-bundle.json", &fixture("woven-bundle-1.3.0.json"));
    let err = server
        .seed(&package, SeedProof::BundleManifest(manifest))
        .unwrap_err();
    assert!(err.contains("lists only Woven packages"), "{err}");
}

#[test]
fn seeding_is_refused_for_archives_and_during_an_update() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Tarball);
    let package = rig.package_file("x.deb", "1.2.0");
    let err = rig
        .seed(&package, SeedProof::Sums(package.clone()))
        .unwrap_err();
    assert!(err.contains("nothing to seed"), "{err}");

    let rig = Rig::new(HelperComponent::Woven, InstallKind::Rpm);
    rig.prepare_dirs();
    let work = Confined::open_root(&rig.layout.work_dir).unwrap();
    let mut state = HelperState::new(gw_update::Component::Woven, InstallKind::Rpm);
    let mut attempt =
        gw_update::records::Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
    attempt.mark_applied().unwrap();
    state.attempt = Some(attempt);
    state.store(&work).unwrap();
    let package = rig.package_file("x.rpm", "1.2.0");
    let err = rig
        .seed(&package, SeedProof::Sums(package.clone()))
        .unwrap_err();
    assert!(err.contains("update is in progress"), "{err}");
}

#[test]
fn a_seed_after_an_install_kind_change_survives_the_next_run() {
    let rig = Rig::new(HelperComponent::Woven, InstallKind::Deb);
    rig.prepare_dirs();
    let work = Confined::open_root(&rig.layout.work_dir).unwrap();
    HelperState::new(gw_update::Component::Woven, InstallKind::Tarball)
        .store(&work)
        .unwrap();
    let package = rig.package_file("x.deb", "1.2.0");
    // Refused at the signature, after the state took the new kind.
    let _ = rig.seed(&package, SeedProof::Sums(package.clone()));
    assert_eq!(rig.state().install_kind, InstallKind::Deb);
    rig.seed_listed(&entry_for(&package, "x.deb"), &package)
        .unwrap();
    assert_eq!(rig.run(), RunOutcome::Idle);
    assert_eq!(rig.installed_record().unwrap().file.version, v("1.2.0"));
}
