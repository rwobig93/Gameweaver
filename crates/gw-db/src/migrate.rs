//! Per-dialect migrations embedded in the binary.

use sqlx::AssertSqlSafe;
use sqlx::migrate::Migrator;

use crate::error::DbError;
use crate::pool::{Db, validate_schema_name};

static SQLITE: Migrator = sqlx::migrate!("migrations/sqlite");
static POSTGRES: Migrator = sqlx::migrate!("migrations/postgres");

impl Db {
    /// Apply pending migrations; applying twice is a no-op.
    ///
    /// Fails with [`DbError::SchemaNewer`] when the database records a migration this
    /// binary does not embed, so an older server never runs on a newer schema. On
    /// PostgreSQL the schema is created first and the migrations table lives inside it.
    pub async fn migrate(&self) -> Result<(), DbError> {
        match self {
            Self::Sqlite(pools) => SQLITE.run(&pools.writer).await?,
            Self::Postgres(pools) => {
                validate_schema_name(&pools.schema)?;
                let create = format!("CREATE SCHEMA IF NOT EXISTS \"{}\"", pools.schema);
                sqlx::query(AssertSqlSafe(create))
                    .execute(&pools.pool)
                    .await?;
                POSTGRES.run(&pools.pool).await?;
            }
        }
        Ok(())
    }
}
