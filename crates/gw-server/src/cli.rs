//! Command-line interface.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::config::{ServerConfig, config_dir};
use crate::crypto::{self, KekLocation, KekLocator};

const HEALTHCHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Gameweaver server.
#[derive(Debug, Parser)]
#[command(name = "gw-server", disable_version_flag = true)]
pub struct Cli {
    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the server.
    Run {
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Run under the Windows service manager; set by `service install`.
        #[arg(long, hide = true)]
        windows_service: bool,
    },
    /// Configuration tools.
    Config {
        /// The config action.
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Key-encryption key tools for secrets at rest.
    Secrets {
        /// The secrets action.
        #[command(subcommand)]
        action: SecretsAction,
    },
    /// Host-local account recovery; works without email and with the server stopped.
    Admin {
        /// The admin action.
        #[command(subcommand)]
        action: crate::cli_admin::AdminAction,
    },
    /// Host-local IP rule recovery; works while the web UI refuses your address.
    IpRules {
        /// The IP rules action.
        #[command(subcommand)]
        action: crate::cli_ip_rules::IpRulesAction,
    },
    /// Check, describe and index a catalog repository; needs no configuration or database.
    Catalog {
        /// The catalog action.
        #[command(subcommand)]
        action: crate::cli_catalog::CatalogAction,
    },
    /// Back up the database to a file; works while the server runs.
    Backup(crate::updates::backup::BackupArgs),
    /// Restore a backup written by `backup`; stop the server first.
    Restore(crate::updates::backup::RestoreArgs),
    /// Probe a running server and exit non-zero when it is unhealthy.
    Healthcheck {
        /// Plain-HTTP health URL to request; defaults to `/healthz` on the port of `http.bind`.
        #[arg(long)]
        url: Option<String>,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long, conflicts_with = "url")]
        config: Option<PathBuf>,
    },
    /// Windows service management; run from an elevated shell.
    Service {
        /// The service action.
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Seed demo data for the documentation screenshots; built only with the `demo` feature.
    #[cfg(feature = "demo")]
    Demo {
        /// The demo action.
        #[command(subcommand)]
        action: crate::demo::DemoAction,
    },
    /// Print the version.
    Version,
}

/// Actions under `service`.
#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// Register the `GameweaverServer` service, secure its directories and create the key file.
    Install {
        /// The update helper executable to register; defaults to the newest version under
        /// `UpdateHelper\bin` next to this executable.
        #[arg(long)]
        helper: Option<PathBuf>,
    },
    /// Stop and remove the service; data and configuration are kept.
    Uninstall,
    /// Start the service and wait until it runs.
    Start,
    /// Stop the service and wait until it has stopped.
    Stop,
    /// Show the service state.
    Status,
}

/// Actions under `config`.
#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Validate the configuration and exit.
    Check {
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// Actions under `secrets`.
#[derive(Debug, Subcommand)]
pub enum SecretsAction {
    /// Generate a new key-encryption key; fails if the file exists.
    InitKek {
        /// Target file; defaults to `security.kek_file`, else the default file in the config
        /// directory.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Rewrap every stored secret under a new key-encryption key. Stop the server first.
    RotateKek {
        /// File holding the new key, for example one written by `init-kek --out`.
        #[arg(long)]
        new_kek_file: PathBuf,
        /// Config file; defaults to `GW_CONFIG` or the platform location.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

/// Pick the config file: an explicit path must exist, the default location is optional.
pub fn resolve_config_path(explicit: Option<PathBuf>) -> Option<PathBuf> {
    explicit.or_else(|| {
        let default = crate::config::default_config_path();
        default.exists().then_some(default)
    })
}

/// `url`, or else the health URL of the server that the configuration describes.
pub fn health_url(url: Option<String>, config: Option<PathBuf>) -> anyhow::Result<String> {
    if let Some(url) = url {
        return Ok(url);
    }
    let path = resolve_config_path(config);
    let config = ServerConfig::load(path.as_deref())
        .context("cannot read the configuration for the port; pass --url")?;
    Ok(format!("http://{}/healthz", config.http.local_addr()))
}

/// Request `url` over plain HTTP and succeed on a 2xx status.
pub async fn healthcheck(url: &str) -> anyhow::Result<()> {
    let rest = url
        .strip_prefix("http://")
        .context("only http:// URLs are supported")?;
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_owned()), |(a, p)| (a, format!("/{p}")));
    if authority.is_empty() || authority.contains(['@', ' ']) {
        bail!("invalid health URL");
    }
    let target =
        if authority.contains(':') && !authority.starts_with('[') || authority.contains("]:") {
            authority.to_owned()
        } else {
            format!("{authority}:80")
        };
    let status = tokio::time::timeout(HEALTHCHECK_TIMEOUT, async {
        let mut stream = TcpStream::connect(&target).await?;
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut buf = [0_u8; 64];
        let mut len = 0;
        while len < 12 {
            let n = stream.read(&mut buf[len..]).await?;
            if n == 0 {
                break;
            }
            len += n;
        }
        anyhow::Ok(String::from_utf8_lossy(&buf[..len]).into_owned())
    })
    .await
    .context("health check timed out")??;
    let code = status.split(' ').nth(1).unwrap_or_default();
    if code.starts_with('2') {
        Ok(())
    } else {
        bail!("unhealthy: {}", status.lines().next().unwrap_or_default())
    }
}

/// `secrets init-kek`: write a new KEK to `out` or the location the server reads it from.
pub fn init_kek(config_file: Option<&Path>, out: Option<PathBuf>) -> anyhow::Result<()> {
    let config = ServerConfig::load(config_file)?;
    let target = out.unwrap_or_else(|| {
        KekLocator::new(&config, &config_dir(config_file))
            .generation_target()
            .to_path_buf()
    });
    let kek = crypto::kek::generate(&target)?;
    if let Some(warning) = crypto::kek::data_dir_warning(&target, &config.paths.data_dir) {
        eprintln!("warning: {warning}");
    }
    println!(
        "wrote a new key-encryption key (id {}) to {}",
        kek.id(),
        target.display()
    );
    println!(
        "back it up now and keep it apart from database backups; without it encrypted secrets cannot be recovered"
    );
    Ok(())
}

/// `secrets rotate-kek`: rewrap every secret from the current KEK to the one in `new_kek_file`.
pub async fn rotate_kek(config_file: Option<&Path>, new_kek_file: &Path) -> anyhow::Result<()> {
    let config = ServerConfig::load(config_file)?;
    let KekLocation::Found { path, .. } =
        KekLocator::new(&config, &config_dir(config_file)).locate()
    else {
        bail!("no current key-encryption key was found; nothing to rotate");
    };
    let current = Arc::new(crypto::kek::load(&path)?);
    let next = Arc::new(crypto::kek::load(new_kek_file)?);
    let db = crate::database::open(&config)
        .await
        .map_err(|e| anyhow::anyhow!("cannot open the database: {e}"))?;
    let result = crypto::rotate_kek(&db, current, Arc::clone(&next)).await;
    db.close().await;
    let count = result?;
    println!(
        "rewrapped {count} secrets; the active key-encryption key is now {}",
        next.id()
    );
    println!(
        "replace {} with {} before starting the server, and back up the new key",
        path.display(),
        new_kek_file.display()
    );
    Ok(())
}
