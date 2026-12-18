//! Connection pools for the SQLite and PostgreSQL backends.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{PgPool, SqlitePool};

use crate::error::DbError;
use crate::tx::{Tx, TxFuture, TxInner};

/// PostgreSQL schema that holds every Gameweaver object unless configured otherwise.
pub const DEFAULT_PG_SCHEMA: &str = "gameweaver";

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Settings for [`Db::connect`].
#[derive(Clone)]
pub struct DbConfig {
    /// `sqlite://<path>` or `postgres://...`; may embed a password, so it is never logged.
    pub url: String,
    /// Pooled connections: the SQLite read pool size or the PostgreSQL pool size.
    pub max_connections: u32,
    /// PostgreSQL schema owning all objects and the migrations table.
    pub pg_schema: String,
}

impl DbConfig {
    /// Settings for `url` with the default pool size and schema.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            max_connections: 10,
            pg_schema: DEFAULT_PG_SCHEMA.to_owned(),
        }
    }
}

impl fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbConfig")
            .field("url", &"<redacted>")
            .field("max_connections", &self.max_connections)
            .field("pg_schema", &self.pg_schema)
            .finish()
    }
}

/// SQLite pools: one writer connection plus a read pool.
#[derive(Debug, Clone)]
pub struct SqlitePools {
    /// Single connection that runs every write and every write transaction.
    pub writer: SqlitePool,
    /// Query-only connections for reads that run concurrently with the writer (WAL).
    pub reader: SqlitePool,
}

/// PostgreSQL pool bound to the Gameweaver schema.
#[derive(Debug, Clone)]
pub struct PgPools {
    /// Pool whose connections have `search_path` set to the schema.
    pub pool: PgPool,
    /// Validated schema name.
    pub schema: String,
}

/// Handle to the configured backend. Cheap to clone.
#[derive(Debug, Clone)]
pub enum Db {
    /// SQLite file database.
    Sqlite(SqlitePools),
    /// PostgreSQL database.
    Postgres(PgPools),
}

impl Db {
    /// Open the backend selected by the URL scheme. Does not run migrations.
    pub async fn connect(config: &DbConfig) -> Result<Self, DbError> {
        let url = config.url.as_str();
        if url.starts_with("sqlite:") {
            Self::connect_sqlite(config).await
        } else if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            Self::connect_postgres(config).await
        } else {
            Err(DbError::Config(
                "the database URL must start with sqlite:// or postgres://".to_owned(),
            ))
        }
    }

    async fn connect_sqlite(config: &DbConfig) -> Result<Self, DbError> {
        let url = config.url.to_ascii_lowercase();
        if url.contains(":memory:") || url.contains("mode=memory") {
            return Err(DbError::Config(
                "in-memory SQLite is not supported; use a file".to_owned(),
            ));
        }
        let options = SqliteConnectOptions::from_str(&config.url)
            .map_err(|_| DbError::Config("the SQLite URL is invalid".to_owned()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(SQLITE_BUSY_TIMEOUT)
            .foreign_keys(true);

        prepare_sqlite_file(options.get_filename())?;

        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await?;
        let reader = SqlitePoolOptions::new()
            .max_connections(config.max_connections.max(1))
            .connect_with(options.pragma("query_only", "ON"))
            .await?;
        Ok(Self::Sqlite(SqlitePools { writer, reader }))
    }

    async fn connect_postgres(config: &DbConfig) -> Result<Self, DbError> {
        validate_schema_name(&config.pg_schema)?;
        let mut options = PgConnectOptions::from_str(&config.url)
            .map_err(|_| DbError::Config("the PostgreSQL URL is invalid".to_owned()))?;

        if config.url.to_ascii_lowercase().contains("sslmode=") {
            if !matches!(
                options.get_ssl_mode(),
                PgSslMode::Disable
                    | PgSslMode::Require
                    | PgSslMode::VerifyCa
                    | PgSslMode::VerifyFull
            ) {
                return Err(DbError::Config(
                    "sslmode must be disable, require, verify-ca or verify-full".to_owned(),
                ));
            }
        } else {
            options = options.ssl_mode(PgSslMode::Require);
        }
        options = options.options([("search_path", config.pg_schema.as_str())]);

        let pool = PgPoolOptions::new()
            .max_connections(config.max_connections.max(1))
            .connect_with(options)
            .await?;
        Ok(Self::Postgres(PgPools {
            pool,
            schema: config.pg_schema.clone(),
        }))
    }

    /// Verify the database answers a trivial query; backs the readiness probe.
    pub async fn ping(&self) -> Result<(), DbError> {
        match self {
            Self::Sqlite(pools) => {
                sqlx::query("SELECT 1").execute(&pools.reader).await?;
            }
            Self::Postgres(pools) => {
                sqlx::query("SELECT 1").execute(&pools.pool).await?;
            }
        }
        Ok(())
    }

    /// Run `f` in one transaction and commit when it returns `Ok`.
    ///
    /// Any error rolls back every write made through the [`Tx`]. SQLite transactions start
    /// with `BEGIN IMMEDIATE` on the writer connection so a read followed by a write never
    /// fails on lock upgrade.
    ///
    /// ```ignore
    /// db.tx(|tx| Box::pin(async move { users.create_in(tx, &user).await?; Ok(()) })).await?;
    /// ```
    pub async fn tx<T, F>(&self, f: F) -> Result<T, DbError>
    where
        F: for<'t> FnOnce(&'t mut Tx) -> TxFuture<'t, T>,
    {
        let inner = match self {
            Self::Sqlite(pools) => {
                TxInner::Sqlite(pools.writer.begin_with("BEGIN IMMEDIATE").await?)
            }
            Self::Postgres(pools) => TxInner::Postgres(pools.pool.begin().await?),
        };
        let mut tx = Tx { inner };
        match f(&mut tx).await {
            Ok(value) => {
                tx.commit().await?;
                Ok(value)
            }
            Err(error) => {
                tx.rollback().await;
                Err(error)
            }
        }
    }

    /// Close every pool, waiting for connections to return.
    pub async fn close(&self) {
        match self {
            Self::Sqlite(pools) => {
                pools.reader.close().await;
                pools.writer.close().await;
            }
            Self::Postgres(pools) => pools.pool.close().await,
        }
    }
}

/// Accept only lowercase identifiers, because the schema name is interpolated into DDL
/// that cannot take bind parameters.
pub(crate) fn validate_schema_name(name: &str) -> Result<(), DbError> {
    let mut chars = name.chars();
    let valid = name.len() <= 63
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(DbError::Config(
            "the PostgreSQL schema must match [a-z_][a-z0-9_]{0,62}".to_owned(),
        ))
    }
}

/// Create the database file owner-only; SQLite gives the WAL and shared-memory files the
/// same mode. On Windows the file inherits the ACL of its directory.
fn prepare_sqlite_file(path: &std::path::Path) -> Result<(), DbError> {
    let io_error = |_| DbError::Config("the SQLite file cannot be created".to_owned());
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(io_error)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .map_err(io_error)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(io_error)?;
    }
    Ok(())
}
