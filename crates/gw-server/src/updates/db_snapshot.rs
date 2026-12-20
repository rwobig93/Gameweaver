//! Database snapshots: the pre-update snapshot a rollback restores, and the file
//! `gw-server backup` writes.
//!
//! - SQLite: `VACUUM INTO` a new 0600 file, a consistent copy taken through the server's own
//!   writer connection.
//! - PostgreSQL: `pg_dump --format=custom` of Gameweaver's schema only, with the trusted
//!   client tools ([`super::pg_tools`]); other schemas and objects in the database are never
//!   read or written.
//!
//! Snapshots contain sealed secrets but never the key-encryption key.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_db::Db;
use gw_db::repo::updates::{SqlUpdateRepo, UpdateRepo};
use gw_update::records::{DbKind, DbSnapshot};
use jiff::Timestamp;

use super::pg_tools::{self, PgConnection, PgToolProblem, PgTools};

/// Longest a `pg_dump` or `pg_restore` may run.
pub const PG_TOOL_TIMEOUT: Duration = Duration::from_hours(4);
/// Prefix of snapshot files in the spool.
pub const SNAPSHOT_PREFIX: &str = "db-snapshot-";

/// Why a snapshot failed.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The PostgreSQL client tools are missing, untrusted or too old.
    #[error("the PostgreSQL client tools cannot be used: {}", .0.reason)]
    Tools(PgToolProblem),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] gw_db::DbError),
    /// A file could not be written or read.
    #[error("{0}")]
    Io(String),
    /// A tool run failed.
    #[error("{0}")]
    Tool(String),
}

/// What a snapshot needs to reach PostgreSQL besides the open pool.
#[derive(Debug, Clone, Default)]
pub struct PgAccess {
    /// The connection from `database.url`.
    pub connection: Option<PgConnection>,
    /// `updates.pg_bin_dir` from the boot config.
    pub bin_dir: Option<PathBuf>,
}

impl PgAccess {
    /// Access for `database_url` and `bin_dir`.
    pub fn new(database_url: &str, bin_dir: Option<PathBuf>) -> Self {
        Self {
            connection: PgConnection::from_url(database_url),
            bin_dir,
        }
    }

    /// Trusted tools at least as new as the server behind `db`.
    pub async fn tools(&self, db: &Db) -> Result<PgTools, SnapshotError> {
        let facts = SqlUpdateRepo::new(db.clone()).pg_facts().await?;
        let required = facts.map(|f| pg_tools::server_major(f.server_version_num));
        let bin_dir = self.bin_dir.clone();
        tokio::task::spawn_blocking(move || pg_tools::find(bin_dir.as_deref(), required))
            .await
            .map_err(|e| SnapshotError::Io(e.to_string()))?
            .map_err(SnapshotError::Tools)
    }
}

/// The engine of `db`.
pub fn kind_of(db: &Db) -> DbKind {
    match db {
        Db::Sqlite(_) => DbKind::Sqlite,
        Db::Postgres(_) => DbKind::Postgres,
    }
}

/// The audit high-water mark of `db`: the newest audit row time in Unix milliseconds.
pub async fn audit_high_water(db: &Db) -> Result<i64, SnapshotError> {
    let newest = SqlUpdateRepo::new(db.clone()).newest_audit_at().await?;
    Ok(newest
        .and_then(|at| at.parse::<Timestamp>().ok())
        .map_or(0, Timestamp::as_millisecond))
}

/// Lower-case hex SHA-256 of `path`.
pub fn sha256_file(path: &Path) -> Result<String, SnapshotError> {
    let file = std::fs::File::open(path).map_err(|e| SnapshotError::Io(e.to_string()))?;
    Ok(digest_reader(file, HashAlgorithm::Sha256)
        .map_err(|e| SnapshotError::Io(e.to_string()))?
        .to_hex())
}

/// Writes a snapshot of `db` to `path` (which must not exist) and describes it.
pub async fn take(db: &Db, path: &Path, pg: &PgAccess) -> Result<DbSnapshot, SnapshotError> {
    let high_water = audit_high_water(db).await?;
    let taken_at = Timestamp::now();
    let io = |e: std::io::Error| SnapshotError::Io(format!("{}: {e}", path.display()));
    match db {
        Db::Sqlite(_) => {
            drop(super::create_private_file(path).map_err(io)?);
            let target = path.to_string_lossy().into_owned();
            if let Err(error) = SqlUpdateRepo::new(db.clone()).vacuum_into(&target).await {
                let _ = std::fs::remove_file(path);
                return Err(error.into());
            }
        }
        Db::Postgres(pools) => {
            let tools = pg.tools(db).await?;
            let connection = pg
                .connection
                .clone()
                .ok_or_else(|| SnapshotError::Io("database.url is not a PostgreSQL URL".into()))?;
            drop(super::create_private_file(path).map_err(io)?);
            let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
            let args = vec![
                "--format=custom".to_owned(),
                "--no-password".to_owned(),
                format!("--schema={}", pools.schema),
                format!("--file={}", path.display()),
            ];
            let program = tools.pg_dump.clone();
            let result = tokio::task::spawn_blocking(move || {
                connection.with_env(&dir, |env| {
                    pg_tools::run(&program, &args, env, PG_TOOL_TIMEOUT)
                })
            })
            .await
            .map_err(|e| SnapshotError::Io(e.to_string()))?;
            if let Err(error) = result {
                let _ = std::fs::remove_file(path);
                return Err(SnapshotError::Tool(error));
            }
        }
    }
    let sha256 = {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || sha256_file(&path))
            .await
            .map_err(|e| SnapshotError::Io(e.to_string()))??
    };
    Ok(DbSnapshot {
        kind: kind_of(db),
        path: path.to_string_lossy().into_owned(),
        sha256,
        taken_at,
        audit_high_water: high_water,
    })
}

/// The file name of the pre-update snapshot for `to`.
pub fn snapshot_name(kind: DbKind, to: &gw_update::Version) -> String {
    let ext = match kind {
        DbKind::Sqlite => "sqlite3",
        DbKind::Postgres => "pgdump",
    };
    format!(
        "{SNAPSHOT_PREFIX}{to}-{}.{ext}",
        Timestamp::now().as_second()
    )
}

/// Deletes the oldest snapshots in `dir` so at most `keep` remain, never `current`.
pub fn prune(dir: &Path, keep: usize, current: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut snapshots: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name().to_string_lossy().starts_with(SNAPSHOT_PREFIX)
                && e.file_type().is_ok_and(|t| t.is_file())
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    snapshots.sort();
    let excess = snapshots.len().saturating_sub(keep.max(1));
    for (_, path) in snapshots.into_iter().take(excess) {
        if current.is_some_and(|c| c == path) {
            continue;
        }
        if let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!(%error, path = %path.display(), "cannot delete an old database snapshot");
        }
    }
}
