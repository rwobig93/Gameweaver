//! Command-line interface.

use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::bail;
use clap::{Args, Parser, Subcommand};

use crate::config::{ConfigSource, WovenConfig};
use crate::keystore::{Keystore, KeystoreStatus, Principal};
use crate::paths::WovenPaths;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Gameweaver Woven host service.
#[derive(Debug, Parser)]
#[command(name = "gw-woven", disable_version_flag = true)]
pub struct Cli {
    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run Woven under the service manager, or in the foreground with `--console`.
    Run(RunArgs),
    /// Manage the Woven service.
    Service {
        /// The service action.
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Print the configuration, paths and connectivity checks; never prints secrets.
    Diagnose(LocationArgs),
    /// Print the version.
    Version,
}

/// Config and state locations.
#[derive(Debug, Clone, Default, Args)]
pub struct LocationArgs {
    /// Config file; defaults to the platform location.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// State directory for a development run; defaults to the platform location. Identity
    /// files in it belong to the user running Woven.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
}

/// Arguments of `run`.
#[derive(Debug, Clone, Default, Args)]
pub struct RunArgs {
    /// Run in the foreground without the service manager and log to stderr; stop with Ctrl+C.
    #[arg(long)]
    pub console: bool,
    /// Config and state locations.
    #[command(flatten)]
    pub location: LocationArgs,
}

/// Actions under `service`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum ServiceAction {
    /// Register the Windows service (Linux packages install the systemd unit).
    Install,
    /// Stop and remove the Windows service; data and identity are kept.
    Uninstall,
    /// Start the service and wait until it runs.
    Start,
    /// Stop the service and wait until it stopped.
    Stop,
    /// Show the service state.
    Status,
}

/// Run `command`.
pub fn execute(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Run(args) => crate::service::run(&args),
        Command::Service { action } => crate::service::manage(action),
        Command::Diagnose(location) => diagnose(&location),
        Command::Version => {
            println!("gw-woven {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    }
}

/// Tallies the outcome of each diagnostic check.
#[derive(Debug, Default)]
struct Report {
    failures: usize,
}

impl Report {
    fn line(label: &str, value: impl std::fmt::Display) {
        println!("{label:<30} {value}");
    }

    fn check(&mut self, label: &str, result: Result<String, String>) {
        match result {
            Ok(detail) => Self::line(label, format_args!("ok - {detail}")),
            Err(detail) => {
                self.failures += 1;
                Self::line(label, format_args!("FAIL - {detail}"));
            }
        }
    }
}

/// `diagnose`: paths, configuration, identity protection and server reachability. Prints
/// fingerprints and paths only; key material is never read into the output.
fn diagnose(location: &LocationArgs) -> anyhow::Result<()> {
    let mut report = Report::default();
    Report::line(
        "version",
        format_args!(
            "gw-woven {} ({}/{})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    let paths = WovenPaths::resolve(location.config.clone(), location.state_dir.clone())?;
    Report::line("config file", paths.config_file.display());
    Report::line("state dir", paths.state_dir.display());
    Report::line("identity dir", paths.identity_dir().display());
    match &paths.log_dir {
        Some(dir) => Report::line("log dir", dir.display()),
        None => Report::line("logs", "journald (stdout)"),
    }

    let config = match WovenConfig::load(&paths, location.config.is_some()) {
        Ok(config) => {
            let source = match &config.source {
                ConfigSource::File(_) => "loaded".to_owned(),
                ConfigSource::Defaults(_) => "file not found, using defaults".to_owned(),
            };
            report.check("configuration", Ok(source));
            Some(config)
        }
        Err(error) => {
            report.check("configuration", Err(error.to_string()));
            None
        }
    };
    if let Some(config) = &config {
        Report::line(
            "server_url",
            config.server_url.as_deref().unwrap_or("not set"),
        );
        Report::line(
            "ca_sha256",
            config.ca_sha256.as_deref().unwrap_or("not set"),
        );
        Report::line("heartbeat_secs", config.heartbeat_secs);
        Report::line("paths.servers_root", config.paths.servers_root.display());
        Report::line("paths.backups_root", config.paths.backups_root.display());
        Report::line(
            "limits.max_parallel_commands",
            config.limits.max_parallel_commands,
        );
        Report::line("log.level", &config.log.level);
    }

    let principal = if location.state_dir.is_some() {
        Principal::CurrentUser
    } else {
        Principal::WovenService
    };
    let identity = Keystore::new(paths.identity_dir(), principal)
        .and_then(|store| store.status())
        .map(|status| match status {
            KeystoreStatus::Enrolled => "enrolled; files are protected".to_owned(),
            KeystoreStatus::NotEnrolled => "not enrolled".to_owned(),
        })
        .map_err(|error| error.to_string());
    report.check("identity", identity);

    match config.as_ref().and_then(|c| c.server_url.as_deref()) {
        Some(url) => report.check("server reachable", probe(url)),
        None => Report::line("server reachable", "skipped - server_url not set"),
    }

    if report.failures > 0 {
        bail!("{} check(s) failed", report.failures);
    }
    Ok(())
}

/// Resolve the server host and open a TCP connection to it. TLS and enrolment checks belong to
/// the connection code.
fn probe(url: &str) -> Result<String, String> {
    let authority = host_port(url).ok_or_else(|| "cannot read host and port".to_owned())?;
    let addresses: Vec<SocketAddr> = authority
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {authority}: {e}"))?
        .collect();
    let mut last_error = format!("{authority} resolved to no addresses");
    for address in &addresses {
        let started = Instant::now();
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
            Ok(_) => {
                return Ok(format!(
                    "TCP connect to {address} in {} ms",
                    started.elapsed().as_millis()
                ));
            }
            Err(error) => last_error = format!("TCP connect to {address}: {error}"),
        }
    }
    Err(last_error)
}

/// `host:port` of a validated `https://` or `wss://` URL; the port defaults to 443.
fn host_port(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("wss://"))?;
    let authority = rest.split('/').next()?;
    let has_port = match authority.rfind(']') {
        Some(end) => authority[end..].contains(':'),
        None => authority.contains(':'),
    };
    Some(if has_port {
        authority.to_owned()
    } else {
        format!("{authority}:443")
    })
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn subcommands_parse() {
        let cli =
            Cli::try_parse_from(["gw-woven", "run", "--console"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            cli.command,
            Command::Run(RunArgs { console: true, .. })
        ));
        let cli = Cli::try_parse_from(["gw-woven", "service", "install"])
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            cli.command,
            Command::Service {
                action: ServiceAction::Install
            }
        ));
        assert!(Cli::try_parse_from(["gw-woven", "service", "bogus"]).is_err());
    }

    #[test]
    fn host_port_defaults_to_443() {
        assert_eq!(
            host_port("https://gw.example.test").as_deref(),
            Some("gw.example.test:443")
        );
        assert_eq!(
            host_port("wss://gw.example.test:7443/woven/v1/ws").as_deref(),
            Some("gw.example.test:7443")
        );
        assert_eq!(host_port("https://[::1]").as_deref(), Some("[::1]:443"));
        assert_eq!(
            host_port("https://[::1]:7443").as_deref(),
            Some("[::1]:7443")
        );
        assert_eq!(host_port("http://gw.example.test"), None);
    }
}
