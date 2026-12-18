//! The Gameweaver server: HTTP API, web UI hosting, authentication and orchestration of Woven hosts.

use anyhow::Context;
use clap::Parser;

use gw_server::cli::{Cli, Command, ConfigAction};
use gw_server::config::ServerConfig;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Version => {
            println!("gw-server {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Healthcheck { url } => gw_server::cli::healthcheck(&url).await,
        Command::Config {
            action: ConfigAction::Check { config },
        } => {
            let path = gw_server::cli::resolve_config_path(config);
            ServerConfig::load(path.as_deref())?;
            println!("configuration ok");
            Ok(())
        }
        Command::Run { config } => run(config).await,
    }
}

async fn run(config_path: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    let path = gw_server::cli::resolve_config_path(config_path);
    let mut config = ServerConfig::load(path.as_deref())?;
    if let Some(dir) = std::env::var_os("GW_WEB_DIR") {
        config.http.web_dir = Some(dir.into());
    }
    gw_server::http::tls::install_provider();
    if let Some(dir) = &config.log.dir {
        gw_server::telemetry::ensure_log_dir(dir).context("cannot create log directory")?;
    }
    let _log_guard = gw_server::telemetry::init(&config.log)?;
    for warning in config.startup_warnings() {
        tracing::warn!("{warning}");
    }
    let state = gw_server::app::AppState::new(config);
    gw_server::app::cancel_on_signal(state.shutdown.clone());
    gw_server::app::serve(state).await
}
