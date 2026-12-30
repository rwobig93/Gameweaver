//! Databases as an earlier version left them, for tests of a single migration.
#![allow(clippy::expect_used)]

use gw_db::Db;
use sqlx::AssertSqlSafe;

use crate::harness::{Backend, TestDb};

/// Apply the migrations up to the version `last` to an empty database.
pub async fn migrate_until(test: &TestDb, last: i64) {
    let dir = match test.backend {
        Backend::Sqlite => "migrations/sqlite",
        Backend::Postgres => "migrations/postgres",
    };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut migrator = sqlx::migrate::Migrator::new(path).await.expect("migrator");
    let before: Vec<_> = migrator
        .iter()
        .filter(|m| m.version <= last)
        .cloned()
        .collect();
    migrator.migrations = before.into();
    match &test.db {
        Db::Sqlite(p) => migrator.run(&p.writer).await.expect("old migrations"),
        Db::Postgres(p) => {
            let create = format!("CREATE SCHEMA \"{}\"", p.schema);
            sqlx::query(AssertSqlSafe(create))
                .execute(&p.pool)
                .await
                .expect("schema");
            migrator.run(&p.pool).await.expect("old migrations");
        }
    }
}

/// Run `sql` with text parameters.
pub async fn run(db: &Db, sql: &str, binds: &[&str]) -> Result<(), sqlx::Error> {
    macro_rules! on {
        ($pool:expr) => {{
            let mut query = sqlx::query(AssertSqlSafe(sql.to_owned()));
            for bind in binds {
                query = query.bind(*bind);
            }
            query.execute($pool).await.map(|_| ())
        }};
    }
    match db {
        Db::Sqlite(p) => on!(&p.writer),
        Db::Postgres(p) => on!(&p.pool),
    }
}
