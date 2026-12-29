//! Error type shared by the pool, migrations, transactions and repositories.

/// Failure of a database operation.
///
/// Messages never contain connection URLs or credentials.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// A unique, check or foreign key constraint rejected the write (HTTP 409).
    #[error("conflicting write rejected by a database constraint")]
    Conflict,
    /// A versioned update matched no row at the expected version (HTTP 412).
    #[error("the row changed since it was read")]
    VersionConflict,
    /// A game would lose a system that hosts of its servers run (HTTP 409).
    #[error("the game has servers on {0} hosts")]
    SystemInUse(&'static str),
    /// The default profile of a game that a catalog manages cannot be written here (HTTP 409).
    #[error("the game is linked to a catalog")]
    GameLinked,
    /// The addressed row does not exist.
    #[error("row not found")]
    NotFound,
    /// The database carries a migration this binary does not know.
    #[error(
        "the database schema is newer than this server (unknown migration {version}); upgrade the server or restore a matching database"
    )]
    SchemaNewer {
        /// Version of the unknown migration.
        version: i64,
    },
    /// The database was created by a release whose schema this binary cannot upgrade: a
    /// migration it records differs from the embedded one. Nothing was changed.
    #[error(
        "the database was created by an earlier version of Gameweaver that cannot be upgraded; a fresh installation with a new database is needed, and this database was left unchanged"
    )]
    SchemaReplaced {
        /// Version of the first migration that differs.
        version: i64,
    },
    /// A migration could not be applied.
    #[error("database migration failed: {0}")]
    Migration(String),
    /// The connection settings are invalid.
    #[error("invalid database configuration: {0}")]
    Config(String),
    /// Any other driver error.
    #[error("database error: {0}")]
    Sqlx(#[source] sqlx::Error),
}

impl From<sqlx::Error> for DbError {
    fn from(error: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &error
            && (db.is_unique_violation()
                || db.is_check_violation()
                || db.is_foreign_key_violation())
        {
            return Self::Conflict;
        }
        if matches!(error, sqlx::Error::RowNotFound) {
            return Self::NotFound;
        }
        Self::Sqlx(error)
    }
}

impl From<sqlx::migrate::MigrateError> for DbError {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        match error {
            sqlx::migrate::MigrateError::VersionMissing(version) => Self::SchemaNewer { version },
            sqlx::migrate::MigrateError::VersionMismatch(version) => {
                Self::SchemaReplaced { version }
            }
            other => Self::Migration(other.to_string()),
        }
    }
}

impl DbError {
    /// Map the rows affected by a `WHERE id = ? AND version = ?` update to a result.
    ///
    /// Zero rows means another writer bumped the version first (or the row is gone);
    /// callers that must tell the two apart look the row up afterward.
    pub fn expect_version_match(rows_affected: u64) -> Result<(), Self> {
        if rows_affected == 0 {
            Err(Self::VersionConflict)
        } else {
            Ok(())
        }
    }
}
