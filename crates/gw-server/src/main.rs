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
    #[cfg(windows)]
    if let Command::Run {
        config,
        windows_service: true,
    } = &command
    {
        let config = config.clone();
        return gw_server::service::windows::run_hosted(Box::new(move |hooks| {
            block_on_runtime(run(config, hooks))
        }));
    }
    block_on_runtime(execute(command))
}

/// Runs `future` on a fresh multi-threaded runtime and stops the runtime afterward.
fn block_on_runtime<T>(
    future: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let result = runtime.block_on(future);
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
        Command::Healthcheck { url, config } => {
            gw_server::cli::healthcheck(&gw_server::cli::health_url(url, config)?).await
        }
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
        Command::IpRules { action } => gw_server::cli_ip_rules::run(action).await,
        Command::Catalog { action } => gw_server::cli_catalog::run(action),
        Command::Backup(args) => gw_server::updates::backup::run_backup(args).await,
        Command::Restore(args) => gw_server::updates::backup::run_restore(args).await,
        Command::Run {
            config,
            windows_service,
        } => {
            anyhow::ensure!(
                !windows_service,
                "--windows-service is for the Windows service manager only"
            );
            run(config, gw_server::service::HostHooks::default()).await
        }
        Command::Service { action } => gw_server::service::manage(action),
        #[cfg(feature = "demo")]
        Command::Demo { action } => gw_server::demo::run(action).await,
    }
}

/// Log a fatal startup error and turn its message into the process error.
fn fatal(context: &str, error: &dyn std::fmt::Display) -> anyhow::Error {
    tracing::error!(%error, "{context}");
    anyhow::anyhow!("{context}: {error}")
}

async fn run(
    config_path: Option<std::path::PathBuf>,
    hooks: gw_server::service::HostHooks,
) -> anyhow::Result<()> {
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

    // Before any migration: an update rollback may ask this version to restore its snapshot.
    let update_boot = gw_server::updates::self_update::prepare_boot(&config)
        .await
        .map_err(|e| fatal("cannot prepare the update state", &format!("{e:#}")))?;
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
    gw_server::catalog::profiles::register_lookup(&state, db.clone());
    let (state, settings_refresher) = match gw_server::settings::start(state).await {
        Ok(started) => started,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot load the runtime settings", &e));
        }
    };
    let ip_rules = match gw_server::http::ipfilter::start(&state).await {
        Ok(task) => task,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot load the IP rules", &format!("{e:#}")));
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
    if let Err(e) = gw_server::catalog::discovery::start(&state) {
        db.close().await;
        return Err(fatal("cannot start install discovery", &format!("{e:#}")));
    }
    let state = match gw_server::updates::start(state, update_boot).await {
        Ok(state) => state,
        Err(e) => {
            db.close().await;
            return Err(fatal(
                "cannot start the self-update service",
                &format!("{e:#}"),
            ));
        }
    };
    gw_server::servers::unusable::report(&state).await;
    let (state, scheduler) = match gw_server::jobs::start(state).await {
        Ok(started) => started,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot start the job scheduler", &e));
        }
    };
    // An upgrade or a restored backup leaves games without images.
    state.game_images.request_run();
    if let Some(settings) = &state.settings {
        gw_server::catalog::add::start_first_sync(&db, settings, &scheduler).await;
    }
    if let Some(updates) = &state.updates {
        updates
            .maintenance()
            .attach_jobs(std::sync::Arc::clone(&scheduler));
    }
    let (state, email_worker) = match gw_server::email::start(state) {
        Ok(started) => started,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot start the email service", &e));
        }
    };
    if let (Some(servers), Some(email)) = (&state.servers, &state.email) {
        let _ = servers.email.set(std::sync::Arc::clone(email));
    }
    // Stops with the shutdown token.
    drop(gw_server::hosts::offline::start(&state));
    drop(gw_server::woven::bundle::start(&state));
    let delivery_worker = match gw_server::notifications::delivery::start(&state) {
        Ok(worker) => worker,
        Err(e) => {
            db.close().await;
            return Err(fatal("cannot start the notification delivery worker", &e));
        }
    };
    let shutdown = state.shutdown.clone();
    let woven_listener = match gw_server::woven::listener::bind(state.clone()).await {
        Ok(listener) => listener,
        Err(e) => {
            shutdown.cancel();
            scheduler.join().await;
            email_worker.join().await;
            delivery_worker.join().await;
            let _ = settings_refresher.await;
            let _ = ip_rules.await;
            audit.shutdown().await;
            db.close().await;
            return Err(fatal("cannot start the Woven listener", &format!("{e:#}")));
        }
    };
    if let Some(updates) = &state.updates {
        if let Some(email) = &state.email {
            updates.attach_email(std::sync::Arc::clone(email));
        }
        updates.after_listen(state.config.http.bind);
    }
    gw_server::app::cancel_on_signal(shutdown.clone());
    hooks.link_stop(&shutdown);
    hooks.ready();
    gw_server::service::systemd::start(&shutdown);
    let result = gw_server::app::serve(state).await;
    // A serve failure leaves the token untouched; background work must still stop.
    shutdown.cancel();
    woven_listener.join().await;
    scheduler.join().await;
    tracing::info!("job scheduler stopped");
    email_worker.join().await;
    tracing::info!("email worker stopped");
    delivery_worker.join().await;
    tracing::info!("notification delivery worker stopped");
    let _ = ip_rules.await;
    let _ = settings_refresher.await;
    audit.shutdown().await;
    db.close().await;
    tracing::info!("database closed");
    result
}
