//! Behavior of the database layer on every available backend.
#![allow(clippy::expect_used)]

use crate::harness;

use gw_db::{Db, DbError, TxConn};
use harness::{Backend, TestDb, with_each_backend, with_each_backend_from_empty};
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
    with_each_backend_from_empty(|db, _| async move {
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
async fn a_database_with_a_replaced_schema_is_refused_and_left_unchanged() {
    with_each_backend(|db, _| async move {
        // The first migration differs and the newest is still pending, as after an update
        // from a release whose migrations were replaced.
        let sqlite_checksum = "UPDATE _sqlx_migrations SET checksum = X'00' WHERE version = (SELECT MIN(version) FROM _sqlx_migrations)";
        let pg_checksum = "UPDATE _sqlx_migrations SET checksum = '\\x00'::bytea WHERE version = (SELECT MIN(version) FROM _sqlx_migrations)";
        exec(
            &db,
            match &db {
                Db::Sqlite(_) => sqlite_checksum,
                Db::Postgres(_) => pg_checksum,
            },
        )
        .await;
        exec(
            &db,
            "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
        )
        .await;
        let recorded = count(&db, "_sqlx_migrations").await;

        let error = db.migrate().await.expect_err("a replaced schema is refused");
        assert!(matches!(error, DbError::SchemaReplaced { .. }), "{error}");
        let text = error.to_string();
        assert!(text.contains("a fresh installation with a new database is needed"), "{text}");
        assert!(!text.contains('\n'), "{text}");
        assert_eq!(count(&db, "_sqlx_migrations").await, recorded);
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
        gw_db::DbConfig::new(["postgres://u:", "secret", "@h/d"].concat())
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

#[test]
fn a_changed_migration_set_gets_a_new_template() {
    let current: Vec<(i64, Vec<u8>)> = gw_db::postgres_migration_checksums()
        .map(|(version, checksum)| (version, checksum.to_vec()))
        .collect();
    let name_of = |set: &[(i64, Vec<u8>)]| {
        harness::template_name(set.iter().map(|(v, c)| (*v, c.as_slice())))
    };
    let name = name_of(&current);
    assert_eq!(name, harness::current_template_name());
    assert!(name.starts_with("gw_tpl_") && name.len() <= 63, "{name}");

    let mut edited = current.clone();
    edited.last_mut().expect("a migration").1[0] ^= 1;
    let mut added = current.clone();
    added.push((i64::MAX, vec![0; 48]));
    let removed = &current[..current.len() - 1];
    for changed in [name_of(&edited), name_of(&added), name_of(removed)] {
        assert_ne!(
            changed, name,
            "a changed migration set must not reuse the template"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_bodies_get_a_private_copy_of_the_current_migrations() {
    let Some(maintenance) = harness::pg_url() else {
        eprintln!("GW_TEST_PG_URL is not set; skipping");
        return;
    };
    let pg = TestDb::postgres_migrated().await.expect("postgres");
    let Db::Postgres(pools) = &pg.db else {
        panic!("postgres expected")
    };
    let applied: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pools.pool)
            .await
            .expect("applied migrations");
    let embedded: Vec<(i64, Vec<u8>)> = gw_db::postgres_migration_checksums()
        .map(|(version, checksum)| (version, checksum.to_vec()))
        .collect();
    assert_eq!(
        applied, embedded,
        "the copy must hold exactly the embedded migrations"
    );

    let location = "SELECT current_database()::text, current_schema()::text";
    let (database, schema): (String, String) = sqlx::query_as(location)
        .fetch_one(&pools.pool)
        .await
        .expect("location");
    assert_eq!(schema, pg.schema);

    let mut admin = <sqlx::PgConnection as sqlx::Connection>::connect(&maintenance)
        .await
        .expect("admin");
    let (shared, _): (String, Option<String>) = sqlx::query_as(location)
        .fetch_one(&mut admin)
        .await
        .expect("admin location");
    let exists = |name: String| {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)",
        )
        .bind(name)
    };
    pg.cleanup().await;
    // A role without CREATEDB falls back to a schema in the shared database.
    if database != shared {
        let template = exists(harness::current_template_name())
            .fetch_one(&mut admin)
            .await
            .expect("template");
        assert!(template, "the copy comes from the current template");
        let left = exists(database)
            .fetch_one(&mut admin)
            .await
            .expect("dropped");
        assert!(!left, "cleanup drops the copy");
    }
    let _ = sqlx::Connection::close(admin).await;
}

/// A maintenance connection for the hygiene tests; `None` (the test is skipped) without
/// PostgreSQL or without the right to create databases.
async fn hygiene_admin() -> Option<(String, sqlx::PgConnection)> {
    let Some(url) = harness::pg_url() else {
        eprintln!("GW_TEST_PG_URL is not set; skipping");
        return None;
    };
    let mut admin = <sqlx::PgConnection as sqlx::Connection>::connect(&url)
        .await
        .expect("admin");
    let may_create: bool = sqlx::query_scalar(
        "SELECT rolsuper OR rolcreatedb FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&mut admin)
    .await
    .expect("role attributes");
    if !may_create {
        eprintln!("the GW_TEST_PG_URL role cannot create databases; skipping");
        return None;
    }
    Some((url, admin))
}

async fn database_exists(admin: &mut sqlx::PgConnection, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(admin)
        .await
        .expect("look up database")
}

async fn admin_run(admin: &mut sqlx::PgConnection, sql: String) {
    sqlx::query(AssertSqlSafe(sql))
        .execute(admin)
        .await
        .expect("admin statement");
}

fn random_hex() -> String {
    gw_db::new_id().replace('-', "")
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_test_databases_are_dropped_unless_in_use_or_recent() {
    let Some((url, mut admin)) = hygiene_admin().await else {
        return;
    };
    // Other test processes skip their sweep while this one holds the lock, so none drops the
    // in-use database before its session opens.
    harness::advisory_lock(&mut admin, harness::SWEEP_LOCK).await;
    let now: i64 = sqlx::query_scalar("SELECT extract(epoch FROM now())::bigint")
        .fetch_one(&mut admin)
        .await
        .expect("server clock");
    let old = now - i64::try_from(harness::STALE_AFTER.as_secs()).expect("age") - 60;
    let stale = format!("gw_test_{old:010}_{}", random_hex());
    let in_use = format!("gw_test_{old:010}_{}", random_hex());
    let recent = format!("gw_test_{now:010}_{}", random_hex());
    let unnamed = format!("gw_test_{}", random_hex());
    for name in [&stale, &in_use, &recent, &unnamed] {
        admin_run(&mut admin, format!("CREATE DATABASE \"{name}\"")).await;
    }
    let old_schema = format!("gw_test_{old:010}_{}", random_hex());
    let recent_schema = format!("gw_test_{now:010}_{}", random_hex());
    for schema in [&old_schema, &recent_schema] {
        admin_run(&mut admin, format!("CREATE SCHEMA \"{schema}\"")).await;
    }
    let session = <sqlx::PgConnection as sqlx::Connection>::connect(&harness::url_with_database(
        &url, &in_use,
    ))
    .await
    .expect("session on the in-use database");

    let dropped = harness::drop_stale_test_databases(&mut admin).await;
    harness::advisory_unlock(&mut admin, harness::SWEEP_LOCK).await;

    assert!(!database_exists(&mut admin, &stale).await, "{dropped:?}");
    for kept in [&in_use, &recent, &unnamed] {
        assert!(
            database_exists(&mut admin, kept).await,
            "{kept} was dropped"
        );
    }
    let schemas: Vec<String> =
        sqlx::query_scalar("SELECT nspname::text FROM pg_namespace WHERE nspname = ANY($1)")
            .bind(vec![old_schema.clone(), recent_schema.clone()])
            .fetch_all(&mut admin)
            .await
            .expect("schemas");
    assert_eq!(schemas, vec![recent_schema.clone()]);

    let _ = sqlx::Connection::close(session).await;
    for name in [&in_use, &recent, &unnamed] {
        admin_run(
            &mut admin,
            format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
        )
        .await;
    }
    admin_run(&mut admin, format!("DROP SCHEMA \"{recent_schema}\"")).await;
    let _ = sqlx::Connection::close(admin).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn templates_of_other_migration_sets_are_dropped_unless_in_use() {
    let Some((url, mut admin)) = hygiene_admin().await else {
        return;
    };
    // Builds the current template if this is the first test of the run.
    TestDb::postgres_migrated()
        .await
        .expect("postgres")
        .cleanup()
        .await;
    let current = harness::current_template_name();
    // Template builds wait while this lock is held, so the fakes cannot meet a real build.
    harness::advisory_lock(&mut admin, harness::TEMPLATE_LOCK).await;
    let unused = format!("gw_tpl_{}", &random_hex()[16..]);
    let in_use = format!("gw_tpl_{}", &random_hex()[16..]);
    for name in [&unused, &in_use] {
        admin_run(&mut admin, format!("CREATE DATABASE \"{name}\"")).await;
    }
    let session = <sqlx::PgConnection as sqlx::Connection>::connect(&harness::url_with_database(
        &url, &in_use,
    ))
    .await
    .expect("session on the in-use template");

    let dropped = harness::drop_other_templates(&mut admin, &current).await;
    harness::advisory_unlock(&mut admin, harness::TEMPLATE_LOCK).await;

    assert!(dropped.contains(&unused), "{dropped:?}");
    assert!(!database_exists(&mut admin, &unused).await);
    assert!(
        database_exists(&mut admin, &in_use).await,
        "a template in use was dropped"
    );
    assert!(
        database_exists(&mut admin, &current).await,
        "the current template was dropped"
    );

    let _ = sqlx::Connection::close(session).await;
    admin_run(
        &mut admin,
        format!("DROP DATABASE IF EXISTS \"{in_use}\" WITH (FORCE)"),
    )
    .await;
    let _ = sqlx::Connection::close(admin).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_part_of_a_transaction_undoes_only_itself() {
    with_each_backend(|db, _| async move {
        exec(&db, "CREATE TABLE parts (id BIGINT PRIMARY KEY)").await;
        db.tx(|tx| {
            Box::pin(async move {
                insert_in(tx, "parts", 1).await?;
                let failed = tx
                    .part(|tx| {
                        Box::pin(async move {
                            insert_in(tx, "parts", 2).await?;
                            // PostgreSQL refuses every later statement after this one.
                            insert_in(tx, "parts", 1).await
                        })
                    })
                    .await;
                assert!(failed.is_err());
                tx.part(|tx| Box::pin(insert_in(tx, "parts", 3))).await?;
                insert_in(tx, "parts", 4).await
            })
        })
        .await
        .expect("commits");
        assert_eq!(count(&db, "parts").await, 3);
        assert_eq!(count(&db, "parts WHERE id = 2").await, 0);
    })
    .await;
}
