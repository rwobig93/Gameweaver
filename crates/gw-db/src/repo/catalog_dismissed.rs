//! Games somebody removed, which no job adds again, and whether a game is here already.
//!
//! An entry of a catalog and a game name each other by the entry a game follows, by the Steam
//! server app or by the slug. Any one of them is enough, because a later version of an entry may
//! have another slug or app. Timestamps are fixed-width RFC 3339 UTC text supplied by the caller.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `catalog_dismissed`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DismissedRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The entry the game followed, last if somebody unlinked it; null for any other local one.
    pub entry_id: Option<String>,
    /// Steam app id of its dedicated server.
    pub steam_server_app_id: Option<i64>,
    /// Its slug.
    pub slug: String,
    /// Its name.
    pub name: String,
    /// When it was removed.
    pub dismissed_at: String,
    /// The account that removed it.
    pub dismissed_by: Option<String>,
}

/// What names a game or an entry; absent keys match nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryKeys {
    /// Id of the entry.
    pub entry_id: Option<String>,
    /// Steam app id of the dedicated server.
    pub steam_server_app_id: Option<i64>,
    /// The slug.
    pub slug: Option<String>,
}

impl DismissedRow {
    /// Whether the row stands for what `keys` name.
    pub fn covers(&self, keys: &EntryKeys) -> bool {
        let same = |own: Option<&String>, other: Option<&String>| own.is_some() && own == other;
        same(self.entry_id.as_ref(), keys.entry_id.as_ref())
            || (self.steam_server_app_id.is_some()
                && self.steam_server_app_id == keys.steam_server_app_id)
            || same(Some(&self.slug), keys.slug.as_ref())
    }
}

/// A game that stands for an entry already.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ExistingGame {
    /// The game.
    pub id: String,
    /// Its name.
    pub name: String,
    /// `steam` or `manual`.
    pub source_kind: String,
    /// It follows the entry.
    pub follows: bool,
    /// It followed the entry until somebody unlinked it.
    pub followed: bool,
    /// Steam app id of its dedicated server.
    pub steam_server_app_id: Option<i64>,
}

/// Storage of the removed games.
pub trait DismissedRepo: Send + Sync {
    /// Every removed game, the latest first.
    fn all(&self) -> impl Future<Output = Result<Vec<DismissedRow>, DbError>> + Send;
    /// Hold back every other transaction that adds a game by itself, removes one or calls this,
    /// until `tx` ends. Take it before any other lock. SQLite has one writer, so it does nothing
    /// there.
    fn lock_in(&self, tx: &mut Tx) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record a removed game, in the transaction that removes it.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &DismissedRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The latest row that stands for what `keys` name.
    fn find_in(
        &self,
        tx: &mut Tx,
        keys: &EntryKeys,
    ) -> impl Future<Output = Result<Option<DismissedRow>, DbError>> + Send;
    /// Drop the rows that stand for what `keys` name, because somebody wants the game again.
    fn clear_in(
        &self,
        tx: &mut Tx,
        keys: &EntryKeys,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The game that stands for the entry `keys` name in the catalog `managed_by`: the one that
    /// follows it, else the one with its Steam server app, else the one that followed it until
    /// somebody unlinked it, else the one with its slug.
    fn existing_in(
        &self,
        tx: &mut Tx,
        managed_by: &str,
        keys: &EntryKeys,
    ) -> impl Future<Output = Result<Option<ExistingGame>, DbError>> + Send;
}

/// [`DismissedRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlDismissedRepo {
    db: Db,
}

impl SqlDismissedRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const LOCK_PG: &str = "LOCK TABLE catalog_dismissed IN SHARE ROW EXCLUSIVE MODE";
    pub const ALL: &str = "SELECT id, entry_id, steam_server_app_id, slug, name, dismissed_at, \
        dismissed_by FROM catalog_dismissed ORDER BY dismissed_at DESC, id DESC";
    pub const INSERT: &str = "INSERT INTO catalog_dismissed (id, entry_id, steam_server_app_id, \
        slug, name, dismissed_at, dismissed_by) VALUES ($1, $2, $3, $4, $5, $6, $7)";
    pub const FIND: &str = "SELECT id, entry_id, steam_server_app_id, slug, name, dismissed_at, \
        dismissed_by FROM catalog_dismissed \
        WHERE entry_id = $1 OR steam_server_app_id = $2 OR slug = $3 \
        ORDER BY dismissed_at DESC, id DESC LIMIT 1";
    pub const CLEAR: &str = "DELETE FROM catalog_dismissed \
        WHERE entry_id = $1 OR steam_server_app_id = $2 OR slug = $3";
    pub const EXISTING: &str = "SELECT id, name, source_kind, steam_server_app_id, \
        managed_by = $4 AND COALESCE(catalog_entry_id = $1, FALSE) AS follows, \
        COALESCE(former_managed_by = $4 AND former_entry_id = $1, FALSE) AS followed FROM games \
        WHERE (managed_by = $4 AND catalog_entry_id = $1) OR steam_server_app_id = $2 \
        OR (former_managed_by = $4 AND former_entry_id = $1) OR slug = $3 \
        ORDER BY CASE WHEN managed_by = $4 AND catalog_entry_id = $1 THEN 0 \
        WHEN steam_server_app_id = $2 THEN 1 \
        WHEN former_managed_by = $4 AND former_entry_id = $1 THEN 2 ELSE 3 END, id LIMIT 1";
}

macro_rules! bind_keys {
    ($q:expr, $keys:expr) => {
        $q.bind(&$keys.entry_id)
            .bind($keys.steam_server_app_id)
            .bind(&$keys.slug)
    };
}

impl DismissedRepo for SqlDismissedRepo {
    async fn all(&self) -> Result<Vec<DismissedRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::ALL).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::ALL).fetch_all(&p.pool).await?,
        })
    }

    async fn lock_in(&self, tx: &mut Tx) -> Result<(), DbError> {
        if let TxConn::Postgres(c) = tx.conn() {
            sqlx::query(sql::LOCK_PG).execute(c).await?;
        }
        Ok(())
    }

    async fn insert_in(&self, tx: &mut Tx, row: &DismissedRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT)
                    .bind(&row.id)
                    .bind(&row.entry_id)
                    .bind(row.steam_server_app_id)
                    .bind(&row.slug)
                    .bind(&row.name)
                    .bind(&row.dismissed_at)
                    .bind(&row.dismissed_by)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        Ok(())
    }

    async fn find_in(
        &self,
        tx: &mut Tx,
        keys: &EntryKeys,
    ) -> Result<Option<DismissedRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                bind_keys!(sqlx::query_as(sql::FIND), keys)
                    .fetch_optional($c)
                    .await?
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn clear_in(&self, tx: &mut Tx, keys: &EntryKeys) -> Result<u64, DbError> {
        macro_rules! run {
            ($c:expr) => {
                bind_keys!(sqlx::query(sql::CLEAR), keys)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn existing_in(
        &self,
        tx: &mut Tx,
        managed_by: &str,
        keys: &EntryKeys,
    ) -> Result<Option<ExistingGame>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                bind_keys!(sqlx::query_as(sql::EXISTING), keys)
                    .bind(managed_by)
                    .fetch_optional($c)
                    .await?
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }
}
