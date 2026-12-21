//! Test harness running a body against every available backend.
//!
//! Declared once as `harness` in the `tests/it/main.rs` of gw-db (with `#[macro_use]` for
//! [`repo_suite!`]), gw-server and gw-woven.
//! SQLite always runs on a temporary file. PostgreSQL runs when `GW_TEST_PG_URL` is set:
//! [`with_each_backend`] gives each body its own database copied from a template that is
//! migrated once per migration set, and [`with_each_backend_from_empty`] migrates a fresh
//! schema in the `GW_TEST_PG_URL` database for tests that cover the migrations themselves.
//! Both are dropped afterwards. `GW_TEST_SKIP_SQLITE=1` skips the SQLite run, but only when
//! PostgreSQL is configured, so a body always runs on one backend.
//!
//! Names carry their creation time (`gw_test_<unix seconds>_<uuid>`), so leftovers of killed
//! test processes can be told apart from live ones: building a template drops the templates of
//! other migration sets, and the first PostgreSQL body of a process drops test databases and
//! schemas older than [`STALE_AFTER`]. Neither touches a database that has a session.
#![allow(dead_code, unreachable_pub, clippy::expect_used)]

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gw_db::{Db, DbConfig};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// Environment variable holding the PostgreSQL URL used by the tests.
pub const PG_URL_VAR: &str = "GW_TEST_PG_URL";

/// Environment variable that skips the SQLite run when PostgreSQL is configured.
pub const SKIP_SQLITE_VAR: &str = "GW_TEST_SKIP_SQLITE";

/// Schema holding the Gameweaver objects in the template and every copy of it. Not the
/// production default, so code that hard-codes `gameweaver` still fails on PostgreSQL.
pub const TEMPLATE_SCHEMA: &str = "gw_test";

/// Bump when the template build changes in a way the migration checksums do not show.
const TEMPLATE_LAYOUT: u32 = 1;

/// Session advisory lock serialising template builds across test processes ("gwtemplt").
pub const TEMPLATE_LOCK: i64 = 0x6777_7465_6d70_6c74;

const DROP_TIMEOUT: Duration = Duration::from_secs(30);

/// Age after which an unused test database or schema counts as left behind by a killed process.
/// Far longer than any test run, so a live test never loses its database.
pub const STALE_AFTER: Duration = Duration::from_hours(6);

/// Session advisory lock letting one process at a time sweep stale test databases ("gwsweep").
pub const SWEEP_LOCK: i64 = 0x6777_7377_6565_7000;

/// Set once this process has swept, so a process sweeps at most once.
static SWEPT: AtomicBool = AtomicBool::new(false);

/// Pattern of the per-body database and schema names; the first group is the creation time.
const TEST_NAME_PATTERN: &str = "^gw_test_([0-9]{10,})_[0-9a-f]{32}$";

/// Backend a harness body is running on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// SQLite temporary file.
    Sqlite,
    /// PostgreSQL in a throwaway database or schema.
    Postgres,
}

/// A connected database for one body.
pub struct TestDb {
    /// The database handle.
    pub db: Db,
    /// Which backend `db` is.
    pub backend: Backend,
    /// PostgreSQL schema used by this body, empty on SQLite.
    pub schema: String,
    database: Option<PgTestDatabase>,
    _dir: Option<tempfile::TempDir>,
}

/// `GW_TEST_PG_URL` with `sslmode=disable` added when it names no `sslmode`; `None` when unset.
pub fn pg_url() -> Option<String> {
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

/// `url` pointing at `database` instead of the database it names.
pub fn url_with_database(url: &str, database: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("URL scheme");
    let (location, query) = rest
        .split_once('?')
        .map_or((rest, None), |(l, q)| (l, Some(q)));
    let authority = location.split_once('/').map_or(location, |(a, _)| a);
    match query {
        Some(query) => format!("{scheme}://{authority}/{database}?{query}"),
        None => format!("{scheme}://{authority}/{database}"),
    }
}

/// Name of the template database for a PostgreSQL migration set: any added, removed or
/// edited migration yields a different name, so a stale template is never reused.
pub fn template_name<'a>(migrations: impl IntoIterator<Item = (i64, &'a [u8])>) -> String {
    // FNV-1a: stable across toolchains, unlike `DefaultHasher`.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(&TEMPLATE_LAYOUT.to_le_bytes());
    feed(TEMPLATE_SCHEMA.as_bytes());
    for (version, checksum) in migrations {
        feed(&version.to_le_bytes());
        feed(&(checksum.len() as u64).to_le_bytes());
        feed(checksum);
    }
    format!("gw_tpl_{hash:016x}")
}

/// Template name for the migrations embedded in this build.
pub fn current_template_name() -> String {
    template_name(gw_db::postgres_migration_checksums())
}

async fn admin_exec(admin: &mut PgConnection, sql: String) -> Result<(), sqlx::Error> {
    sqlx::query(AssertSqlSafe(sql))
        .execute(admin)
        .await
        .map(|_| ())
}

async fn database_exists(admin: &mut PgConnection, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(admin)
        .await
        .expect("look up database")
}

/// Whether the role may run `CREATE DATABASE`; without it the tests fall back to schemas.
async fn can_create_database(admin: &mut PgConnection) -> bool {
    sqlx::query_scalar("SELECT rolsuper OR rolcreatedb FROM pg_roles WHERE rolname = current_user")
        .fetch_optional(admin)
        .await
        .expect("role attributes")
        .unwrap_or(false)
}

pub async fn advisory_lock(admin: &mut PgConnection, key: i64) {
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(key)
        .execute(admin)
        .await
        .expect("advisory lock");
}

pub async fn advisory_unlock(admin: &mut PgConnection, key: i64) {
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(key)
        .execute(admin)
        .await;
}

/// Whether `name` may be spliced into a quoted identifier. Catalog names are not trusted
/// blindly: anyone with access to the server can create a database.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Drop each named database; returns the ones dropped. A plain `DROP DATABASE` (no `FORCE`)
/// refuses a database that gained a session after it was listed, so a database in use is
/// never dropped.
async fn drop_unused_databases(admin: &mut PgConnection, names: Vec<String>) -> Vec<String> {
    let mut dropped = Vec::new();
    for name in names.into_iter().filter(|name| plain_name(name)) {
        match admin_exec(admin, format!("DROP DATABASE IF EXISTS \"{name}\"")).await {
            Ok(()) => dropped.push(name),
            Err(error) => eprintln!("kept database {name}: {error}"),
        }
    }
    dropped
}

/// Drop every `gw_tpl_*` database other than `keep` that no session uses: templates of
/// other migration sets and staging databases of interrupted builds. Holds the build lock
/// (re-entrant for a session that already holds it), so no build is in progress. A run of
/// another migration set against the same server that loses its template rebuilds it.
/// Returns the databases dropped.
pub async fn drop_other_templates(admin: &mut PgConnection, keep: &str) -> Vec<String> {
    advisory_lock(admin, TEMPLATE_LOCK).await;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database d \
         WHERE datname LIKE 'gw\\_tpl\\_%' AND datname <> $1 \
         AND NOT EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.datname = d.datname)",
    )
    .bind(keep)
    .fetch_all(&mut *admin)
    .await
    .unwrap_or_default();
    let dropped = drop_unused_databases(admin, names).await;
    advisory_unlock(admin, TEMPLATE_LOCK).await;
    dropped
}

/// Drop per-body databases older than [`STALE_AFTER`] that no session uses, and per-body
/// schemas of the connected database older than that, all left by killed test processes.
/// Names without a creation time are never touched. Returns the names dropped.
pub async fn drop_stale_test_databases(admin: &mut PgConnection) -> Vec<String> {
    let stale_after = i64::try_from(STALE_AFTER.as_secs()).unwrap_or(i64::MAX);
    let databases: Vec<String> = sqlx::query_scalar(
        "SELECT datname::text FROM pg_database d \
         WHERE datname ~ $1 \
         AND substring(datname FROM $1)::bigint < extract(epoch FROM now())::bigint - $2 \
         AND NOT EXISTS (SELECT 1 FROM pg_stat_activity a WHERE a.datname = d.datname)",
    )
    .bind(TEST_NAME_PATTERN)
    .bind(stale_after)
    .fetch_all(&mut *admin)
    .await
    .unwrap_or_default();
    let mut dropped = drop_unused_databases(admin, databases).await;

    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT nspname::text FROM pg_namespace \
         WHERE nspname ~ $1 \
         AND substring(nspname FROM $1)::bigint < extract(epoch FROM now())::bigint - $2",
    )
    .bind(TEST_NAME_PATTERN)
    .bind(stale_after)
    .fetch_all(&mut *admin)
    .await
    .unwrap_or_default();
    for schema in schemas.into_iter().filter(|name| plain_name(name)) {
        match admin_exec(admin, format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE")).await {
            Ok(()) => dropped.push(schema),
            Err(error) => eprintln!("kept schema {schema}: {error}"),
        }
    }
    dropped
}

/// Sweep stale test databases once per process. Only one process sweeps at a time; the
/// others skip rather than wait.
async fn sweep_once(admin: &mut PgConnection) {
    if SWEPT.swap(true, Ordering::AcqRel) {
        return;
    }
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(SWEEP_LOCK)
        .fetch_one(&mut *admin)
        .await
        .unwrap_or(false);
    if locked {
        drop_stale_test_databases(admin).await;
        advisory_unlock(admin, SWEEP_LOCK).await;
    }
}

/// Name of a per-body database or schema created at `unix_seconds`.
fn test_object_name(unix_seconds: i64) -> String {
    format!("gw_test_{unix_seconds:010}_{}", uuid_simple())
}

/// Create the migrated template unless it exists. A session advisory lock makes one
/// process build it while the others wait; the lock dies with a crashed builder, whose
/// half-built database is dropped by the next builder. The template is published by
/// renaming it only once migrated and closed to connections, since `CREATE DATABASE`
/// refuses a source that has sessions. A build first drops the unused templates of other
/// migration sets, so a long-lived server keeps one template.
async fn ensure_template(admin: &mut PgConnection, url: &str, template: &str) {
    if database_exists(admin, template).await {
        return;
    }
    advisory_lock(admin, TEMPLATE_LOCK).await;
    let built = async {
        if database_exists(admin, template).await {
            return Ok(());
        }
        for name in drop_other_templates(admin, template).await {
            eprintln!("dropped unused template database {name}");
        }
        let staging = format!("{template}_build");
        admin_exec(
            admin,
            format!("DROP DATABASE IF EXISTS \"{staging}\" WITH (FORCE)"),
        )
        .await?;
        admin_exec(admin, format!("CREATE DATABASE \"{staging}\"")).await?;
        let mut config = DbConfig::new(url_with_database(url, &staging));
        TEMPLATE_SCHEMA.clone_into(&mut config.pg_schema);
        let db = Db::connect(&config).await.expect("connect template");
        db.migrate().await.expect("migrate template");
        db.close().await;
        admin_exec(
            admin,
            format!("ALTER DATABASE \"{staging}\" WITH ALLOW_CONNECTIONS false"),
        )
        .await?;
        admin_exec(
            admin,
            format!("ALTER DATABASE \"{staging}\" RENAME TO \"{template}\""),
        )
        .await
    }
    .await;
    advisory_unlock(admin, TEMPLATE_LOCK).await;
    built.expect("build template");
}

fn missing_database(result: &Result<(), sqlx::Error>) -> bool {
    matches!(result, Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("3D000"))
}

async fn drop_database(admin_url: &str, name: &str) -> Result<(), sqlx::Error> {
    let mut admin = PgConnection::connect(admin_url).await?;
    let dropped = admin_exec(
        &mut admin,
        format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
    )
    .await;
    let _ = admin.close().await;
    dropped
}

/// A per-body PostgreSQL database. Dropped by [`TestDb::cleanup`], or from `Drop` when a
/// body panics; a database left by a killed process is dropped by a later stale sweep.
struct PgTestDatabase {
    admin_url: String,
    name: String,
    armed: bool,
}

impl PgTestDatabase {
    async fn drop_now(mut self) {
        self.armed = false;
        if let Err(error) = drop_database(&self.admin_url, &self.name).await {
            eprintln!("could not drop test database {}: {error}", self.name);
        }
    }
}

impl Drop for PgTestDatabase {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop may run on a runtime worker while unwinding, so use a separate runtime.
        let _ = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async {
                let _ = tokio::time::timeout(DROP_TIMEOUT, drop_database(&url, &name)).await;
            });
        })
        .join();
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
            database: None,
            _dir: Some(dir),
        }
    }

    /// Fresh SQLite file with every migration applied.
    pub async fn sqlite_migrated() -> Self {
        let test = Self::sqlite_unmigrated().await;
        test.db.migrate().await.expect("migrate sqlite");
        test
    }

    /// Fresh PostgreSQL schema in the `GW_TEST_PG_URL` database, not yet migrated;
    /// `None` when no PostgreSQL is configured.
    pub async fn postgres_unmigrated() -> Option<Self> {
        let url = pg_url()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs();
        let schema = test_object_name(i64::try_from(now).expect("unix time"));
        let mut config = DbConfig::new(url);
        config.pg_schema = schema.clone();
        let db = Db::connect(&config).await.expect("connect postgres");
        Some(Self {
            db,
            backend: Backend::Postgres,
            schema,
            database: None,
            _dir: None,
        })
    }

    /// Fresh PostgreSQL database copied from the migrated template; `None` when no
    /// PostgreSQL is configured. Falls back to a migrated schema when the role may not
    /// create databases.
    pub async fn postgres_migrated() -> Option<Self> {
        let url = pg_url()?;
        let mut admin = PgConnection::connect(&url).await.expect("connect postgres");
        sweep_once(&mut admin).await;
        if !can_create_database(&mut admin).await {
            let _ = admin.close().await;
            eprintln!("the {PG_URL_VAR} role cannot create databases; migrating a schema instead");
            let test = Self::postgres_unmigrated().await?;
            test.db.migrate().await.expect("migrate postgres");
            return Some(test);
        }

        let template = current_template_name();
        ensure_template(&mut admin, &url, &template).await;
        // FILE_COPY (PostgreSQL 15+) copies a small template several times faster than the
        // default WAL_LOG when durability is off, and runs concurrently. The name carries the
        // server's clock, which the stale sweep compares against.
        let (file_copy, now): (bool, i64) = sqlx::query_as(
            "SELECT current_setting('server_version_num')::int >= 150000, \
             extract(epoch FROM now())::bigint",
        )
        .fetch_one(&mut admin)
        .await
        .expect("server version and clock");
        let name = test_object_name(now);
        let strategy = if file_copy { " STRATEGY FILE_COPY" } else { "" };
        let copy = format!("CREATE DATABASE \"{name}\" TEMPLATE \"{template}\"{strategy}");
        let mut copied = admin_exec(&mut admin, copy.clone()).await;
        if missing_database(&copied) {
            // A concurrent run of another migration set dropped the template; build it again.
            ensure_template(&mut admin, &url, &template).await;
            copied = admin_exec(&mut admin, copy).await;
        }
        copied.expect("copy template");
        let _ = admin.close().await;
        let database = PgTestDatabase {
            admin_url: url.clone(),
            name: name.clone(),
            armed: true,
        };

        let mut config = DbConfig::new(url_with_database(&url, &name));
        TEMPLATE_SCHEMA.clone_into(&mut config.pg_schema);
        let db = Db::connect(&config).await.expect("connect test database");
        Some(Self {
            db,
            backend: Backend::Postgres,
            schema: TEMPLATE_SCHEMA.to_owned(),
            database: Some(database),
            _dir: None,
        })
    }

    /// Close the pools and drop the per-body PostgreSQL database or schema.
    pub async fn cleanup(mut self) {
        if let Some(database) = self.database.take() {
            self.db.close().await;
            database.drop_now().await;
            return;
        }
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

fn skip_sqlite() -> bool {
    pg_url().is_some() && std::env::var(SKIP_SQLITE_VAR).is_ok_and(|v| v == "1")
}

async fn run_each_backend<F, Fut>(body: F, from_empty: bool)
where
    F: Fn(Db, Backend) -> Fut,
    Fut: Future<Output = ()>,
{
    // Boxed so a large body or the database setup does not inflate the caller's future.
    if !skip_sqlite() {
        let sqlite = Box::pin(TestDb::sqlite_migrated()).await;
        Box::pin(body(sqlite.db.clone(), Backend::Sqlite)).await;
        Box::pin(sqlite.cleanup()).await;
    }

    let pg = if from_empty {
        Box::pin(async {
            let pg = TestDb::postgres_unmigrated().await?;
            pg.db.migrate().await.expect("migrate postgres");
            Some(pg)
        })
        .await
    } else {
        Box::pin(TestDb::postgres_migrated()).await
    };
    if let Some(pg) = pg {
        Box::pin(body(pg.db.clone(), Backend::Postgres)).await;
        Box::pin(pg.cleanup()).await;
    } else {
        eprintln!("{PG_URL_VAR} is not set; skipping the PostgreSQL run");
    }
}

/// Run `body` on SQLite and, when configured, PostgreSQL, each on a migrated database.
pub async fn with_each_backend<F, Fut>(body: F)
where
    F: Fn(Db, Backend) -> Fut,
    Fut: Future<Output = ()>,
{
    run_each_backend(body, false).await;
}

/// Like [`with_each_backend`], but PostgreSQL runs every migration on an empty schema
/// instead of copying the template. For tests of the migrations themselves.
pub async fn with_each_backend_from_empty<F, Fut>(body: F)
where
    F: Fn(Db, Backend) -> Fut,
    Fut: Future<Output = ()>,
{
    run_each_backend(body, true).await;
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
