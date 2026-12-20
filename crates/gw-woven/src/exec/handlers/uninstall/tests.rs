#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;

use super::*;
use crate::keystore::Principal;
use crate::runtime::fake::{Call, FakeRuntime};
use crate::runtime::isolation::IsolationMode;
use crate::state::{ReconcileRecord, RuntimeKind, RuntimeRecord, ServerRecord, StepRef};

struct Fixture {
    _dir: tempfile::TempDir,
    servers_root: PathBuf,
    outside: PathBuf,
    launch_dir: PathBuf,
    state: StateStore,
    runtime: Arc<FakeRuntime>,
    uninstaller: Uninstaller,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let servers_root = dir.path().join("servers");
        let outside = dir.path().join("outside");
        let launch_dir = dir.path().join("launch");
        for path in [&servers_root, &outside, &launch_dir] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(outside.join("keep.txt"), b"not the server's").unwrap();
        let state_dir = dir.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let state = StateStore::open(&state_dir, Principal::CurrentUser)
            .await
            .unwrap();
        let runtime = Arc::new(FakeRuntime::new());
        let uninstaller = Uninstaller::new(
            state.clone(),
            Arc::clone(&runtime) as Arc<dyn Runtime>,
            UninstallPaths {
                servers_root: servers_root.clone(),
                launch_files: vec![
                    LaunchFiles::new(&launch_dir, ".json"),
                    LaunchFiles::new(&launch_dir, ""),
                ],
            },
        );
        Self {
            _dir: dir,
            servers_root,
            outside,
            launch_dir,
            state,
            runtime,
            uninstaller,
        }
    }

    fn server_dir(&self, server: Uuid) -> PathBuf {
        self.servers_root.join(server.to_string())
    }

    /// A managed server with installed files, a crash-loop row and a primary and step launch.
    async fn install(&self, server: Uuid) {
        let dir = self.server_dir(server);
        fs::create_dir_all(dir.join("world").join("region")).unwrap();
        fs::write(dir.join("world").join("region").join("r.0.0"), b"save").unwrap();
        fs::write(dir.join("server.properties"), b"motd=x").unwrap();
        let id = server.to_string();
        self.state
            .servers
            .upsert(&ServerRecord {
                server_id: id.clone(),
                game_id: "test".into(),
                install_dir: dir.to_string_lossy().into_owned(),
                desired_state: "running".into(),
                actual_state: "running".into(),
                build_version: None,
                definition_json: "{}".into(),
                config_hash: String::new(),
                updated_at: 0,
            })
            .await
            .unwrap();
        self.state
            .reconcile
            .put(&ReconcileRecord::new(id.clone(), 0))
            .await
            .unwrap();
        let primary = RuntimeRecord::new(id.clone(), Uuid::new_v4().to_string(), kind(), 0);
        self.state
            .runtime
            .register_launch(&primary, b"0123456789abcdef0123456789abcdef")
            .await
            .unwrap();
        let mut step = RuntimeRecord::new(id, Uuid::new_v4().to_string(), kind(), 0);
        step.step = Some(StepRef {
            key: "web".into(),
            index: 1,
            channel_id: Uuid::new_v4().to_string(),
        });
        self.state
            .runtime
            .register_launch(&step, b"fedcba9876543210fedcba9876543210")
            .await
            .unwrap();
        self.runtime.already_running(server);
    }

    async fn known(&self, server: Uuid) -> bool {
        self.state
            .servers
            .get(&server.to_string())
            .await
            .unwrap()
            .is_some()
    }

    async fn runtime_rows(&self, server: Uuid) -> usize {
        let id = server.to_string();
        let primary = self.state.runtime.get(&id).await.unwrap();
        usize::from(primary.is_some()) + self.state.runtime.steps_of(&id).await.unwrap().len()
    }
}

const fn kind() -> RuntimeKind {
    if cfg!(windows) {
        RuntimeKind::WindowsJob
    } else {
        RuntimeKind::Systemd
    }
}

/// Creates a directory link (a symlink on Unix, a junction on Windows, which needs no
/// privilege).
fn dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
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
}

#[tokio::test]
async fn a_running_server_is_stopped_removed_and_forgotten() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    let other = Uuid::new_v4();
    fx.install(server).await;
    fx.install(other).await;
    // Launch files of both servers; only the uninstalled server's go.
    let mine = [
        format!("{server}.json"),
        format!("{server}-s1.json"),
        server.to_string(),
    ];
    let theirs = [
        format!("{other}.json"),
        other.to_string(),
        "runtime.sock".to_owned(),
    ];
    for name in mine.iter().chain(&theirs) {
        if Uuid::parse_str(name).is_err() {
            fs::write(fx.launch_dir.join(name), b"{}").unwrap();
        } else {
            fs::create_dir(fx.launch_dir.join(name)).unwrap();
            fs::write(fx.launch_dir.join(name).join("launch.json"), b"{}").unwrap();
        }
    }

    fx.uninstaller.uninstall(server, true).await.unwrap();

    assert_eq!(fx.runtime.calls().last(), Some(&Call::Stop(server)));
    assert!(!fx.runtime.state(server).is_alive());
    assert!(!fx.server_dir(server).exists());
    assert!(!fx.known(server).await);
    assert_eq!(fx.runtime_rows(server).await, 0);
    assert!(
        fx.state
            .reconcile
            .get(&server.to_string())
            .await
            .unwrap()
            .is_none()
    );
    for name in &mine {
        assert!(!fx.launch_dir.join(name).exists(), "{name} is left");
    }
    for name in &theirs {
        assert!(fx.launch_dir.join(name).exists(), "{name} was removed");
    }
    // The other server is untouched.
    assert!(fx.server_dir(other).join("server.properties").is_file());
    assert!(fx.known(other).await);
    assert_eq!(fx.runtime_rows(other).await, 2);
    assert!(fx.runtime.state(other).is_alive());
}

#[tokio::test]
async fn links_out_of_the_server_directory_are_removed_never_followed() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;
    dir_link(&fx.outside, &fx.server_dir(server).join("escape"));
    dir_link(
        &fx.outside,
        &fx.server_dir(server).join("world").join("deep"),
    );

    fx.uninstaller.uninstall(server, true).await.unwrap();

    assert!(!fx.server_dir(server).exists());
    assert_eq!(
        fs::read(fx.outside.join("keep.txt")).unwrap(),
        b"not the server's"
    );
}

#[tokio::test]
async fn a_server_directory_replaced_by_a_link_loses_only_the_link() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;
    fs::remove_dir_all(fx.server_dir(server)).unwrap();
    dir_link(&fx.outside, &fx.server_dir(server));

    fx.uninstaller.uninstall(server, true).await.unwrap();

    assert!(fs::symlink_metadata(fx.server_dir(server)).is_err());
    assert_eq!(
        fs::read(fx.outside.join("keep.txt")).unwrap(),
        b"not the server's"
    );
    assert!(!fx.known(server).await);
}

#[tokio::test]
async fn an_install_directory_outside_servers_root_is_left_alone() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;
    let mut record = fx
        .state
        .servers
        .get(&server.to_string())
        .await
        .unwrap()
        .unwrap();
    record.install_dir = fx.outside.to_string_lossy().into_owned();
    fx.state.servers.upsert(&record).await.unwrap();

    fx.uninstaller.uninstall(server, true).await.unwrap();

    assert!(fx.outside.join("keep.txt").is_file());
    assert!(
        fx.server_dir(server).is_dir(),
        "only the recorded install directory may be removed"
    );
    assert!(!fx.known(server).await);
}

#[tokio::test]
async fn without_delete_data_the_files_stay_and_the_server_is_forgotten() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;

    fx.uninstaller.uninstall(server, false).await.unwrap();

    assert!(fx.server_dir(server).join("server.properties").is_file());
    assert!(!fx.known(server).await);
    assert_eq!(fx.runtime_rows(server).await, 0);
}

#[tokio::test]
async fn a_failed_stop_removes_nothing_and_a_repeat_completes() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;
    fx.runtime.fail_stops(server, true);

    let error = fx.uninstaller.uninstall(server, true).await.unwrap_err();
    assert_eq!(error.code, exec_codes::RUNTIME_FAILED);
    assert!(fx.server_dir(server).join("server.properties").is_file());
    assert!(fx.known(server).await);
    assert_eq!(fx.runtime_rows(server).await, 2);
    let record = fx
        .state
        .servers
        .get(&server.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.desired_state, DESIRED_STOPPED);

    fx.runtime.fail_stops(server, false);
    fx.uninstaller.uninstall(server, true).await.unwrap();
    assert!(!fx.server_dir(server).exists());
    assert!(!fx.known(server).await);
}

#[tokio::test]
async fn an_unknown_server_succeeds_and_its_leftover_directory_goes() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();

    // Nothing at all.
    fx.uninstaller.uninstall(server, true).await.unwrap();

    // A directory left by an install that never stored the server.
    fs::create_dir_all(fx.server_dir(server).join("bin")).unwrap();
    fx.uninstaller.uninstall(server, true).await.unwrap();
    assert!(!fx.server_dir(server).exists());

    // A repeat after a completed uninstall.
    fx.install(server).await;
    fx.uninstaller.uninstall(server, true).await.unwrap();
    fx.uninstaller.uninstall(server, true).await.unwrap();
    assert!(!fx.known(server).await);
    assert!(fx.outside.join("keep.txt").is_file());
}

#[tokio::test]
async fn an_unknown_server_with_a_recorded_launch_is_refused() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;
    fx.state.servers.delete(&server.to_string()).await.unwrap();

    let error = fx.uninstaller.uninstall(server, true).await.unwrap_err();

    assert_eq!(error.code, codes::SERVER_RUNNING);
    assert!(fx.server_dir(server).join("server.properties").is_file());
    assert_eq!(fx.runtime_rows(server).await, 2);
}

#[tokio::test]
async fn a_missing_servers_root_is_nothing_to_remove() {
    let fx = Fixture::new().await;
    let server = Uuid::new_v4();
    fx.install(server).await;
    fs::remove_dir_all(&fx.servers_root).unwrap();
    fs::remove_dir_all(&fx.launch_dir).unwrap();

    fx.uninstaller.uninstall(server, true).await.unwrap();

    assert!(!fx.known(server).await);
}

#[test]
fn launch_files_match_only_the_server_s_instances() {
    let server = Uuid::parse_str("4ab0c92f-e353-4d23-9a97-0f2881ff3097").unwrap();
    let json = LaunchFiles::new("/x", ".json");
    let dirs = LaunchFiles::new("/x", "");
    assert!(json.belongs_to(&format!("{server}.json"), server));
    assert!(json.belongs_to(&format!("{server}-s3.json"), server));
    assert!(!json.belongs_to(&format!("{server}-s4.json"), server));
    assert!(!json.belongs_to(&format!("{server}.log"), server));
    assert!(!json.belongs_to(&format!("{}.json", Uuid::new_v4()), server));
    assert!(!json.belongs_to(&format!("{server}.json.bak"), server));
    assert!(dirs.belongs_to(&server.to_string(), server));
    assert!(dirs.belongs_to(&format!("{server}-s1"), server));
    assert!(!dirs.belongs_to(&format!("{server}.json"), server));
    assert!(!dirs.belongs_to(&server.to_string().to_uppercase(), server));
    assert!(!dirs.belongs_to("runtime.sock", server));
}

#[test]
fn the_host_layout_names_the_runtime_s_launch_files() {
    let root = std::env::temp_dir().join("gw-uninstall-layout");
    let config = IsolationConfig {
        mode: IsolationMode::None,
        servers_root: root.join("servers"),
        backups_root: root.join("backups"),
        state_dir: root.join("state"),
        runtime_dir: root.join("run"),
        secret_dir: root.join("launch"),
        woven_root: root.join("woven"),
        shim_source: root.join("shim"),
    };
    let paths = UninstallPaths::for_host(&config);
    assert_eq!(paths.servers_root, config.servers_root);
    let expected = if cfg!(windows) {
        vec![
            LaunchFiles::new(config.windows_launch_dir(), ".json"),
            LaunchFiles::new(root.join("woven").join("logs").join("shim"), ".log"),
        ]
    } else {
        vec![
            LaunchFiles::new(root.join("run"), ""),
            LaunchFiles::new(root.join("launch"), ".secret"),
        ]
    };
    assert_eq!(paths.launch_files, expected);
    assert!(
        paths
            .launch_files
            .iter()
            .all(|f| !f.dir.starts_with(&config.backups_root)),
        "backups are never touched"
    );
}
