//! End-to-end tests of the shim binary with the test game and Woven's IPC server.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::{Duration, Instant};

use gw_shim::protocol::{ExitReason, StopMode};
use gw_shim::spec::{StopSignal, StopSpec};
use gw_woven::runtime::ipc_server::ShimEvent;
use support::{Launch, alive, stop_signal, stop_stdin, wait_until};

const LONG: Duration = Duration::from_secs(15);
/// The re-attach threshold from docs/dev/adr/0003: Woven start to every shim attached.
const REATTACH_THRESHOLD: Duration = Duration::from_millis(2000);

fn line_count(text: &str) -> usize {
    text.lines().filter(|l| !l.starts_with('#')).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_game_survives_woven_restarts_and_missed_lines_replay_in_order() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(&["--tick-ms", "20"], stop_stdin("stop", 10)));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(
        woven.handle.wait_attached(launch.server, LONG).await,
        "shim never attached"
    );
    assert!(wait_until(LONG, || woven.sink.lines().len() >= 10).await);
    let game = woven.sink.game_pid().expect("ready line");
    shim.game_pids.push(game);
    woven.stop().await;
    let stored = launch
        .state
        .runtime
        .get(&launch.server.to_string())
        .await
        .unwrap()
        .unwrap();
    assert!(
        stored.console_seq >= 10,
        "position not stored: {}",
        stored.console_seq
    );

    // Woven is down: the game keeps running, output keeps reaching the log, stdin stays open.
    let before = line_count(&launch.console_text());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let after = line_count(&launch.console_text());
    assert!(
        after > before + 20,
        "log did not grow while Woven was down: {before} -> {after}"
    );
    assert!(shim.running());
    assert!(alive(game));
    assert!(
        !launch.stdin_eof(),
        "the game saw stdin EOF while Woven was down"
    );

    // A new Woven attaches within the threshold and gets every missed line, in order.
    let woven = launch.start_woven();
    assert!(
        woven
            .handle
            .wait_attached(launch.server, REATTACH_THRESHOLD)
            .await,
        "re-attach took longer than {REATTACH_THRESHOLD:?}"
    );
    let started = woven.started;
    assert!(started.elapsed() < LONG);
    assert!(wait_until(LONG, || woven.sink.lines().len() > after - before).await);
    let lines = woven.sink.lines();
    let first = u64::try_from(stored.console_seq).unwrap() + 1;
    assert_eq!(
        lines[0].seq, first,
        "replay did not start after the stored position"
    );
    assert!(
        lines.windows(2).all(|w| w[1].seq == w[0].seq + 1),
        "lines out of order or missing"
    );
    assert!(
        !woven
            .sink
            .events()
            .iter()
            .any(|e| matches!(e, ShimEvent::Gap { .. }))
    );

    // stdin still reaches the game, and a graceful stop runs the stop command.
    woven
        .handle
        .send_stdin(launch.server, "echo after restart")
        .await
        .unwrap();
    assert!(woven.wait_line("echo after restart", LONG).await);
    woven
        .handle
        .request_stop(launch.server, StopMode::Graceful)
        .await
        .unwrap();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    let exited = woven.sink.events().into_iter().find_map(|e| match e {
        ShimEvent::Exited(report) => Some(report),
        _ => None,
    });
    let exited = exited.expect("Woven did not get the exit report");
    assert_eq!(exited.reason, ExitReason::Stop);
    assert_eq!(exited.code, Some(0));
    let record = launch.last_exit().expect("last-exit.json");
    assert!(record.belongs_to(launch.server, launch.launch));
    assert_eq!(record.reason, ExitReason::Stop);
    assert_eq!(record.last_seq, exited.last_seq);
    assert_eq!(launch.stop_count(), vec!["stdin".to_owned()]);
    assert!(!launch.stdin_eof());
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_exits_while_woven_is_down_leaves_last_exit_json() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(
        &["--exit-after-ms", "300", "--exit-code", "7"],
        stop_signal(5),
    ));
    let mut shim = launch.start_shim();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    let record = launch.last_exit().expect("last-exit.json");
    assert!(record.belongs_to(launch.server, launch.launch));
    assert_eq!(record.code, Some(7));
    assert_eq!(record.reason, ExitReason::Exited);
    assert!(record.last_seq >= 2);
    let log = launch.console_text();
    assert!(log.contains("ready pid="), "{log}");
    assert!(log.contains("exiting with 7"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_signal_runs_the_stdin_stop_spec_once() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(&[], stop_stdin("stop", 10)));
    let mut shim = launch.start_shim();
    assert!(wait_until(LONG, || launch.game_pid_from_log().is_some()).await);
    shim.game_pids.push(launch.game_pid_from_log().unwrap());
    shim.shutdown_signal();
    shim.shutdown_signal();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    assert_eq!(launch.stop_count(), vec!["stdin".to_owned()]);
    let record = launch.last_exit().expect("last-exit.json");
    assert_eq!(record.reason, ExitReason::Shutdown);
    assert_eq!(record.code, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_signal_runs_the_signal_stop_spec_once() {
    for (signal, on_linux) in [
        (StopSignal::Sigterm, "signal term"),
        (StopSignal::Sigint, "signal int"),
    ] {
        let launch = Launch::new().await;
        let stop = StopSpec {
            signal,
            ..stop_signal(10)
        };
        launch.write_spec(&launch.spec(&[], stop));
        let mut shim = launch.start_shim();
        assert!(wait_until(LONG, || launch.game_pid_from_log().is_some()).await);
        shim.game_pids.push(launch.game_pid_from_log().unwrap());
        shim.shutdown_signal();
        assert_eq!(shim.wait_exit(LONG).await, Some(0));
        let expected = if cfg!(windows) {
            "ctrl_break"
        } else {
            on_linux
        };
        assert_eq!(launch.stop_count(), vec![expected.to_owned()]);
        let record = launch.last_exit().expect("last-exit.json");
        assert_eq!(record.reason, ExitReason::Shutdown);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_graceful_stop_from_woven_signals_the_game_group() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(&[], stop_signal(10)));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(woven.handle.wait_attached(launch.server, LONG).await);
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    shim.game_pids.push(woven.sink.game_pid().unwrap());
    woven
        .handle
        .request_stop(launch.server, StopMode::Graceful)
        .await
        .unwrap();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    // SIGTERM to the process group on Linux, CTRL_BREAK_EVENT on Windows.
    let expected = if cfg!(windows) {
        "ctrl_break"
    } else {
        "signal term"
    };
    assert_eq!(launch.stop_count(), vec![expected.to_owned()]);
    let record = launch.last_exit().unwrap();
    assert_eq!((record.reason, record.code), (ExitReason::Stop, Some(0)));
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_ignoring_the_stop_command_is_killed_after_the_graceful_timeout() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(&[], stop_stdin("ignored", 1)));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(woven.handle.wait_attached(launch.server, LONG).await);
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    let game = woven.sink.game_pid().unwrap();
    shim.game_pids.push(game);
    let asked = Instant::now();
    woven
        .handle
        .request_stop(launch.server, StopMode::Graceful)
        .await
        .unwrap();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    let waited = asked.elapsed();
    assert!(
        waited >= Duration::from_millis(900),
        "killed before the timeout: {waited:?}"
    );
    assert!(woven.sink.has_line("unknown ignored"));
    let record = launch.last_exit().unwrap();
    assert_eq!(record.reason, ExitReason::Stop);
    assert_ne!(record.code, Some(0));
    assert_eq!(launch.stop_count(), Vec::<String>::new());
    assert!(wait_until(LONG, || !alive(game)).await);
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_request_kills_at_once() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(&[], stop_stdin("stop", 60)));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(woven.handle.wait_attached(launch.server, LONG).await);
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    shim.game_pids.push(woven.sink.game_pid().unwrap());
    woven
        .handle
        .request_stop(launch.server, StopMode::Kill)
        .await
        .unwrap();
    assert_eq!(shim.wait_exit(Duration::from_secs(10)).await, Some(0));
    let record = launch.last_exit().unwrap();
    assert_eq!(record.reason, ExitReason::Killed);
    assert_eq!(launch.stop_count(), Vec::<String>::new());
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_cannot_start_is_recorded() {
    let launch = Launch::new().await;
    let mut spec = launch.spec(&[], stop_signal(5));
    spec.program = launch.dir.join("missing-game");
    launch.write_spec(&spec);
    let mut shim = launch.start_shim();
    assert_eq!(shim.wait_exit(LONG).await, Some(2));
    let record = launch.last_exit().unwrap();
    assert_eq!(record.reason, ExitReason::SpawnFailed);
    assert_eq!(record.code, None);
    assert!(launch.console_text().contains("gw-shim: cannot start"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spec_for_another_server_is_refused() {
    let launch = Launch::new().await;
    let mut spec = launch.spec(&[], stop_signal(5));
    spec.server_id = uuid::Uuid::new_v4();
    launch.write_spec(&spec);
    let mut shim = launch.start_shim();
    assert_eq!(shim.wait_exit(LONG).await, Some(1));
    assert!(launch.last_exit().is_none());
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn killing_the_shim_kills_the_game_tree_through_the_nested_job() {
    let launch = Launch::new().await;
    launch.write_spec(&launch.spec(&[], stop_stdin("stop", 10)));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(woven.handle.wait_attached(launch.server, LONG).await);
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    let game = woven.sink.game_pid().unwrap();
    woven
        .handle
        .send_stdin(launch.server, "spawn-child")
        .await
        .unwrap();
    let child_of = |w: &support::Woven| {
        w.sink
            .lines()
            .iter()
            .find_map(|l| l.text.strip_prefix("child pid=")?.parse::<u32>().ok())
    };
    assert!(wait_until(LONG, || child_of(&woven).is_some()).await);
    let grandchild = child_of(&woven).unwrap();
    assert!(alive(game) && alive(grandchild));
    shim.kill();
    assert!(
        wait_until(Duration::from_secs(10), || !alive(game)
            && !alive(grandchild))
        .await,
        "the game tree outlived its shim"
    );
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_shim_version_is_placed_while_a_game_runs_from_the_old_one() {
    use std::collections::HashSet;

    use gw_shim::placement::VersionedShims;

    let launch = Launch::new().await;
    let shims = VersionedShims::new(launch.dir.join("shim"), "gw-shim-copy.exe");
    let old = shims
        .ensure(std::path::Path::new(support::SHIM), "0.1.0")
        .unwrap();
    launch.write_spec(&launch.spec(&[], stop_stdin("stop", 10)));
    let woven = launch.start_woven();
    let mut shim = support::ShimProcess::spawn_from(&launch, &old);
    launch.register(&shim).await;
    assert!(woven.handle.wait_attached(launch.server, LONG).await);
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    shim.game_pids.push(woven.sink.game_pid().unwrap());

    // A Woven update brings a new shim; the running server keeps its version.
    let new = shims
        .ensure(std::path::Path::new(support::SHIM), "0.2.0")
        .unwrap();
    assert_ne!(old, new);
    let in_use: HashSet<String> = ["0.1.0".to_owned(), "0.2.0".to_owned()].into();
    assert_eq!(shims.prune(&in_use).unwrap(), Vec::<String>::new());
    assert!(old.exists());
    woven
        .handle
        .send_stdin(launch.server, "echo still here")
        .await
        .unwrap();
    assert!(woven.wait_line("echo still here", LONG).await);

    woven
        .handle
        .request_stop(launch.server, StopMode::Graceful)
        .await
        .unwrap();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    let only_new: HashSet<String> = ["0.2.0".to_owned()].into();
    assert!(
        wait_until(LONG, || shims.prune(&only_new).is_ok_and(|_| !old.exists())).await,
        "the old version was not removed once no server used it"
    );
    assert!(new.exists());
    woven.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_commands_before_the_stop_command_arrive_first_and_leave_time() {
    let launch = Launch::new().await;
    let stop = StopSpec {
        before: vec!["echo saved".to_owned(), "echo flushed".to_owned()],
        wait_secs: 1,
        ..stop_stdin("stop", 20)
    };
    launch.write_spec(&launch.spec(&[], stop));
    let woven = launch.start_woven();
    let mut shim = launch.start_shim();
    launch.register(&shim).await;
    assert!(woven.handle.wait_attached(launch.server, LONG).await);
    assert!(wait_until(LONG, || woven.sink.game_pid().is_some()).await);
    shim.game_pids.push(woven.sink.game_pid().unwrap());
    let asked = std::time::Instant::now();
    woven
        .handle
        .request_stop(launch.server, StopMode::Graceful)
        .await
        .unwrap();
    assert_eq!(shim.wait_exit(LONG).await, Some(0));
    assert!(asked.elapsed() >= Duration::from_secs(1));
    let lines = woven.sink.lines();
    let at = |text: &str| lines.iter().position(|line| line.text.contains(text));
    let (saved, flushed) = (at("saved").unwrap(), at("flushed").unwrap());
    assert!(saved < flushed, "{lines:?}");
    assert_eq!(launch.stop_count(), vec!["stdin".to_owned()]);
    assert_eq!(launch.last_exit().unwrap().reason, ExitReason::Stop);
    woven.stop().await;
}
