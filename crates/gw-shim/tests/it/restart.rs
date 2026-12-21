//! The shim surviving a real Woven process restart: one test process starts the shim and exits
//! without stopping it, a second process attaches to it. The steps are ignored tests run one by
//! one with `GW_SHIM_RESTART_DIR` naming a fresh directory both processes share, in the order
//! `restart::restart_step_1_launch_then_exit`, `restart::restart_step_2_attach_and_stop`
//! (docs/dev/woven.md has the commands). Run the test binary directly rather than through
//! `cargo test`: on Windows cargo puts the tests in a job that kills the shim when cargo exits.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gw_shim::protocol::{ExitReason, StopMode};
use gw_woven::keystore::Principal;
use gw_woven::runtime::ipc_auth::PeerLookup;
use gw_woven::state::StateStore;
use serde::{Deserialize, Serialize};
use support::{Launch, Woven, alive, stop_stdin, wait_until};
use uuid::Uuid;

const LONG: Duration = Duration::from_secs(20);
/// The re-attach threshold from docs/dev/adr/0003.
const REATTACH_THRESHOLD: Duration = Duration::from_millis(2000);
const STATE_FILE: &str = "restart-state.json";

#[derive(Debug, Serialize, Deserialize)]
struct Handover {
    server: Uuid,
    launch: Uuid,
    endpoint: String,
    server_dir: PathBuf,
    shim_pid: u32,
    game_pid: u32,
    last_seq: u64,
}

fn shared_dir() -> PathBuf {
    PathBuf::from(
        std::env::var_os("GW_SHIM_RESTART_DIR").expect("set GW_SHIM_RESTART_DIR to a directory"),
    )
}

fn lookup(server: Uuid) -> Arc<dyn PeerLookup> {
    if cfg!(windows) {
        Arc::new(gw_woven::runtime::ipc_auth::OsPeerLookup)
    } else {
        Arc::new(support::FixedUnit(support::unit_of(server)))
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "step 1 of the two-process restart check (GW_SHIM_RESTART_DIR, run the test binary directly)"]
async fn restart_step_1_launch_then_exit() {
    let dir = shared_dir();
    assert!(
        !dir.join(STATE_FILE).exists(),
        "{} is not a fresh directory",
        dir.display()
    );
    // The shim outlives this process, so it must not inherit the harness's output pipe.
    #[cfg(windows)]
    gw_shim::ffi_windows::stop_inheriting_std_handles().unwrap();
    let launch = Launch::persistent(&dir).await;
    launch.write_spec(&launch.spec(&["--tick-ms", "50"], stop_stdin("stop", 10)));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(
        woven.handle.wait_attached(launch.server, LONG).await,
        "shim never attached"
    );
    assert!(wait_until(LONG, || woven.sink.lines().len() >= 10).await);
    let game_pid = woven.sink.game_pid().unwrap();
    shim.game_pids.push(game_pid);
    let handover = Handover {
        server: launch.server,
        launch: launch.launch,
        endpoint: launch.endpoint.clone(),
        server_dir: launch.server_dir.clone(),
        shim_pid: shim.pid(),
        game_pid,
        last_seq: woven.sink.lines().last().unwrap().seq,
    };
    std::fs::write(
        dir.join(STATE_FILE),
        serde_json::to_vec_pretty(&handover).unwrap(),
    )
    .unwrap();
    woven.stop().await;
    shim.release();
    println!(
        "launched shim pid {} game pid {}; this process now exits",
        handover.shim_pid, handover.game_pid
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "step 2 of the two-process restart check (GW_SHIM_RESTART_DIR, run the test binary directly)"]
async fn restart_step_2_attach_and_stop() {
    let dir = shared_dir();
    let handover: Handover =
        serde_json::from_slice(&std::fs::read(dir.join(STATE_FILE)).unwrap()).unwrap();
    assert!(
        alive(handover.shim_pid),
        "the shim did not survive the first process"
    );
    assert!(
        alive(handover.game_pid),
        "the game did not survive the first process"
    );
    let state = StateStore::open(&dir.join("state"), Principal::CurrentUser)
        .await
        .unwrap();
    let stored = state
        .runtime
        .get(&handover.server.to_string())
        .await
        .unwrap()
        .expect("runtime record");

    let woven = Woven::serve(&handover.endpoint, &state, lookup(handover.server), None);
    let started = Instant::now();
    assert!(
        woven
            .handle
            .wait_attached(handover.server, REATTACH_THRESHOLD)
            .await,
        "re-attach took longer than {REATTACH_THRESHOLD:?}"
    );
    println!("re-attached in {} ms", started.elapsed().as_millis());
    assert!(
        wait_until(LONG, || {
            woven
                .sink
                .lines()
                .last()
                .is_some_and(|l| l.seq > handover.last_seq + 5)
        })
        .await
    );
    let lines = woven.sink.lines();
    assert_eq!(lines[0].seq, u64::try_from(stored.console_seq).unwrap() + 1);
    assert!(
        lines.windows(2).all(|w| w[1].seq == w[0].seq + 1),
        "lines out of order"
    );
    assert!(
        !handover.server_dir.join("stdin-eof").exists(),
        "the game saw stdin EOF"
    );

    woven
        .handle
        .send_stdin(handover.server, "echo second woven")
        .await
        .unwrap();
    assert!(woven.wait_line("echo second woven", LONG).await);
    woven
        .handle
        .request_stop(handover.server, StopMode::Graceful)
        .await
        .unwrap();
    assert!(
        wait_until(LONG, || !alive(handover.shim_pid)
            && !alive(handover.game_pid))
        .await,
        "the shim or the game kept running after the stop"
    );
    let bytes = std::fs::read(
        handover
            .server_dir
            .join(".gameweaver")
            .join("last-exit.json"),
    )
    .unwrap();
    let record = gw_shim::last_exit::LastExit::parse(&bytes).unwrap();
    assert!(record.belongs_to(handover.server, handover.launch));
    assert_eq!((record.reason, record.code), (ExitReason::Stop, Some(0)));
    woven.stop().await;
    println!("PASS the shim survived a Woven process restart");
}

/// Holds a Woven pipe whose DACL grants `GW_SHIM_GAME_SID` the game access, until the check
/// script creates `pipe.done` (or two minutes pass). `pipe.ready` holds the pipe name.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "pipe access check across accounts (GW_SHIM_RESTART_DIR, GW_SHIM_GAME_SID)"]
async fn pipe_acl_hold() {
    use gw_woven::runtime::ipc_server::IpcServerConfig;

    let dir = shared_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let game_sid = std::env::var("GW_SHIM_GAME_SID").expect("set GW_SHIM_GAME_SID");
    let state = StateStore::open(&dir.join("pipe-state"), Principal::CurrentUser)
        .await
        .unwrap();
    let name = format!(r"\\.\pipe\gw-shim-acl-{}", Uuid::new_v4());
    let mut config = IpcServerConfig::new(name.clone());
    config.game_sid = Some(game_sid);
    let woven = Woven::serve_config(config, &state, lookup(Uuid::nil()));
    std::fs::write(dir.join("pipe.ready"), &name).unwrap();
    let done = dir.join("pipe.done");
    let finished = wait_until(Duration::from_secs(120), || done.exists()).await;
    woven.stop().await;
    assert!(finished, "the check script never finished");
}
