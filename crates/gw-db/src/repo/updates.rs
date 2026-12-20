//! Self-update bookkeeping in the database: the restores of pre-update snapshots, the audit
//! rows they carried over, the per-host notice that makes Woven replay its journal after a
//! restore, and the few queries the update pre-check and restore need.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// `source` of a restore made by the update rollback.
pub const SOURCE_ROLLBACK: &str = "rollback";
/// `source` of a restore made by `gw-server restore`.
pub const SOURCE_CLI: &str = "cli";

/// One database restore.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DbRestoreRow {
    /// Row id.
    pub id: String,
    /// SHA-256 of the restored snapshot file.
    pub snapshot_sha256: String,
    /// When the restore finished.
    pub restored_at: String,
    /// [`SOURCE_ROLLBACK`] or [`SOURCE_CLI`].
    pub source: String,
    /// The version the database was restored away from, when known.
    pub from_version: Option<String>,
    /// The version the database belongs to again, when known.
    pub to_version: Option<String>,
    /// Audit rows re-appended.
    pub carried_over: i64,
    /// Browser sessions revoked.
    pub sessions_revoked: i64,
    /// API tokens whose revocation after the snapshot was applied again.
    pub tokens_revoked: i64,
    /// JSON array of the auth-state changes the restore undid.
    pub undone: String,
    /// When an admin dismissed the notice.
    pub dismissed_at: Option<String>,
}

/// Storage for update bookkeeping.
pub trait UpdateRepo: Send + Sync {
    /// Store a restore and mark `audit_ids` as carried over by it, in one transaction.
    fn record_restore(
        &self,
        row: &DbRestoreRow,
        audit_ids: &[String],
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The restore of the snapshot with `sha256`.
    fn restore_by_snapshot(
        &self,
        sha256: &str,
    ) -> impl Future<Output = Result<Option<DbRestoreRow>, DbError>> + Send;
    /// The newest restore.
    fn latest_restore(&self) -> impl Future<Output = Result<Option<DbRestoreRow>, DbError>> + Send;
    /// Restores whose notice nobody dismissed, newest first.
    fn open_restores(&self) -> impl Future<Output = Result<Vec<DbRestoreRow>, DbError>> + Send;
    /// Dismiss the notice of restore `id`; returns whether it was open.
    fn dismiss_restore(
        &self,
        id: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Whether audit row `id` was carried over by a restore.
    fn is_carried_over(&self, id: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete every browser session; returns how many.
    fn delete_all_sessions(&self) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Revoke the API tokens in `ids` that are not revoked yet; returns how many.
    fn revoke_tokens(
        &self,
        ids: &[String],
        at: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The newest audit row time, if any.
    fn newest_audit_at(&self) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// The highest applied migration version.
    fn migration_level(&self) -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
    /// Ids of every enabled person account (not service accounts).
    fn enabled_user_ids(&self) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Whether host `host_id` still has to be told about the newest restore; records that it
    /// was told. Without any restore it is never told.
    fn take_restore_notice(
        &self,
        host_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

/// [`UpdateRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlUpdateRepo {
    db: Db,
}

impl SqlUpdateRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! on_reader {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! in_tx {
    ($tx:expr, |$conn:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($conn) => $body,
            TxConn::Postgres($conn) => $body,
        }
    };
}

mod sql {
    macro_rules! columns {
        () => {
            "id, snapshot_sha256, restored_at, source, from_version, to_version, carried_over, \
             sessions_revoked, tokens_revoked, undone, dismissed_at"
        };
    }
    pub const INSERT: &str = "INSERT INTO update_db_restores \
        (id, snapshot_sha256, restored_at, source, from_version, to_version, carried_over, \
         sessions_revoked, tokens_revoked, undone, dismissed_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)";
    pub const INSERT_CARRIED: &str = "INSERT INTO update_carried_audit (audit_id, restore_id) \
        VALUES ($1, $2) ON CONFLICT (audit_id) DO NOTHING";
    pub const BY_SNAPSHOT: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM update_db_restores WHERE snapshot_sha256 = $1"
    );
    pub const LATEST: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM update_db_restores ORDER BY restored_at DESC, id DESC LIMIT 1"
    );
    pub const OPEN: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM update_db_restores WHERE dismissed_at IS NULL ORDER BY restored_at DESC, id DESC"
    );
    pub const DISMISS: &str =
        "UPDATE update_db_restores SET dismissed_at = $1 WHERE id = $2 AND dismissed_at IS NULL";
    pub const CARRIED: &str = "SELECT COUNT(*) FROM update_carried_audit WHERE audit_id = $1";
    pub const DELETE_SESSIONS: &str = "DELETE FROM sessions";
    pub const REVOKE_TOKEN: &str =
        "UPDATE api_tokens SET revoked_at = $1 WHERE id = $2 AND revoked_at IS NULL";
    pub const NEWEST_AUDIT: &str = "SELECT MAX(at) FROM audit_events";
    pub const MIGRATION_LEVEL: &str = "SELECT MAX(version) FROM _sqlx_migrations WHERE success";
    pub const ENABLED_USERS: &str =
        "SELECT id FROM users WHERE kind = 'user' AND disabled = FALSE ORDER BY id";
    pub const NOTICE_OF: &str = "SELECT restore_id FROM woven_restore_notices WHERE host_id = $1";
    pub const UPSERT_NOTICE: &str = "INSERT INTO woven_restore_notices (host_id, restore_id) \
        VALUES ($1, $2) ON CONFLICT (host_id) DO UPDATE SET restore_id = excluded.restore_id";
}

impl UpdateRepo for SqlUpdateRepo {
    async fn record_restore(
        &self,
        row: &DbRestoreRow,
        audit_ids: &[String],
    ) -> Result<(), DbError> {
        let row = row.clone();
        let ids = audit_ids.to_vec();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    insert_restore(tx, &row).await?;
                    for id in &ids {
                        in_tx!(tx, |c| {
                            sqlx::query(sql::INSERT_CARRIED)
                                .bind(id)
                                .bind(&row.id)
                                .execute(c)
                                .await?;
                        });
                    }
                    Ok(())
                })
            })
            .await
    }

    async fn restore_by_snapshot(&self, sha256: &str) -> Result<Option<DbRestoreRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::BY_SNAPSHOT)
            .bind(sha256)
            .fetch_optional(e)
            .await?))
    }

    async fn latest_restore(&self) -> Result<Option<DbRestoreRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LATEST)
            .fetch_optional(e)
            .await?))
    }

    async fn open_restores(&self) -> Result<Vec<DbRestoreRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::OPEN)
            .fetch_all(e)
            .await?))
    }

    async fn dismiss_restore(&self, id: &str, at: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::DISMISS)
            .bind(at)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn is_carried_over(&self, id: &str) -> Result<bool, DbError> {
        let count: i64 = on_reader!(&self.db, |e| sqlx::query_scalar(sql::CARRIED)
            .bind(id)
            .fetch_one(e)
            .await?);
        Ok(count > 0)
    }

    async fn delete_all_sessions(&self) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::DELETE_SESSIONS)
            .execute(e)
            .await?
            .rows_affected()))
    }

    async fn revoke_tokens(&self, ids: &[String], at: &str) -> Result<u64, DbError> {
        let mut revoked = 0;
        for id in ids {
            revoked += on_writer!(&self.db, |e| sqlx::query(sql::REVOKE_TOKEN)
                .bind(at)
                .bind(id)
                .execute(e)
                .await?
                .rows_affected());
        }
        Ok(revoked)
    }

    async fn newest_audit_at(&self) -> Result<Option<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(
            sql::NEWEST_AUDIT
        )
        .fetch_one(e)
        .await?))
    }

    async fn migration_level(&self) -> Result<Option<i64>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(
            sql::MIGRATION_LEVEL
        )
        .fetch_one(e)
        .await?))
    }

    async fn enabled_user_ids(&self) -> Result<Vec<String>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_scalar(
            sql::ENABLED_USERS
        )
        .fetch_all(e)
        .await?))
    }

    async fn take_restore_notice(&self, host_id: &str) -> Result<bool, DbError> {
        let Some(latest) = self.latest_restore().await? else {
            return Ok(false);
        };
        let told: Option<String> = on_reader!(&self.db, |e| sqlx::query_scalar(sql::NOTICE_OF)
            .bind(host_id)
            .fetch_optional(e)
            .await?);
        if told.as_deref() == Some(latest.id.as_str()) {
            return Ok(false);
        }
        on_writer!(&self.db, |e| {
            sqlx::query(sql::UPSERT_NOTICE)
                .bind(host_id)
                .bind(&latest.id)
                .execute(e)
                .await?;
        });
        Ok(true)
    }
}

async fn insert_restore(tx: &mut Tx, row: &DbRestoreRow) -> Result<(), DbError> {
    in_tx!(tx, |c| {
        sqlx::query(sql::INSERT)
            .bind(&row.id)
            .bind(&row.snapshot_sha256)
            .bind(&row.restored_at)
            .bind(&row.source)
            .bind(&row.from_version)
            .bind(&row.to_version)
            .bind(row.carried_over)
            .bind(row.sessions_revoked)
            .bind(row.tokens_revoked)
            .bind(&row.undone)
            .bind(&row.dismissed_at)
            .execute(c)
            .await?;
    });
    Ok(())
}

/// What the update pre-check needs to know about a PostgreSQL database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgFacts {
    /// `server_version_num`, such as `160002`.
    pub server_version_num: i64,
    /// Whether the connected role owns the Gameweaver schema.
    pub owns_schema: bool,
    /// Whether the connected role may create schemas in the database.
    pub can_create_schema: bool,
    /// Objects outside the schema that depend on objects inside it (views, foreign keys).
    pub outside_dependents: i64,
}

const PG_DEPENDENTS: &str = "SELECT \
    (SELECT COUNT(*) FROM pg_depend d \
       JOIN pg_rewrite r ON d.classid = 'pg_rewrite'::regclass AND r.oid = d.objid \
       JOIN pg_class v ON v.oid = r.ev_class \
       JOIN pg_class t ON d.refclassid = 'pg_class'::regclass AND t.oid = d.refobjid \
      WHERE t.relnamespace = (SELECT oid FROM pg_namespace WHERE nspname = $1) \
        AND v.relnamespace <> t.relnamespace) \
  + (SELECT COUNT(*) FROM pg_constraint c \
       JOIN pg_class s ON s.oid = c.conrelid \
       JOIN pg_class t ON t.oid = c.confrelid \
      WHERE c.contype = 'f' \
        AND t.relnamespace = (SELECT oid FROM pg_namespace WHERE nspname = $1) \
        AND s.relnamespace <> t.relnamespace)";

impl SqlUpdateRepo {
    /// The facts of a PostgreSQL database for the update pre-check; `None` on SQLite.
    pub async fn pg_facts(&self) -> Result<Option<PgFacts>, DbError> {
        let Db::Postgres(p) = &self.db else {
            return Ok(None);
        };
        let version: String = sqlx::query_scalar("SHOW server_version_num")
            .fetch_one(&p.pool)
            .await?;
        let owns_schema: Option<bool> = sqlx::query_scalar(
            "SELECT pg_get_userbyid(nspowner) = current_user FROM pg_namespace WHERE nspname = $1",
        )
        .bind(&p.schema)
        .fetch_optional(&p.pool)
        .await?;
        let can_create_schema: bool =
            sqlx::query_scalar("SELECT has_database_privilege(current_database(), 'CREATE')")
                .fetch_one(&p.pool)
                .await?;
        let outside_dependents: i64 = sqlx::query_scalar(PG_DEPENDENTS)
            .bind(&p.schema)
            .fetch_one(&p.pool)
            .await?;
        Ok(Some(PgFacts {
            server_version_num: version.trim().parse().unwrap_or(0),
            owns_schema: owns_schema.unwrap_or(false),
            can_create_schema,
            outside_dependents,
        }))
    }

    /// SQLite: writes a consistent copy of the database into the empty or missing file
    /// `path` with `VACUUM INTO`. Fails on PostgreSQL.
    pub async fn vacuum_into(&self, path: &str) -> Result<(), DbError> {
        let Db::Sqlite(p) = &self.db else {
            return Err(DbError::Config("VACUUM INTO needs SQLite".to_owned()));
        };
        sqlx::query("VACUUM INTO $1")
            .bind(path)
            .execute(&p.writer)
            .await?;
        Ok(())
    }

    /// PostgreSQL: renames the Gameweaver schema to `aside`, leaving the name free for a
    /// restore. Nothing outside the schema is touched.
    pub async fn pg_rename_schema_aside(&self, aside: &str) -> Result<(), DbError> {
        let p = self.pg()?;
        crate::pool::validate_schema_name(aside)?;
        let ddl = format!("ALTER SCHEMA \"{}\" RENAME TO \"{aside}\"", p.schema);
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&p.pool)
            .await?;
        Ok(())
    }

    /// PostgreSQL: renames schema `aside` back to the Gameweaver schema name, dropping a
    /// partial schema of that name first.
    pub async fn pg_rename_schema_back(&self, aside: &str) -> Result<(), DbError> {
        let p = self.pg()?;
        crate::pool::validate_schema_name(aside)?;
        let mut tx = p.pool.begin().await?;
        let drop = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", p.schema);
        sqlx::query(sqlx::AssertSqlSafe(drop))
            .execute(&mut *tx)
            .await?;
        let rename = format!("ALTER SCHEMA \"{aside}\" RENAME TO \"{}\"", p.schema);
        sqlx::query(sqlx::AssertSqlSafe(rename))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// PostgreSQL: drops schema `aside` and everything in it.
    pub async fn pg_drop_schema(&self, aside: &str) -> Result<(), DbError> {
        let p = self.pg()?;
        crate::pool::validate_schema_name(aside)?;
        if aside == p.schema {
            return Err(DbError::Config(
                "refusing to drop the live schema".to_owned(),
            ));
        }
        let ddl = format!("DROP SCHEMA IF EXISTS \"{aside}\" CASCADE");
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&p.pool)
            .await?;
        Ok(())
    }

    /// PostgreSQL: whether a schema named `name` exists.
    pub async fn pg_schema_exists(&self, name: &str) -> Result<bool, DbError> {
        let p = self.pg()?;
        Ok(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
                .bind(name)
                .fetch_one(&p.pool)
                .await?,
        )
    }

    /// PostgreSQL: names of the schemas that start with `prefix`, sorted.
    pub async fn pg_schemas_with_prefix(&self, prefix: &str) -> Result<Vec<String>, DbError> {
        let p = self.pg()?;
        Ok(sqlx::query_scalar(
            "SELECT nspname::text FROM pg_namespace WHERE starts_with(nspname::text, $1) \
             ORDER BY nspname",
        )
        .bind(prefix)
        .fetch_all(&p.pool)
        .await?)
    }

    /// The Gameweaver schema name on PostgreSQL.
    pub fn pg_schema(&self) -> Option<&str> {
        match &self.db {
            Db::Postgres(p) => Some(&p.schema),
            Db::Sqlite(_) => None,
        }
    }

    fn pg(&self) -> Result<&crate::PgPools, DbError> {
        match &self.db {
            Db::Postgres(p) => Ok(p),
            Db::Sqlite(_) => Err(DbError::Config("this needs PostgreSQL".to_owned())),
        }
    }
}
