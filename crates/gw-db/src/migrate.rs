//! Per-dialect migrations embedded in the binary.

use sqlx::AssertSqlSafe;
use sqlx::migrate::Migrator;

use crate::error::DbError;
use crate::pool::{Db, validate_schema_name};

static SQLITE: Migrator = sqlx::migrate!("migrations/sqlite");
static POSTGRES: Migrator = sqlx::migrate!("migrations/postgres");

/// Version and SHA-384 checksum of every embedded PostgreSQL migration, in order.
///
/// Identifies the schema [`Db::migrate`] produces, for example to name a migrated copy
/// that must never outlive a change to any migration.
pub fn postgres_migration_checksums() -> impl Iterator<Item = (i64, &'static [u8])> {
    POSTGRES.iter().map(|m| (m.version, m.checksum.as_ref()))
}

impl Db {
    /// Apply pending migrations; applying twice is a no-op.
    ///
    /// Fails with [`DbError::SchemaNewer`] when the database records a migration this
    /// binary does not embed, so an older server never runs on a newer schema, and with
    /// [`DbError::SchemaReplaced`] when a recorded migration differs from the embedded one.
    /// Recorded migrations are compared before the first pending one runs. On
    /// PostgreSQL the schema is created first and the migrations table lives inside it.
    pub async fn migrate(&self) -> Result<(), DbError> {
        match self {
            Self::Sqlite(pools) => SQLITE.run(&pools.writer).await?,
            Self::Postgres(pools) => {
                validate_schema_name(&pools.schema)?;
                // CREATE SCHEMA IF NOT EXISTS checks the database CREATE privilege even
                // when the schema exists, so look it up first and keep least privilege.
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)",
                )
                .bind(&pools.schema)
                .fetch_one(&pools.pool)
                .await?;
                if !exists {
                    let create = format!("CREATE SCHEMA IF NOT EXISTS \"{}\"", pools.schema);
                    sqlx::query(AssertSqlSafe(create))
                        .execute(&pools.pool)
                        .await?;
                }
                POSTGRES.run(&pools.pool).await?;
            }
        }
        Ok(())
    }
}
