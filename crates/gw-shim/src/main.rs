//! `gw-shim --server <id> --spec <path>`: runs one launch of a game server for Woven.
//!
//! Exit codes: 0 when the game ran and its exit is recorded in `last-exit.json` (whatever the
//! game's own code), 2 when the game could not be started (also recorded), 1 when the shim
//! could not set up (bad arguments, spec or secret).

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context as _;
use clap::Parser;
use gw_shim::secret::SecretSource;
use gw_shim::spec::LaunchSpec;
use gw_shim::supervisor::{self, Options, ShimOutcome};
use uuid::Uuid;

/// Per-server supervisor started by the service manager for Woven.
#[derive(Debug, Parser)]
#[command(name = "gw-shim", version, about)]
struct Args {
    /// The server this shim runs; must match the spec.
    #[arg(long)]
    server: Uuid,
    /// Launch spec written by Woven.
    #[arg(long)]
    spec: PathBuf,
    /// Windows: inherited pipe handle carrying the per-launch secret.
    #[arg(long, value_name = "HANDLE")]
    secret_handle: Option<usize>,
    /// Windows: inherited handle of the per-server job, held for the shim's lifetime.
    #[arg(long, value_name = "HANDLE")]
    job_handle: Option<usize>,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("GW_SHIM_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    match run(&args) {
        Ok(ShimOutcome::Recorded) => ExitCode::SUCCESS,
        Ok(ShimOutcome::SpawnFailed) => ExitCode::from(2),
        Err(error) => {
            tracing::error!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> anyhow::Result<ShimOutcome> {
    #[cfg(windows)]
    let _job = args
        .job_handle
        .map(gw_shim::ffi_windows::keep_inherited_job_handle)
        .transpose()
        .context("cannot keep the per-server job handle")?;
    #[cfg(not(windows))]
    if args.job_handle.is_some() {
        anyhow::bail!("--job-handle is only used on Windows");
    }

    // The secret is read (and its handle closed) before the game exists.
    let secret = SecretSource::detect(args.secret_handle)?.load()?;
    let spec = LaunchSpec::load(&args.spec)
        .with_context(|| format!("cannot use the launch spec {}", args.spec.display()))?;
    if spec.server_id != args.server {
        anyhow::bail!(
            "the launch spec is for server {}, not {}",
            spec.server_id,
            args.server
        );
    }
    tracing::info!(server = %spec.server_id, launch = %spec.launch_id, "gw-shim starting");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let outcome = runtime.block_on(supervisor::run(spec, secret, Options::default()));
    // A process the game left behind can hold its output pipes open, which keeps a pipe
    // reader blocked; waiting for it would keep the shim, and with it the game's job, alive.
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    outcome
}
