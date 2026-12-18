//! Behaviour of the database layer on every available backend.
#![allow(clippy::expect_used)]

#[path = "harness.rs"]
mod harness;

use gw_db::{Db, DbError, TxConn};
use harness::{Backend, TestDb, with_each_backend};
use sqlx::AssertSqlSafe;

async fn exec(db: &Db, sql: &'static str) {
    match db {
        Db::Sqlite(p) => sqlx::query(sql).execute(&p.writer).await.map(|_| ()),
        Db::Postgres(p) => sqlx::query(sql).execute(&p.pool).await.map(|_| ()),
    }
    .expect("exec");
}

async fn count(db: &Db, table: &'static str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    match db {
        Db::Sqlite(p) => {
            sqlx::query_scalar(AssertSqlSafe(sql))
                .fetch_one(&p.writer)
                .await
        }
        Db::Postgres(p) => {
            sqlx::query_scalar(AssertSqlSafe(sql))
                .fetch_one(&p.pool)
                .await
        }
    }
    .expect("count")
}

async fn insert_in(tx: &mut gw_db::Tx, table: &'static str, id: i64) -> Result<(), DbError> {
    let sql = format!("INSERT INTO {table} (id) VALUES (?)");
    match tx.conn() {
        TxConn::Sqlite(c) => {
            sqlx::query(AssertSqlSafe(sql)).bind(id).execute(c).await?;
        }
        TxConn::Postgres(c) => {
            let sql = sql.replace('?', "$1");
            sqlx::query(AssertSqlSafe(sql)).bind(id).execute(c).await?;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_creates_schema_meta_and_is_idempotent() {
    with_each_backend(|db, _| async move {
        assert_eq!(count(&db, "schema_meta").await, 0);
        db.migrate().await.expect("second run is a no-op");
        assert_eq!(count(&db, "schema_meta").await, 0);
        db.ping().await.expect("ping");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn future_migration_is_refused() {
    with_each_backend(|db, _| async move {
        let sqlite_stamp = "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (99999999999999, 'future', TRUE, X'00', 0)";
        let pg_stamp = "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (99999999999999, 'future', TRUE, '\\x00'::bytea, 0)";
        match &db {
            Db::Sqlite(p) => sqlx::query(sqlite_stamp).execute(&p.writer).await.map(|_| ()),
            Db::Postgres(p) => sqlx::query(pg_stamp).execute(&p.pool).await.map(|_| ()),
        }
        .expect("stamp");
        match db.migrate().await {
            Err(DbError::SchemaNewer { version }) => assert_eq!(version, 99_999_999_999_999),
            other => panic!("expected SchemaNewer, got {other:?}"),
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tx_rolls_back_both_writes_when_the_second_fails() {
    with_each_backend(|db, _| async move {
        exec(&db, "CREATE TABLE tx_a (id BIGINT PRIMARY KEY)").await;
        exec(&db, "CREATE TABLE tx_b (id BIGINT PRIMARY KEY)").await;
        exec(&db, "INSERT INTO tx_b (id) VALUES (1)").await;

        let result = db
            .tx(|tx| {
                Box::pin(async move {
                    insert_in(tx, "tx_a", 1).await?;
                    insert_in(tx, "tx_b", 1).await
                })
            })
            .await;
        assert!(matches!(result, Err(DbError::Conflict)), "{result:?}");
        assert_eq!(count(&db, "tx_a").await, 0);
        assert_eq!(count(&db, "tx_b").await, 1);

        db.tx(|tx| {
            Box::pin(async move {
                insert_in(tx, "tx_a", 2).await?;
                insert_in(tx, "tx_b", 2).await
            })
        })
        .await
        .expect("commit");
        assert_eq!(count(&db, "tx_a").await, 1);
        assert_eq!(count(&db, "tx_b").await, 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_version_and_unique_violation_map_to_errors() {
    with_each_backend(|db, _| async move {
        exec(
            &db,
            "CREATE TABLE versioned (id BIGINT PRIMARY KEY, name TEXT NOT NULL UNIQUE, version INTEGER NOT NULL)",
        )
        .await;
        exec(&db, "INSERT INTO versioned (id, name, version) VALUES (1, 'a', 1)").await;

        let update = |version: i64| {
            let db = db.clone();
            async move {
                let rows = match &db {
                    Db::Sqlite(p) => sqlx::query(
                        "UPDATE versioned SET name = 'b', version = version + 1 WHERE id = ? AND version = ?",
                    )
                    .bind(1_i64)
                    .bind(version)
                    .execute(&p.writer)
                    .await
                    .map(|r| r.rows_affected()),
                    Db::Postgres(p) => sqlx::query(
                        "UPDATE versioned SET name = 'b', version = version + 1 WHERE id = $1 AND version = $2",
                    )
                    .bind(1_i64)
                    .bind(i32::try_from(version).expect("fits"))
                    .execute(&p.pool)
                    .await
                    .map(|r| r.rows_affected()),
                }?;
                DbError::expect_version_match(rows)
            }
        };
        update(1).await.expect("current version");
        assert!(matches!(update(1).await, Err(DbError::VersionConflict)));

        let dup: Result<(), DbError> = match &db {
            Db::Sqlite(p) => sqlx::query("INSERT INTO versioned (id, name, version) VALUES (2, 'b', 1)")
                .execute(&p.writer)
                .await
                .map(|_| ())
                .map_err(Into::into),
            Db::Postgres(p) => sqlx::query("INSERT INTO versioned (id, name, version) VALUES (2, 'b', 1)")
                .execute(&p.pool)
                .await
                .map(|_| ())
                .map_err(Into::into),
        };
        assert!(matches!(dup, Err(DbError::Conflict)), "{dup:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_objects_stay_in_the_dedicated_schema() {
    let Some(pg) = TestDb::postgres_unmigrated().await else {
        eprintln!("GW_TEST_PG_URL is not set; skipping");
        return;
    };
    let Db::Postgres(pools) = &pg.db else {
        panic!("postgres expected")
    };
    assert_eq!(pg.backend, Backend::Postgres);
    let other = format!("{}_other", pg.schema);
    let q = |sql: String| async move { sqlx::query(AssertSqlSafe(sql)).execute(&pools.pool).await };
    q(format!("CREATE SCHEMA \"{other}\""))
        .await
        .expect("other schema");
    q(format!("CREATE TABLE \"{other}\".keep (id BIGINT)"))
        .await
        .expect("other table");

    pg.db.migrate().await.expect("migrate");
    pg.db.migrate().await.expect("migrate again");

    let tables = |schema: String| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT table_name::text FROM information_schema.tables WHERE table_schema = $1 ORDER BY 1",
        )
        .bind(schema)
        .fetch_all(&pools.pool)
        .await
        .expect("tables")
    };
    let own = tables(pg.schema.clone()).await;
    for expected in ["_sqlx_migrations", "schema_meta"] {
        assert!(
            own.iter().any(|t| t == expected),
            "{expected} missing: {own:?}"
        );
    }
    assert!(!own.iter().any(|t| t == "keep"), "{own:?}");
    assert_eq!(tables(other.clone()).await, ["keep"]);
    let leaked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'public' AND table_name IN ('schema_meta', '_sqlx_migrations')",
    )
    .fetch_one(&pools.pool)
    .await
    .expect("public");
    assert_eq!(leaked, 0);

    q(format!("DROP SCHEMA \"{other}\" CASCADE"))
        .await
        .expect("drop other");
    pg.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn url_scheme_and_tls_rules() {
    let bad = gw_db::DbConfig::new("mysql://x");
    assert!(matches!(Db::connect(&bad).await, Err(DbError::Config(_))));
    let prefer = gw_db::DbConfig::new("postgres://u@127.0.0.1:1/d?sslmode=prefer");
    assert!(matches!(
        Db::connect(&prefer).await,
        Err(DbError::Config(_))
    ));
    let debug = format!(
        "{:?}",
        gw_db::DbConfig::new(&["postgres://u:", "secret", "@h/d"].concat())
    );
    assert!(!debug.contains("secret"));
}

/// Replace the user info of a PostgreSQL URL with `role` (no password, trust auth).
fn url_for_role(url: &str, role: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("scheme");
    let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let url = format!("{scheme}://{role}@{rest}");
    if url.to_ascii_lowercase().contains("sslmode=") {
        url
    } else if url.contains('?') {
        format!("{url}&sslmode=disable")
    } else {
        format!("{url}?sslmode=disable")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_migrates_without_database_create_privilege() {
    let Some(pg) = TestDb::postgres_unmigrated().await else {
        eprintln!("GW_TEST_PG_URL is not set; skipping");
        return;
    };
    let Db::Postgres(pools) = &pg.db else {
        panic!("postgres expected")
    };
    pg.db.migrate().await.expect("migrate as superuser");

    let role = format!("gw_role_{}", gw_db::new_id().replace('-', ""));
    let admin =
        |sql: String| async move { sqlx::query(AssertSqlSafe(sql)).execute(&pools.pool).await };
    admin(format!(
        "CREATE ROLE \"{role}\" LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE"
    ))
    .await
    .expect("create role");
    admin(format!(
        "ALTER SCHEMA \"{}\" OWNER TO \"{role}\"",
        pg.schema
    ))
    .await
    .expect("schema owner");
    admin(format!(
        "GRANT ALL ON ALL TABLES IN SCHEMA \"{}\" TO \"{role}\"",
        pg.schema
    ))
    .await
    .expect("table grants");
    let has_create: bool =
        sqlx::query_scalar("SELECT has_database_privilege($1, current_database(), 'CREATE')")
            .bind(&role)
            .fetch_one(&pools.pool)
            .await
            .expect("privilege check");
    assert!(!has_create, "role must not hold CREATE on the database");

    let url = std::env::var(harness::PG_URL_VAR).expect("url");
    let mut config = gw_db::DbConfig::new(url_for_role(&url, &role));
    config.pg_schema = pg.schema.clone();
    let result = async {
        let limited = Db::connect(&config).await?;
        let migrated = limited.migrate().await;
        limited.close().await;
        migrated
    }
    .await;

    let _ = admin(format!("REASSIGN OWNED BY \"{role}\" TO CURRENT_USER")).await;
    let _ = admin(format!("DROP OWNED BY \"{role}\"")).await;
    let _ = admin(format!("DROP ROLE IF EXISTS \"{role}\"")).await;
    pg.cleanup().await;
    result.expect("migrate as a role without database CREATE");
}
