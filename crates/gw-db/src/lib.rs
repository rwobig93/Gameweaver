//! Database access behind repository traits, with SQLite as the default backend and PostgreSQL as an alternative.

mod error;
mod migrate;
mod pool;
pub mod repo;
mod tx;

pub use error::DbError;
pub use migrate::postgres_migration_checksums;
pub use pool::{DEFAULT_PG_SCHEMA, Db, DbConfig, PgPools, SqlitePools};
pub use tx::{Tx, TxConn, TxFuture};

/// New time-ordered row id (`UUIDv7`), stored as TEXT in both dialects.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}
