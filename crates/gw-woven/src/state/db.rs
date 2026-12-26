//! Opening one SQLite file: protected before SQLite sees it, WAL mode, a single writer
//! connection and embedded migrations.

use std::path::Path;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::migrate::{MigrateError, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

use super::StateError;
use crate::keystore::Keystore;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Migrations for `woven.db`. A rollback restores an older copy together with its migration
/// table, so a file that records an unknown migration is refused.
pub(super) fn woven_migrator() -> Migrator {
    sqlx::migrate!("migrations/woven")
}

/// Open `path` after making sure it exists as a protected file, then apply `migrator`.
///
/// A file whose recorded migrations differ from the embedded ones is closed again unchanged
/// and refused with [`StateError::Replaced`]; they are compared before a pending one runs.
///
/// One connection serves reads and writes, so every statement and transaction is serialized.
/// `synchronous=FULL` keeps a committed row across power loss as well as a process abort.
pub(super) async fn open(
    files: &Keystore,
    path: &Path,
    migrator: Migrator,
) -> Result<SqlitePool, StateError> {
    files.prepare_file(path)?;
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(BUSY_TIMEOUT)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    if let Err(error) = migrator.run(&pool).await {
        pool.close().await;
        return Err(match error {
            MigrateError::VersionMismatch(_) => StateError::Replaced {
                path: path.to_path_buf(),
            },
            other => StateError::Migrate(other),
        });
    }
    Ok(pool)
}
