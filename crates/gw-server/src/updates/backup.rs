//! `gw-server backup` and `gw-server restore`: host-local database backup and restore with
//! the same snapshot and restore code as the self-update.
//!
//! The backup is the whole database (accounts, roles, servers, runtime settings, audit log)
//! as a SQLite copy or a `pg_dump` custom archive of Gameweaver's schema, plus a metadata file
//! `<file>.json` with its SHA-256. The config file and the key-encryption key are not in it:
//! stored secrets can only be read with the same key, so back the key up separately.
//!
//! Restore needs the server stopped. It checks the hash, keeps the audit rows written since
//! the backup (re-appended and marked as carried over), signs every session out and revokes
//! again any API token revoked since the backup.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::Args;
use gw_db::Db;
use gw_db::repo::updates::{SOURCE_CLI, SqlUpdateRepo, UpdateRepo};
use gw_update::records::{DbKind, DbSnapshot};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::db_restore::{self, RestoreContext, RestoreOutcome};
use super::db_snapshot::{self, PgAccess};
use crate::audit::AuditActor;
use crate::config::ServerConfig;

/// Version of the metadata file format.
const META_SCHEMA: u32 = 1;

/// Arguments of `gw-server backup`.
#[derive(Debug, Args)]
pub struct BackupArgs {
    /// File to write; must not exist. The metadata goes to `<file>.json`.
    #[arg(long)]
    pub out: PathBuf,
    /// Config file; defaults to `GW_CONFIG` or the platform location.
    #[arg(long)]
    pub config: Option<PathBuf>,
}

/// Arguments of `gw-server restore`.
#[derive(Debug, Args)]
pub struct RestoreArgs {
    /// Backup file written by `gw-server backup`; its `<file>.json` must sit next to it.
    #[arg(long)]
    pub from: PathBuf,
    /// Confirm that the current database is replaced.
    #[arg(long)]
    pub yes: bool,
    /// Config file; defaults to `GW_CONFIG` or the platform location.
    #[arg(long)]
    pub config: Option<PathBuf>,
}

/// `<backup>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupMeta {
    /// Format version.
    pub schema: u32,
    /// `sqlite` or `postgres`.
    pub kind: DbKind,
    /// Lower-case hex SHA-256 of the backup file.
    pub sha256: String,
    /// When it was taken.
    pub taken_at: Timestamp,
    /// The newest audit row time in the backup, Unix milliseconds.
    pub audit_high_water: i64,
    /// Server version that took it.
    pub server_version: String,
    /// The newest applied migration.
    pub migration_level: Option<i64>,
    /// Reminder that the key-encryption key is not included.
    pub note: String,
}

fn meta_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".json");
    PathBuf::from(name)
}

/// Writes a backup of the database of `config` to `out`.
pub async fn backup(config: &ServerConfig, out: &Path) -> anyhow::Result<BackupMeta> {
    let out = absolute(out)?;
    let meta_file = meta_path(&out);
    if out.exists() || meta_file.exists() {
        bail!("{} or its .json already exists", out.display());
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let db = Db::connect(&crate::database::db_config(config))
        .await
        .context("cannot open the database")?;
    let result = async {
        let pg = PgAccess::new(&config.database_url(), config.updates.pg_bin_dir.clone());
        let snapshot = db_snapshot::take(&db, &out, &pg).await?;
        let level = SqlUpdateRepo::new(db.clone()).migration_level().await?;
        Ok::<_, anyhow::Error>((snapshot, level))
    }
    .await;
    db.close().await;
    let (snapshot, level) = result.context("the backup failed")?;
    let meta = BackupMeta {
        schema: META_SCHEMA,
        kind: snapshot.kind,
        sha256: snapshot.sha256,
        taken_at: snapshot.taken_at,
        audit_high_water: snapshot.audit_high_water,
        server_version: super::running_version().to_string(),
        migration_level: level,
        note:
            "The key-encryption key and the config file are not included; back them up separately"
                .into(),
    };
    write_meta(&meta_file, &meta)?;
    Ok(meta)
}

fn write_meta(path: &Path, meta: &BackupMeta) -> anyhow::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec_pretty(meta)?;
    let mut file = super::create_private_file(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}

fn absolute(path: &Path) -> anyhow::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

/// Whether something accepts connections on the server's HTTP address.
async fn server_running(config: &ServerConfig) -> bool {
    let bind = config.http.bind;
    let target = if bind.ip().is_unspecified() {
        std::net::SocketAddr::from(([127, 0, 0, 1], bind.port()))
    } else {
        bind
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::net::TcpStream::connect(target),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

/// Restores the backup at `from` into the database of `config`.
pub async fn restore(
    config: &ServerConfig,
    from: &Path,
    confirmed: bool,
) -> anyhow::Result<RestoreOutcome> {
    let from = absolute(from)?;
    let meta_file = meta_path(&from);
    let meta: BackupMeta = serde_json::from_slice(
        &std::fs::read(&meta_file)
            .with_context(|| format!("cannot read {}", meta_file.display()))?,
    )
    .with_context(|| format!("{} is not a backup metadata file", meta_file.display()))?;
    if meta.schema > META_SCHEMA {
        bail!("{} was written by a newer server", meta_file.display());
    }
    if !confirmed {
        bail!(
            "this replaces the current database with the backup of {}; run again with --yes",
            meta.taken_at
        );
    }
    if server_running(config).await {
        bail!(
            "something listens on {}; stop the server before restoring",
            config.http.bind
        );
    }
    let snapshot = DbSnapshot {
        kind: meta.kind,
        path: from.to_string_lossy().into_owned(),
        sha256: meta.sha256,
        taken_at: meta.taken_at,
        audit_high_water: meta.audit_high_water,
    };
    let pg = PgAccess::new(&config.database_url(), config.updates.pg_bin_dir.clone());
    let context = RestoreContext {
        source: SOURCE_CLI,
        actor: AuditActor::LocalCli,
        from_version: None,
        to_version: Some(meta.server_version),
    };
    let outcome = db_restore::restore(
        &crate::database::db_config(config),
        &snapshot,
        &pg,
        &context,
    )
    .await
    .context("the restore failed")?;
    if outcome.already {
        bail!("this backup was restored into this database already");
    }
    Ok(outcome)
}

/// `gw-server backup`.
pub async fn run_backup(args: BackupArgs) -> anyhow::Result<()> {
    let path = crate::cli::resolve_config_path(args.config);
    let config = ServerConfig::load(path.as_deref())?;
    let meta = backup(&config, &args.out).await?;
    println!(
        "backup written to {} (sha256 {})",
        args.out.display(),
        meta.sha256
    );
    println!("{}", meta.note);
    Ok(())
}

/// `gw-server restore`.
pub async fn run_restore(args: RestoreArgs) -> anyhow::Result<()> {
    let path = crate::cli::resolve_config_path(args.config);
    let config = ServerConfig::load(path.as_deref())?;
    let outcome = restore(&config, &args.from, args.yes).await?;
    println!("database restored from {}", args.from.display());
    println!(
        "{} audit entries written since the backup were kept; {} sessions signed out; {} API tokens revoked again",
        outcome.carried_over, outcome.sessions_revoked, outcome.tokens_revoked
    );
    if !outcome.undone.is_empty() {
        println!("account and permission changes made since the backup are undone:");
        for change in &outcome.undone {
            println!(
                "  {} {} by {}: {}",
                change.at, change.action, change.actor, change.summary
            );
        }
    }
    Ok(())
}
