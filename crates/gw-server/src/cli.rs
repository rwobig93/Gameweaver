//! Command-line interface.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const DEFAULT_HEALTH_URL: &str = "http://127.0.0.1:8080/healthz";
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
    },
    /// Configuration tools.
    Config {
        /// The config action.
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Probe a running server and exit non-zero when it is unhealthy.
    Healthcheck {
        /// Plain-HTTP health URL to request.
        #[arg(long, default_value = DEFAULT_HEALTH_URL)]
        url: String,
    },
    /// Print the version.
    Version,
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

/// Pick the config file: an explicit path must exist, the default location is optional.
pub fn resolve_config_path(explicit: Option<PathBuf>) -> Option<PathBuf> {
    explicit.or_else(|| {
        let default = crate::config::default_config_path();
        default.exists().then_some(default)
    })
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
