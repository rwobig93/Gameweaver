//! The shim under a real systemd unit (`packaging/testing/gw-game-test@.service`): survival
//! of a Woven restart, SIGTERM from the unit running the stop spec once, and the game tree
//! dying with the shim. Needs root and systemd, so the tests are ignored; run the gw-shim test
//! binary as root with `GW_SHIM_SYSTEMD_TEST=1`, `--ignored`, `--test-threads=1` and the filter
//! `systemd::` (docs/dev/woven.md has the commands). Every test removes the unit, binaries and
//! directories it created.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use gw_shim::last_exit::LastExit;
use gw_shim::protocol::{ExitReason, generate_secret};
use gw_shim::spec::LaunchSpec;
use gw_woven::keystore::Principal;
use gw_woven::runtime::ipc_auth::OsPeerLookup;
use gw_woven::state::{RuntimeKind, RuntimeRecord, StateStore, unix_now};
use support::{Woven, stop_stdin, wait_until};
use uuid::Uuid;
use zeroize::Zeroizing;

const UNIT_FILE: &str = include_str!("../../../../packaging/testing/gw-game-test@.service");
const UNIT_PATH: &str = "/etc/systemd/system/gw-game-test@.service";
const BIN_DIR: &str = "/usr/local/libexec/gw-shim-test";
const RUN_DIR: &str = "/run/gw-shim-test";
const SERVERS_DIR: &str = "/var/tmp/gw-shim-test";
const LONG: Duration = Duration::from_secs(20);

fn require_enabled() {
    assert!(
        std::env::var("GW_SHIM_SYSTEMD_TEST").as_deref() == Ok("1"),
        "set GW_SHIM_SYSTEMD_TEST=1 and run as root on a systemd host"
    );
    assert!(
        rustix::process::geteuid().is_root(),
        "the systemd tests need root"
    );
}

fn systemctl(args: &[&str]) -> String {
    let output = Command::new("systemctl").args(args).output().unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn show(unit: &str, property: &str) -> String {
    systemctl(&["show", "-p", property, "--value", unit])
}

/// `nobody`'s uid and primary gid from /etc/passwd.
fn nobody() -> (u32, u32) {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap();
    let line = passwd
        .lines()
        .find(|l| l.starts_with("nobody:"))
        .expect("no nobody user");
    let fields: Vec<&str> = line.split(':').collect();
    (fields[2].parse().unwrap(), fields[3].parse().unwrap())
}

fn mkdir(path: &Path, mode: u32, owner: Option<(u32, u32)>) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::chown(path, Some(uid), Some(gid)).unwrap();
    }
}

/// The unit, binaries and directories; removed on drop.
struct Install {
    server: Uuid,
    unit: String,
}

impl Install {
    fn new() -> Self {
        require_enabled();
        mkdir(Path::new(BIN_DIR), 0o755, None);
        for (from, name) in [
            (support::SHIM, "gw-shim"),
            (support::GAME, "gw-shim-test-game"),
        ] {
            let to = Path::new(BIN_DIR).join(name);
            std::fs::copy(from, &to).unwrap();
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(UNIT_PATH, UNIT_FILE).unwrap();
        systemctl(&["daemon-reload"]);
        let server = Uuid::new_v4();
        Self {
            server,
            unit: format!("gw-game-test@{server}.service"),
        }
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        systemctl(&["stop", &self.unit]);
        systemctl(&["reset-failed", &self.unit]);
        let _ = std::fs::remove_dir_all(Path::new(RUN_DIR).join(self.server.to_string()));
        let _ = std::fs::remove_dir_all(Path::new(SERVERS_DIR).join(self.server.to_string()));
        let _ = std::fs::remove_dir_all(Path::new(RUN_DIR).join("ipc"));
        let _ = std::fs::remove_dir(RUN_DIR);
        let _ = std::fs::remove_dir(SERVERS_DIR);
        let _ = std::fs::remove_file(UNIT_PATH);
        let _ = std::fs::remove_dir_all(BIN_DIR);
        systemctl(&["daemon-reload"]);
    }
}

struct UnitLaunch {
    _state_dir: tempfile::TempDir,
    state: StateStore,
    install: Install,
    launch: Uuid,
    endpoint: String,
    server_dir: PathBuf,
    socket_group: u32,
}

impl UnitLaunch {
    async fn new(args: &[&str]) -> Self {
        let install = Install::new();
        let (uid, gid) = nobody();
        let server = install.server;
        let run = Path::new(RUN_DIR);
        mkdir(run, 0o755, None);
        mkdir(&run.join("ipc"), 0o750, Some((0, gid)));
        let launch_dir = run.join(server.to_string());
        mkdir(&launch_dir, 0o755, None);
        let server_dir = Path::new(SERVERS_DIR).join(server.to_string());
        mkdir(Path::new(SERVERS_DIR), 0o755, None);
        mkdir(&server_dir, 0o755, Some((uid, gid)));

        let state_dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(state_dir.path(), Principal::CurrentUser)
            .await
            .unwrap();
        let launch = Uuid::new_v4();
        let secret: Zeroizing<Vec<u8>> = generate_secret().unwrap();
        let secret_path = launch_dir.join("ipc-secret");
        std::fs::write(&secret_path, secret.as_slice()).unwrap();
        std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let endpoint = run
            .join("ipc")
            .join("runtime.sock")
            .to_string_lossy()
            .into_owned();
        let spec = LaunchSpec {
            version: gw_shim::spec::SPEC_VERSION,
            server_id: server,
            launch_id: launch,
            program: Path::new(BIN_DIR).join("gw-shim-test-game"),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: server_dir.clone(),
            server_dir: server_dir.clone(),
            env: std::collections::BTreeMap::new(),
            inherit_env: Vec::new(),
            stop: stop_stdin("stop", 10),
            log: gw_shim::spec::LogLimits::default(),
            ipc_endpoint: endpoint.clone(),
            step: None,
        };
        std::fs::write(launch_dir.join("launch.json"), spec.to_json().unwrap()).unwrap();

        // Written before the unit starts, as docs/dev/adr/0003 requires; the unit identity is
        // filled in once it is active.
        let mut record = RuntimeRecord::new(
            server.to_string(),
            launch.to_string(),
            RuntimeKind::Systemd,
            unix_now(),
        );
        record.unit_name = Some(install.unit.clone());
        state
            .runtime
            .register_launch(&record, &secret)
            .await
            .unwrap();
        Self {
            _state_dir: state_dir,
            state,
            install,
            launch,
            endpoint,
            server_dir,
            socket_group: gid,
        }
    }

    fn woven(&self) -> Woven {
        Woven::serve(
            &self.endpoint,
            &self.state,
            Arc::new(OsPeerLookup),
            Some(self.socket_group),
        )
    }

    async fn start_unit(&self) -> (i64, String) {
        let unit = &self.install.unit;
        let out = Command::new("systemctl")
            .args(["start", unit])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let main_pid: i64 = show(unit, "MainPID").parse().unwrap();
        let invocation = show(unit, "InvocationID");
        assert!(main_pid > 0, "unit has no MainPID");
        self.state
            .runtime
            .set_unit_identity(&self.install.server.to_string(), &invocation, main_pid)
            .await
            .unwrap();
        (main_pid, invocation)
    }

    fn console_lines(&self) -> usize {
        std::fs::read_to_string(self.server_dir.join(".gameweaver").join("console.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn last_exit(&self) -> Option<LastExit> {
        let bytes =
            std::fs::read(self.server_dir.join(".gameweaver").join("last-exit.json")).ok()?;
        LastExit::parse(&bytes).ok()
    }

    fn stop_count(&self) -> Vec<String> {
        std::fs::read_to_string(self.server_dir.join("stop-count"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn proc_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit(')')
            .next()
            .is_some_and(|rest| !rest.trim_start().starts_with('Z'))
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs root and systemd: run as root with GW_SHIM_SYSTEMD_TEST=1"]
async fn under_systemd_the_game_survives_woven_restarts_and_sigterm_runs_the_stop_spec_once() {
    let launch = UnitLaunch::new(&["--tick-ms", "50"]).await;
    let server = launch.install.server;
    let unit = launch.install.unit.clone();
    let woven = launch.woven();
    let (main_pid, invocation) = launch.start_unit().await;
    assert!(
        woven.handle.wait_attached(server, LONG).await,
        "shim never attached"
    );
    assert!(wait_until(LONG, || woven.sink.lines().len() >= 5).await);
    woven.stop().await;

    let before = launch.console_lines();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        launch.console_lines() > before + 10,
        "log stopped while Woven was down"
    );
    assert_eq!(show(&unit, "ActiveState"), "active");
    assert_eq!(show(&unit, "MainPID"), main_pid.to_string());
    assert_eq!(show(&unit, "InvocationID"), invocation);
    assert!(!launch.server_dir.join("stdin-eof").exists());

    let woven = launch.woven();
    assert!(
        woven
            .handle
            .wait_attached(server, Duration::from_millis(2000))
            .await,
        "re-attach took longer than the 2000 ms threshold"
    );
    assert!(wait_until(LONG, || woven.sink.lines().len() >= 10).await);
    let lines = woven.sink.lines();
    assert!(lines.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    woven
        .handle
        .send_stdin(server, "echo under systemd")
        .await
        .unwrap();
    assert!(woven.wait_line("echo under systemd", LONG).await);

    // systemctl stop sends SIGTERM to the shim only (KillMode=mixed); the shim runs the stdin
    // stop command, so the game reports "stdin" and never sees SIGTERM itself.
    let out = Command::new("systemctl")
        .args(["stop", &unit])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(show(&unit, "ActiveState"), "inactive");
    assert_eq!(show(&unit, "Result"), "success");
    assert_eq!(launch.stop_count(), vec!["stdin".to_owned()]);
    let record = launch.last_exit().expect("last-exit.json");
    assert!(record.belongs_to(server, launch.launch));
    assert_eq!(record.reason, ExitReason::Shutdown);
    assert_eq!(record.code, Some(0));
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs root and systemd: run as root with GW_SHIM_SYSTEMD_TEST=1"]
async fn under_systemd_killing_the_shim_kills_the_game_tree() {
    let launch = UnitLaunch::new(&[]).await;
    let server = launch.install.server;
    let woven = launch.woven();
    let (main_pid, _) = launch.start_unit().await;
    assert!(
        woven.handle.wait_attached(server, LONG).await,
        "shim never attached"
    );
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    let game = woven.sink.game_pid().unwrap();
    woven
        .handle
        .send_stdin(server, "spawn-child")
        .await
        .unwrap();
    let child = || {
        woven
            .sink
            .lines()
            .iter()
            .find_map(|l| l.text.strip_prefix("child pid=")?.parse::<u32>().ok())
    };
    assert!(wait_until(LONG, || child().is_some()).await);
    let grandchild = child().unwrap();
    assert!(proc_alive(game) && proc_alive(grandchild));

    let pid = rustix::process::Pid::from_raw(i32::try_from(main_pid).unwrap()).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    assert!(
        wait_until(Duration::from_secs(30), || !proc_alive(game)
            && !proc_alive(grandchild))
        .await,
        "the game tree outlived its shim"
    );
    woven.stop().await;
}
