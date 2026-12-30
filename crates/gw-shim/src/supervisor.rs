//! One launch from start to exit record: start the game, own its stdio, connect to Woven,
//! handle stop requests and shutdown signals, write `last-exit.json` and report the exit.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use gw_common::paths::Confined;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};
use zeroize::Zeroizing;

use crate::console_log::Console;
use crate::ipc_client::{self, Backoff, ClientConfig, Control};
use crate::last_exit::{FILE_NAME as LAST_EXIT_FILE, LastExit};
use crate::protocol::{ExitReason, ExitReport, ProtocolPolicy, Stream};
use crate::spec::LaunchSpec;
use crate::stdio::{pump_output, stdin_writer};
use crate::stop::{StopAction, StopCause, StopState, run_before, run_stop_spec};

/// How long the shim waits for the game's output to drain after it exits.
const OUTPUT_DRAIN: Duration = Duration::from_secs(2);
/// How long the shim waits for Woven to acknowledge the exit before it exits itself.
const EXIT_ACK_WAIT: Duration = Duration::from_secs(3);

/// How the launch ended for the shim's own exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimOutcome {
    /// The game ran and its exit is recorded (exit code 0, whatever the game's code).
    Recorded,
    /// The game could not be started; the failure is recorded (exit code 2).
    SpawnFailed,
}

/// Options of a launch besides the spec.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Protocol versions to speak.
    pub policy: ProtocolPolicy,
    /// Re-dial delays.
    pub backoff: Backoff,
}

/// Unix seconds now.
fn now_secs() -> i64 {
    crate::console_log::now_ms() / 1000
}

/// Runs one launch to the end.
pub async fn run(
    spec: LaunchSpec,
    secret: Zeroizing<Vec<u8>>,
    options: Options,
) -> anyhow::Result<ShimOutcome> {
    // The nested job must hold the shim before the game starts, so the game joins it.
    #[cfg(windows)]
    crate::ffi_windows::kill_on_close_job_for_self()
        .context("cannot create the kill-on-close job")?;
    // The game gets its own pipes; it must not also hold the shim's stdio.
    #[cfg(windows)]
    if let Err(error) = crate::ffi_windows::stop_inheriting_std_handles() {
        tracing::warn!(%error, "cannot stop the game inheriting the shim's stdio");
    }

    let mut shutdown = shutdown_signals().context("cannot listen for shutdown signals")?;
    let state_dir = spec.state_dir();
    let console = Arc::new(
        Console::open(&state_dir, spec.launch_id, spec.log)
            .with_context(|| format!("cannot open the console log in {}", state_dir.display()))?,
    );
    let state = Confined::open_root(&state_dir)
        .with_context(|| format!("cannot open {}", state_dir.display()))?;

    let (control_tx, mut control) = mpsc::channel(64);
    let client = ipc_client::spawn(
        ClientConfig {
            endpoint: spec.ipc_endpoint.clone(),
            server_id: spec.ipc_id(),
            launch_id: spec.launch_id,
            secret: Arc::new(secret),
            policy: options.policy,
            shim_version: crate::SHIM_VERSION.to_owned(),
            backoff: options.backoff,
        },
        Arc::clone(&console),
        control_tx,
    );

    let mut child = match game_command(&spec).spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::error!(%error, program = %spec.program.display(), "cannot start the game");
            console.push(
                Stream::Err,
                format!("gw-shim: cannot start {}: {error}", spec.program.display()),
            );
            let report = ExitReport {
                code: None,
                signal: None,
                at: now_secs(),
                reason: ExitReason::SpawnFailed,
                last_seq: console.last_seq(),
            };
            record_exit(&state, &spec, &report)?;
            client.report_exit(report, EXIT_ACK_WAIT).await;
            client.abort();
            return Ok(ShimOutcome::SpawnFailed);
        }
    };
    let game_pid = child.id();
    tracing::info!(pid = game_pid, "game started");

    let mut pumps = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        pumps.push(tokio::spawn(pump_output(
            stdout,
            Stream::Out,
            Arc::clone(&console),
        )));
    }
    if let Some(stderr) = child.stderr.take() {
        pumps.push(tokio::spawn(pump_output(
            stderr,
            Stream::Err,
            Arc::clone(&console),
        )));
    }
    let stdin_pipe = child.stdin.take().context("the game has no stdin pipe")?;
    // Held until the shim exits, so the game never reads end-of-file from Woven's absence.
    let (stdin, stdin_task) = stdin_writer(stdin_pipe);

    let mut stop = StopState::default();
    let mut deadline: Option<Instant> = None;
    // When the stop command follows the ones before it.
    let mut stop_command: Option<Instant> = None;
    let graceful = Duration::from_secs(u64::from(spec.stop.graceful_timeout_secs));
    let status = loop {
        let action = tokio::select! {
            status = child.wait() => break status,
            Some(request) = control.recv() => match request {
                Control::Stdin(line) => {
                    if let Err(error) = stdin.send(&line) {
                        tracing::warn!(%error, "dropping a stdin line from Woven");
                    }
                    StopAction::None
                }
                Control::Stop(mode) => stop.request(StopCause::Woven(mode)),
            },
            Some(()) = shutdown.recv() => {
                tracing::info!("shutdown requested; running the stop spec");
                stop.request(StopCause::Shutdown)
            }
            () = sleep_until(stop_command.unwrap_or_else(Instant::now)), if stop_command.is_some() => {
                stop_command = None;
                run_stop_spec(&spec.stop, game_pid, &stdin);
                StopAction::None
            }
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                tracing::warn!("the game did not stop within the graceful timeout; killing it");
                deadline = None;
                stop.timed_out()
            }
        };
        match action {
            StopAction::None => {}
            StopAction::Graceful => {
                deadline = Some(Instant::now() + graceful);
                match run_before(&spec.stop, &stdin) {
                    Some(wait) => stop_command = Some(Instant::now() + wait),
                    None => run_stop_spec(&spec.stop, game_pid, &stdin),
                }
            }
            StopAction::Kill => {
                stop_command = None;
                if let Err(error) = crate::platform::kill_game(&mut child) {
                    tracing::warn!(%error, "cannot kill the game");
                }
            }
        }
    };
    let status = status.context("cannot wait for the game")?;
    for pump in pumps {
        let _ = timeout(OUTPUT_DRAIN, pump).await;
    }
    let (code, signal) = crate::platform::exit_parts(status);
    let report = ExitReport {
        code,
        signal,
        at: now_secs(),
        reason: stop.exit_reason(),
        last_seq: console.last_seq(),
    };
    tracing::info!(
        ?code,
        ?signal,
        reason = report.reason.as_str(),
        "game exited"
    );
    record_exit(&state, &spec, &report)?;
    if !client.report_exit(report, EXIT_ACK_WAIT).await {
        tracing::info!(
            "Woven did not acknowledge the exit; it reads last-exit.json when it attaches"
        );
    }
    client.abort();
    drop(stdin);
    let _ = timeout(Duration::from_secs(1), stdin_task).await;
    Ok(ShimOutcome::Recorded)
}

fn game_command(spec: &LaunchSpec) -> Command {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    for name in &spec.inherit_env {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.envs(&spec.env);
    crate::platform::own_process_group(&mut command);
    command
}

fn record_exit(state: &Confined, spec: &LaunchSpec, report: &ExitReport) -> anyhow::Result<()> {
    let record = LastExit::new(spec.ipc_id(), spec.launch_id, report);
    gw_common::atomic::write(state, LAST_EXIT_FILE, &record.to_json())
        .context("cannot write last-exit.json")
}

/// Shutdown requests from the OS: SIGTERM and SIGINT on Linux; console break, close and
/// shutdown events (and Ctrl+C) on Windows.
fn shutdown_signals() -> std::io::Result<mpsc::Receiver<()>> {
    let (tx, rx) = mpsc::channel(4);
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        for kind in [SignalKind::terminate(), SignalKind::interrupt()] {
            let mut listener = signal(kind)?;
            let tx = tx.clone();
            tokio::spawn(async move {
                while listener.recv().await.is_some() {
                    let _ = tx.try_send(());
                }
            });
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let mut c = windows::ctrl_c()?;
        let mut brk = windows::ctrl_break()?;
        let mut close = windows::ctrl_close()?;
        let mut shutdown = windows::ctrl_shutdown()?;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(()) = c.recv() => {}
                    Some(()) = brk.recv() => {}
                    Some(()) = close.recv() => {}
                    Some(()) = shutdown.recv() => {}
                    else => break,
                }
                let _ = tx.try_send(());
            }
        });
    }
    Ok(rx)
}
