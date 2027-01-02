//! Command-line interface.

use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use clap::{Args, Parser, Subcommand};

use crate::config::{ConfigSource, WovenConfig};
use crate::conn::client::{self, ConnState, StatusRecord};
use crate::conn::enroll::{Enrollment, Token, TokenSource};
use crate::conn::tls::Validity;
use crate::conn::{Identity, ListenerHttp, format_utc, renew, tls, unix_secs};
use crate::keystore::{Keystore, KeystoreStatus, Principal};
use crate::paths::WovenPaths;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Parts of TLS error texts that a certificate's dates cause: our own verification of a
/// certificate, and the alert of a server that refuses the client certificate.
const TLS_TIME_ERRORS: [&str; 5] = [
    "certificate expired",
    "certificate not valid yet",
    "invalid peer certificate: Expired",
    "invalid peer certificate: NotValidYet",
    "CertificateExpired",
];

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
    /// Enroll this host with a server using a one-time token from the server.
    Enroll(EnrollArgs),
    /// Print the version.
    Version,
    /// Serve one `SteamCMD` run on stdin and stdout; the program of `gw-steam@.service`
    /// (Linux), never run by hand.
    #[command(hide = true)]
    SteamTask,
    /// Write or unpack one backup archive for Woven, request on stdin and answer on stdout;
    /// started by Woven, never run by hand.
    #[command(hide = true)]
    BackupTask,
}

/// Arguments of `enroll`.
#[derive(Debug, Clone, Args)]
pub struct EnrollArgs {
    /// The server from the enrollment command, `https://host:port`.
    #[arg(long, value_name = "URL")]
    pub server: String,
    /// The one-time token. --token-file or standard input keep it out of the shell history.
    #[arg(long, value_parser = Token::from_arg, conflicts_with = "token_file")]
    pub token: Option<Token>,
    /// Read the token from this file; `-` reads standard input. Without --token or
    /// --token-file the token is read from standard input.
    #[arg(long, value_name = "PATH")]
    pub token_file: Option<PathBuf>,
    /// SHA-256 fingerprint of the server's Woven CA, from the enrollment command.
    #[arg(long = "ca-sha256", value_name = "FINGERPRINT")]
    pub ca_sha256: String,
    /// Replace this host's existing identity; the old host stays on the server until removed.
    #[arg(long)]
    pub force: bool,
    /// Config and state locations.
    #[command(flatten)]
    pub location: LocationArgs,
}

impl LocationArgs {
    /// Whose account identity files belong to: the current user for a development state dir,
    /// otherwise the Woven service.
    pub fn principal(&self) -> Principal {
        if self.state_dir.is_some() {
            Principal::CurrentUser
        } else {
            Principal::WovenService
        }
    }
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
    /// Windows: lay out the game account's directories and store the account passwords read
    /// from standard input (game, then `SteamCMD` account); run elevated by the installer before
    /// `install`.
    Prepare,
    /// Windows: create the folder updates are staged in and set its permissions; run elevated by
    /// the installer on every upgrade.
    PrepareUpdates,
}

/// Run `command`.
pub fn execute(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Run(args) => crate::service::run(&args),
        Command::Service { action } => crate::service::manage(action),
        Command::Diagnose(location) => diagnose(&location),
        Command::Enroll(args) => enroll(args),
        Command::Version => {
            println!("gw-woven {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        #[cfg(unix)]
        Command::SteamTask => crate::steamcmd::relay::main(),
        #[cfg(not(unix))]
        Command::SteamTask => anyhow::bail!("steam-task runs only in gw-steam@.service on Linux"),
        Command::BackupTask => crate::backup::task_main(),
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

/// Judges certificate dates and TLS failures by the host clock, which may itself be wrong.
struct ClockCheck {
    now: SystemTime,
}

impl ClockCheck {
    fn hint(&self) -> String {
        let command = if cfg!(windows) {
            "w32tm /query /status"
        } else {
            "timedatectl status"
        };
        format!(
            "the host clock may be wrong (it reads {}); check it with `{command}`",
            format_utc(unix_secs(self.now))
        )
    }

    /// `error`, followed by the hint when certificate dates caused it.
    fn explain(&self, error: String) -> String {
        if TLS_TIME_ERRORS.iter().any(|part| error.contains(part)) {
            format!("{error}; {}", self.hint())
        } else {
            error
        }
    }

    /// Whether the client certificate is inside its validity window.
    fn certificate(&self, validity: &Validity) -> Result<String, String> {
        let until = format_utc(unix_secs(validity.not_after));
        if self.now < validity.not_before {
            Err(format!(
                "not valid before {}; {}",
                format_utc(unix_secs(validity.not_before)),
                self.hint()
            ))
        } else if self.now < validity.not_after {
            Ok(format!(
                "valid until {until}; renewal due from {}",
                format_utc(unix_secs(renew::due_at(validity)))
            ))
        } else {
            Err(format!(
                "expired {until}; {}; if the clock is right, enroll the host again with a new token",
                self.hint()
            ))
        }
    }
}

/// `diagnose`: paths, configuration, identity protection and server reachability. Prints
/// fingerprints and paths only; key material is never read into the output.
fn diagnose(location: &LocationArgs) -> anyhow::Result<()> {
    let mut report = Report::default();
    let clock = ClockCheck {
        now: SystemTime::now(),
    };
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

    let keystore = Keystore::new(paths.identity_dir(), location.principal());
    let status = keystore
        .as_ref()
        .map_err(ToString::to_string)
        .and_then(|store| store.status().map_err(|error| error.to_string()));
    report.check(
        "identity",
        status.clone().map(|status| match status {
            KeystoreStatus::Enrolled => "enrolled; files are protected".to_owned(),
            KeystoreStatus::NotEnrolled => "not enrolled".to_owned(),
        }),
    );

    match (&keystore, status) {
        (Ok(store), Ok(KeystoreStatus::Enrolled)) => match Identity::load(store) {
            Ok(identity) => diagnose_identity(&mut report, &identity, config.as_ref(), &clock),
            Err(error) => {
                report.check("client certificate", Err(clock.explain(error.to_string())));
            }
        },
        _ => match config.as_ref().and_then(|c| c.server_url.as_deref()) {
            Some(url) => report.check("server reachable", probe(url)),
            None => Report::line(
                "server reachable",
                "skipped - not enrolled and server_url not set",
            ),
        },
    }
    diagnose_connection(
        &mut report,
        &paths.state_dir.join(client::STATUS_FILE_NAME),
        &clock,
    );

    if report.failures > 0 {
        bail!("{} check(s) failed", report.failures);
    }
    Ok(())
}

/// The enrolled server, the certificate's validity and whether the server accepts it.
fn diagnose_identity(
    report: &mut Report,
    identity: &Identity,
    config: Option<&WovenConfig>,
    clock: &ClockCheck,
) {
    Report::line("enrolled server", &identity.server.server_url);
    Report::line("host id", &identity.server.host_id);
    if let Some(configured) = config.and_then(|c| c.server_url.as_deref())
        && configured.trim_end_matches('/') != identity.server.server_url
    {
        Report::line(
            "note",
            "woven.toml server_url differs from the enrolled server; Woven uses the enrolled server",
        );
    }
    report.check("client certificate", clock.certificate(&identity.validity));
    report.check(
        "server accepts this host",
        probe_identity(identity).map_err(|error| clock.explain(error)),
    );
}

/// TLS with the stored bundle and client certificate, then a request the listener answers
/// with 401 when it refuses the certificate. No session is opened, so a running service
/// keeps its connection.
fn probe_identity(identity: &Identity) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start a runtime: {e}"))?;
    let server = identity.server.url().map_err(|e| e.to_string())?;
    let config = identity.client_config().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let started = Instant::now();
        tls::connect(&server, Arc::new(config.clone()), CONNECT_TIMEOUT)
            .await
            .map_err(|e| e.to_string())?;
        let handshake = started.elapsed().as_millis();
        let http = ListenerHttp::new(&server, config).map_err(|e| e.to_string())?;
        match http.status_of(gw_protocol::listener::WS_PATH).await {
            Ok(401) => Err(
                "the server refused the client certificate (401); the host may have been removed"
                    .to_owned(),
            ),
            Ok(503) => Err("the server cannot check hosts right now (503)".to_owned()),
            Ok(_) => Ok(format!(
                "TLS 1.3 to {} in {handshake} ms; server trusted and certificate accepted",
                server.authority()
            )),
            Err(error) => Err(error.to_string()),
        }
    })
}

/// The state the service last recorded for its connection.
fn diagnose_connection(report: &mut Report, status_file: &Path, clock: &ClockCheck) {
    let Some(record) = StatusRecord::read(status_file) else {
        Report::line(
            "connection",
            "no state recorded; the service has not run since enrollment",
        );
        return;
    };
    let since = format_utc(record.at);
    let result = match record.state {
        ConnState::Connected {
            session,
            server_version,
            heartbeat_secs,
        } => Ok(format!(
            "connected since {since} (session {session}, server {server_version}, heartbeat every {heartbeat_secs} s)"
        )),
        ConnState::Waiting {
            attempt, reason, ..
        } => Err(format!(
            "not connected since {since}: {reason} (attempt {attempt})"
        )),
        ConnState::UpdateRequired {
            min_version,
            retry_secs,
        } => Err(format!(
            "the server requires Woven {min_version} or later; update this host (retrying every {} min)",
            retry_secs / 60
        )),
        ConnState::Revoked => Err(format!(
            "the server revoked this host at {since}; enroll it again with a new token"
        )),
        ConnState::Starting | ConnState::Connecting { .. } => {
            Ok(format!("connecting since {since}"))
        }
        ConnState::Stopped => Ok(format!("service stopped at {since}")),
    };
    report.check("connection", result.map_err(|error| clock.explain(error)));
}

/// `enroll`: read the token, enroll over the pinned CA and store the identity.
fn enroll(args: EnrollArgs) -> anyhow::Result<()> {
    let paths = WovenPaths::resolve(
        args.location.config.clone(),
        args.location.state_dir.clone(),
    )?;
    let keystore = Keystore::new(paths.identity_dir(), args.location.principal())?;
    let enrollment = Enrollment::new(&args.server, &args.ca_sha256, args.force)?;
    let source = match (args.token, args.token_file) {
        (Some(token), _) => TokenSource::Arg(token),
        (None, Some(path)) if path.as_os_str() == "-" => TokenSource::Stdin,
        (None, Some(path)) => TokenSource::File(path),
        (None, None) => TokenSource::Stdin,
    };
    let token = source.read()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let server = runtime.block_on(enrollment.run(&keystore, token))?;
    println!(
        "Enrolled as host {} with {}",
        server.host_id, server.server_url
    );
    println!("Identity stored in {}", keystore.dir().display());
    println!(
        "A running Woven service connects within a few seconds; otherwise start it with `gw-woven service start`."
    );
    Ok(())
}

/// Resolve the server host and open a TCP connection to it; used before enrollment, when no
/// identity is there to check TLS with.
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
    use std::time::UNIX_EPOCH;

    use clap::CommandFactory;
    use rustls::pki_types::UnixTime;
    use rustls::{CertificateError, Error as TlsFailure};

    use super::*;

    /// 2027-01-15 08:00:00 UTC.
    const NOW_SECS: u64 = 1_800_000_000;
    const DAY: Duration = Duration::from_hours(24);
    const HINT: &str = "the host clock may be wrong (it reads 2027-01-15 08:00:00 UTC)";

    fn clock() -> ClockCheck {
        ClockCheck {
            now: UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        }
    }

    #[test]
    fn certificate_outside_its_dates_points_at_the_clock() {
        let clock = clock();
        let window = |not_before, not_after| Validity {
            not_before,
            not_after,
        };
        let valid = clock.certificate(&window(clock.now - DAY, clock.now + DAY));
        assert!(valid.is_ok_and(|text| !text.contains("clock")));

        for validity in [
            window(clock.now + DAY, clock.now + DAY * 90),
            window(clock.now - DAY * 90, clock.now - DAY),
        ] {
            let text = clock.certificate(&validity).err().unwrap_or_default();
            assert!(text.contains(HINT), "{text}");
        }
    }

    #[test]
    fn only_tls_time_failures_get_the_clock_hint() {
        let clock = clock();
        let at = |secs| UnixTime::since_unix_epoch(Duration::from_secs(secs));
        for error in [
            CertificateError::Expired,
            CertificateError::NotValidYet,
            CertificateError::ExpiredContext {
                time: at(NOW_SECS),
                not_after: at(NOW_SECS - 1),
            },
            CertificateError::NotValidYetContext {
                time: at(NOW_SECS),
                not_before: at(NOW_SECS + 1),
            },
        ] {
            let text = clock.explain(TlsFailure::InvalidCertificate(error).to_string());
            assert!(text.contains(HINT), "{text}");
        }
        let alert = TlsFailure::AlertReceived(rustls::AlertDescription::CertificateExpired);
        assert!(clock.explain(alert.to_string()).contains(HINT));

        let other = TlsFailure::InvalidCertificate(CertificateError::UnknownIssuer).to_string();
        assert_eq!(clock.explain(other.clone()), other);
    }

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
    fn enroll_takes_the_server_command_shape() {
        let fp = "ab".repeat(32);
        let cli = Cli::try_parse_from([
            "gw-woven",
            "enroll",
            "--server",
            "https://gw.example.test:7443",
            "--token",
            "not-checked-by-clap",
            "--ca-sha256",
            &fp,
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        let Command::Enroll(args) = cli.command else {
            panic!("expected enroll");
        };
        assert_eq!(args.server, "https://gw.example.test:7443");
        assert!(args.token.is_some() && !args.force);
        assert!(!format!("{args:?}").contains("not-checked-by-clap"));

        let cli = Cli::try_parse_from([
            "gw-woven",
            "enroll",
            "--server",
            "https://gw.example.test:7443",
            "--token-file",
            "-",
            "--ca-sha256",
            &fp,
            "--force",
        ])
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            cli.command,
            Command::Enroll(EnrollArgs { force: true, .. })
        ));
        assert!(
            Cli::try_parse_from([
                "gw-woven",
                "enroll",
                "--server",
                "https://x.test",
                "--token",
                "a",
                "--token-file",
                "f",
                "--ca-sha256",
                &fp,
            ])
            .is_err()
        );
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
