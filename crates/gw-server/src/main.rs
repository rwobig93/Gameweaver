//! The Gameweaver server: HTTP API, web UI hosting, authentication and orchestration of Woven hosts.

use std::time::Duration;

use anyhow::Context;
use clap::Parser;

use gw_db::repo::secrets::SqlSecretRepo;
use gw_server::cli::{Cli, Command, ConfigAction, SecretsAction};
use gw_server::config::ServerConfig;
use gw_server::crypto::{self, SecretStore};

/// How long `main` waits for runtime threads to stop after the command finished.
const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(10);

fn main() -> anyhow::Result<()> {
    let command = Cli::parse().command;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let result = runtime.block_on(execute(command));
    // Stop and join every worker and blocking thread before the process exits. aws-lc tears
    // down its per-thread random generator state at exit, and on Windows a thread still in a
    // TLS handshake at that point aborts the process (aws/aws-lc#3818).
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    result
}

async fn execute(command: Command) -> anyhow::Result<()> {
    match command {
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
        Command::Secrets { action } => match action {
            SecretsAction::InitKek { out, config } => {
                let path = gw_server::cli::resolve_config_path(config);
                gw_server::cli::init_kek(path.as_deref(), out)
            }
            SecretsAction::RotateKek {
                new_kek_file,
                config,
            } => {
                let path = gw_server::cli::resolve_config_path(config);
                gw_server::cli::rotate_kek(path.as_deref(), &new_kek_file).await
            }
        },
        Command::Admin { action } => gw_server::cli_admin::run(action).await,
        Command::Run { config } => run(config).await,
    }
}

/// Log a fatal startup error and turn its message into the process error.
fn fatal(context: &str, error: &dyn std::fmt::Display) -> anyhow::Error {
    tracing::error!(%error, "{context}");
    anyhow::anyhow!("{context}: {error}")
}

async fn run(config_path: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    let path = gw_server::cli::resolve_config_path(config_path);
    let config_dir = gw_server::config::config_dir(path.as_deref());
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

    let db = gw_server::database::open(&config)
        .await
        .map_err(|e| fatal("cannot open the database", &e))?;
    let repo = SqlSecretRepo::new(db.clone());
    let kek = match crypto::load_or_create_kek(&config, &config_dir, &repo).await {
        Ok(loaded) => loaded.kek,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot load the key-encryption key", &e));
        }
    };

    let audit = gw_server::audit::DbAuditSink::spawn(db.clone());
    let state = gw_server::app::AppState::new(config)
        .with_db(db.clone())
        .with_secrets(SecretStore::new(repo, kek));
    let state = state.with_audit(audit.clone());
    if let Err(e) = state.auth.start(&db).await {
        db.close().await;
        return Err(fatal("cannot prepare authentication", &e));
    }
    let state = match gw_server::woven::start(state).await {
        Ok(state) => state,
        Err(e) => {
            db.close().await;
            return Err(fatal(
                "cannot start the Woven certificate authority",
                &format!("{e:#}"),
            ));
        }
    };
    gw_server::catalogue::profiles::register_lookup(&state, db.clone());
    let (state, settings_refresher) = match gw_server::settings::start(state).await {
        Ok(started) => started,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot load the runtime settings", &e));
        }
    };
    let state = match gw_server::servers::start(state) {
        Ok(state) => state,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot start the game servers", &format!("{e:#}")));
        }
    };
    if let Err(e) = gw_server::mods::start(&state) {
        db.close().await;
        return Err(fatal("cannot start server mods", &format!("{e:#}")));
    }
    let (state, scheduler) = match gw_server::jobs::start(state).await {
        Ok(started) => started,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot start the job scheduler", &e));
        }
    };
    let (state, email_worker) = match gw_server::email::start(state) {
        Ok(started) => started,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot start the email service", &e));
        }
    };
    let shutdown = state.shutdown.clone();
    let woven_listener = match gw_server::woven::listener::bind(state.clone()).await {
        Ok(listener) => listener,
        Err(e) => {
            shutdown.cancel();
            scheduler.join().await;
            email_worker.join().await;
            let _ = settings_refresher.await;
            audit.shutdown().await;
            db.close().await;
            return Err(fatal("cannot start the Woven listener", &format!("{e:#}")));
        }
    };
    gw_server::app::cancel_on_signal(shutdown.clone());
    let result = gw_server::app::serve(state).await;
    // A serve failure leaves the token untouched; background work must still stop.
    shutdown.cancel();
    woven_listener.join().await;
    scheduler.join().await;
    tracing::info!("job scheduler stopped");
    email_worker.join().await;
    tracing::info!("email worker stopped");
    let _ = settings_refresher.await;
    audit.shutdown().await;
    db.close().await;
    tracing::info!("database closed");
    result
}
