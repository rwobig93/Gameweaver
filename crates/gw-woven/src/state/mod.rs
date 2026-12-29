//! Woven's durable local state in two SQLite files inside the state directory.
//!
//! - `woven.db` holds the managed servers, the outbound outbox, local secrets and settings.
//!   An update rollback snapshots and restores this file.
//! - `runtime.db` holds the records used to re-attach to running game servers, the sealed
//!   per-launch IPC secrets, the command journal, the host boot record and the reconciler's
//!   crash-loop counters. It is never
//!   restored, snapshotted or replaced, because game servers keep running while Woven is
//!   rolled back. Its schema only grows (see `runtime_db`).
//!
//! Both files are created and verified as owner-only before SQLite opens them, run in WAL
//! mode with one writer connection, and apply their embedded migrations on open. Secrets are
//! sealed with AES-256-GCM under a key kept in `identity/local.key`.

mod db;
mod journal;
mod outbox;
mod reconcile;
mod runtime;
mod runtime_db;
mod secrets;
mod servers;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::SqlitePool;

use crate::keystore::{IdentityFile, Keystore, KeystoreError, Principal};

pub use journal::{CommandJournal, JournalEntry, JournalStatus, Received};
pub use outbox::{Outbox, OutboxClass, OutboxRow};
pub use reconcile::{ReconcileRecord, ReconcileRepo};
pub use runtime::{RuntimeKind, RuntimeRecord, RuntimeRepo, StepRef};
pub use runtime_db::{HostBoot, HostBootRecord};
pub use secrets::{Sealer, SecretsRepo};
pub use servers::{
    InstalledRelease, NO_DEFINITION, ServerRecord, ServerRepo, SettingsRepo, start_profile_name,
};

/// File name of the database an update rollback restores.
pub const WOVEN_DB_FILE: &str = "woven.db";
/// File name of the database that rollbacks never touch.
pub const RUNTIME_DB_FILE: &str = "runtime.db";

/// Failure to open or use the local state.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// A file is missing, unreadable or not protected for Woven alone.
    #[error(transparent)]
    Keystore(#[from] KeystoreError),
    /// A database call failed.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// A migration failed, or the file records a migration this build does not embed.
    #[error("database migration failed: {0}")]
    Migrate(sqlx::migrate::MigrateError),
    /// The file was written by a release whose schema this build cannot upgrade: a migration
    /// it records differs from the embedded one. Nothing was changed.
    #[error(
        "{} was written by an earlier version of Woven that cannot be upgraded; a fresh installation is needed (remove Woven with its data, install it and enroll the host again), and the file was left unchanged",
        path.display()
    )]
    Replaced {
        /// The refused database file.
        path: PathBuf,
    },
    /// A stored value is malformed; the file was changed outside Woven or is corrupt.
    #[error("stored {what} is invalid: {reason}")]
    Invalid {
        /// The kind of record.
        what: &'static str,
        /// What is wrong with it.
        reason: String,
    },
    /// Sealing or opening a secret failed.
    #[error("cannot {action} secret `{name}`")]
    Secret {
        /// `seal` or `open`.
        action: &'static str,
        /// The secret name.
        name: String,
    },
    /// The local key is missing while sealed secrets exist, so they could never be opened.
    #[error("local key {} is missing but sealed secrets exist; restore it from backup", path.display())]
    KeyMissing {
        /// Where the key should be.
        path: PathBuf,
    },
    /// The local key file is not 32 bytes.
    #[error("local key has the wrong length")]
    KeyLength,
    /// The system random generator failed.
    #[error("random generator failed")]
    Random,
}

impl StateError {
    pub(crate) fn invalid(what: &'static str, reason: impl Into<String>) -> Self {
        Self::Invalid {
            what,
            reason: reason.into(),
        }
    }
}

/// Current time as Unix seconds, the unit of every stored timestamp.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Both databases and the repositories over them.
#[derive(Debug, Clone)]
pub struct StateStore {
    /// Managed servers.
    pub servers: ServerRepo,
    /// Settings key-value pairs.
    pub settings: SettingsRepo,
    /// Outbound messages waiting for the server connection.
    pub outbox: Outbox,
    /// Secrets that go with `woven.db`.
    pub local_secrets: SecretsRepo,
    /// Running game server identity records and their launch secrets.
    pub runtime: RuntimeRepo,
    /// Received commands and their results.
    pub journal: CommandJournal,
    /// Host boot record.
    pub host_boot: HostBoot,
    /// Crash-loop counters and holds of the reconciler.
    pub reconcile: ReconcileRepo,
    /// Files Woven placed for each installed mod.
    pub mods: crate::mods::ModRecords,
    woven_pool: SqlitePool,
    runtime_pool: SqlitePool,
}

impl StateStore {
    /// Open (creating and migrating when missing) both databases in `state_dir`.
    ///
    /// Fails when a database file or the local key can be read by anyone other than Woven's
    /// account, or when a database holds a schema this build does not know or cannot upgrade.
    pub async fn open(state_dir: &Path, principal: Principal) -> Result<Self, StateError> {
        let files = Keystore::new(state_dir.to_path_buf(), principal)?;
        let woven_pool =
            db::open(&files, &state_dir.join(WOVEN_DB_FILE), db::woven_migrator()).await?;
        let runtime_pool = db::open(
            &files,
            &state_dir.join(RUNTIME_DB_FILE),
            runtime_db::migrator(),
        )
        .await?;

        let identity = Keystore::new(state_dir.join("identity"), principal)?;
        let key_path = identity.path(IdentityFile::LocalKey);
        if identity.read(IdentityFile::LocalKey)?.is_none()
            && secrets::any_sealed_secrets(&woven_pool, &runtime_pool).await?
        {
            return Err(StateError::KeyMissing { path: key_path });
        }
        let sealer = Arc::new(Sealer::load_or_create(&identity)?);

        Ok(Self {
            servers: ServerRepo::new(woven_pool.clone()),
            settings: SettingsRepo::new(woven_pool.clone()),
            outbox: Outbox::new(woven_pool.clone()),
            local_secrets: SecretsRepo::new(
                woven_pool.clone(),
                Arc::clone(&sealer),
                secrets::SecretScope::Local,
            ),
            runtime: RuntimeRepo::new(runtime_pool.clone(), sealer),
            journal: CommandJournal::new(runtime_pool.clone()),
            host_boot: HostBoot::new(runtime_pool.clone()),
            reconcile: ReconcileRepo::new(runtime_pool.clone()),
            mods: crate::mods::ModRecords::new(woven_pool.clone()),
            woven_pool,
            runtime_pool,
        })
    }

    /// Fold the write-ahead log of `woven.db` into the main file so copying that one file
    /// yields a complete snapshot.
    pub async fn checkpoint_woven(&self) -> Result<(), StateError> {
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.woven_pool)
            .await?;
        Ok(())
    }

    /// Write a consistent copy of `woven.db` (never `runtime.db`) to the new file `dest`
    /// with `VACUUM INTO`, for an update rollback to restore.
    pub async fn snapshot_woven(&self, dest: &Path) -> Result<(), StateError> {
        let dest = dest
            .to_str()
            .ok_or_else(|| StateError::invalid("snapshot path", "not valid UTF-8"))?;
        sqlx::query("VACUUM INTO ?")
            .bind(dest)
            .execute(&self.woven_pool)
            .await?;
        Ok(())
    }

    /// Close both databases, checkpointing their logs.
    pub async fn close(self) {
        self.woven_pool.close().await;
        self.runtime_pool.close().await;
    }
}

#[cfg(test)]
mod tests;
