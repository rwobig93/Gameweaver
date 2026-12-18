//! Test harness running a body against every available backend.
//!
//! Include it from an integration test with `#[path = "harness.rs"] mod harness;`.
//! SQLite always runs on a temporary file. PostgreSQL runs when `GW_TEST_PG_URL` is set,
//! each body in its own schema that is dropped afterwards.
#![allow(dead_code, unreachable_pub, clippy::expect_used)]

use std::future::Future;

use gw_db::{Db, DbConfig};
use sqlx::AssertSqlSafe;

/// Environment variable holding the PostgreSQL URL used by the tests.
pub const PG_URL_VAR: &str = "GW_TEST_PG_URL";

/// Backend a harness body is running on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// SQLite temporary file.
    Sqlite,
    /// PostgreSQL in a throwaway schema.
    Postgres,
}

/// A connected, migrated database for one body.
pub struct TestDb {
    /// The database handle.
    pub db: Db,
    /// Which backend `db` is.
    pub backend: Backend,
    /// PostgreSQL schema used by this body, empty on SQLite.
    pub schema: String,
    _dir: Option<tempfile::TempDir>,
}

fn pg_url() -> Option<String> {
    let url = std::env::var(PG_URL_VAR).ok().filter(|u| !u.is_empty())?;
    // The CI service has no TLS; the database layer demands an explicit opt-out.
    if url.to_ascii_lowercase().contains("sslmode=") {
        Some(url)
    } else if url.contains('?') {
        Some(format!("{url}&sslmode=disable"))
    } else {
        Some(format!("{url}?sslmode=disable"))
    }
}

impl TestDb {
    /// Fresh SQLite file, not yet migrated.
    pub async fn sqlite_unmigrated() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}", dir.path().join("gw.db").display());
        let db = Db::connect(&DbConfig::new(url))
            .await
            .expect("connect sqlite");
        Self {
            db,
            backend: Backend::Sqlite,
            schema: String::new(),
            _dir: Some(dir),
        }
    }

    /// Fresh PostgreSQL schema, not yet migrated; `None` when no PostgreSQL is configured.
    pub async fn postgres_unmigrated() -> Option<Self> {
        let url = pg_url()?;
        let schema = format!("gw_test_{}", uuid_simple());
        let mut config = DbConfig::new(url);
        config.pg_schema = schema.clone();
        let db = Db::connect(&config).await.expect("connect postgres");
        Some(Self {
            db,
            backend: Backend::Postgres,
            schema,
            _dir: None,
        })
    }

    /// Drop the per-body PostgreSQL schema and close the pools.
    pub async fn cleanup(self) {
        if let Db::Postgres(pools) = &self.db {
            let drop = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.schema);
            let _ = sqlx::query(AssertSqlSafe(drop)).execute(&pools.pool).await;
        }
        self.db.close().await;
    }
}

fn uuid_simple() -> String {
    gw_db::new_id().replace('-', "")
}

/// Run `body` on SQLite and, when configured, PostgreSQL, each on a migrated database.
pub async fn with_each_backend<F, Fut>(body: F)
where
    F: Fn(Db, Backend) -> Fut,
    Fut: Future<Output = ()>,
{
    let sqlite = TestDb::sqlite_unmigrated().await;
    sqlite.db.migrate().await.expect("migrate sqlite");
    body(sqlite.db.clone(), Backend::Sqlite).await;
    sqlite.cleanup().await;

    if let Some(pg) = TestDb::postgres_unmigrated().await {
        pg.db.migrate().await.expect("migrate postgres");
        body(pg.db.clone(), Backend::Postgres).await;
        pg.cleanup().await;
    } else {
        eprintln!("{PG_URL_VAR} is not set; skipping the PostgreSQL run");
    }
}

/// Declare a conformance suite for a repository trait.
///
/// ```ignore
/// repo_suite!(user_repo_suite, |db: gw_db::Db| async move { /* exercise the repo */ });
/// ```
/// expands to a `#[tokio::test]` that runs the body on every backend.
#[macro_export]
macro_rules! repo_suite {
    ($name:ident, $body:expr) => {
        #[tokio::test(flavor = "multi_thread")]
        async fn $name() {
            let body = $body;
            $crate::harness::with_each_backend(|db, _backend| body(db)).await;
        }
    };
}
