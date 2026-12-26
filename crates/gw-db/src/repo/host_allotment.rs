//! Who may create servers on a host and how many fit: visibility, server limits and
//! resource reserves, stored as columns of `hosts`, plus the counts of servers they limit.
//!
//! [`HostAllotmentRepo::lock_in`] serializes creates on one host: PostgreSQL locks the host
//! row until the transaction ends, SQLite transactions already hold the single writer.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Servers of every account are welcome.
pub const VISIBILITY_PUBLIC: &str = "public";
/// Only accounts with a grant on the host create servers on it.
pub const VISIBILITY_PRIVATE: &str = "private";

/// The allotment columns of one host.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct AllotmentRow {
    /// Host id.
    pub id: String,
    /// [`VISIBILITY_PUBLIC`] or [`VISIBILITY_PRIVATE`].
    pub visibility: String,
    /// Most servers on the host; `None` for no limit.
    pub max_servers: Option<i64>,
    /// Most servers of one account on the host; `None` for no limit.
    pub max_servers_per_user: Option<i64>,
    /// Percent of CPU kept free, 0 to 100.
    pub reserve_cpu_pct: i64,
    /// Memory kept free, in MB.
    pub reserve_ram_mb: i64,
    /// Disk space kept free, in GB.
    pub reserve_disk_gb: i64,
}

/// How many servers a host has and how many accounts own them.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct UsageRow {
    /// Host id.
    pub host_id: String,
    /// Servers on the host.
    pub servers: i64,
    /// Distinct owners of those servers.
    pub users: i64,
}

/// Storage for host allotments.
pub trait HostAllotmentRepo: Send + Sync {
    /// One host's allotment; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<AllotmentRow, DbError>> + Send;
    /// One host's allotment inside `tx`; [`DbError::NotFound`] when the id is unknown.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<AllotmentRow, DbError>> + Send;
    /// Every host's allotment.
    fn list(&self) -> impl Future<Output = Result<Vec<AllotmentRow>, DbError>> + Send;
    /// Lock the host against concurrent creates until `tx` ends;
    /// [`DbError::NotFound`] when the id is unknown.
    fn lock_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Replace the allotment of `row.id`; [`DbError::NotFound`] when the id is unknown.
    fn set_in(
        &self,
        tx: &mut Tx,
        row: &AllotmentRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set only the visibility; [`DbError::NotFound`] when the id is unknown.
    fn set_visibility_in(
        &self,
        tx: &mut Tx,
        id: &str,
        visibility: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Servers and owners of `host_id` inside `tx`.
    fn usage_in(
        &self,
        tx: &mut Tx,
        host_id: &str,
    ) -> impl Future<Output = Result<UsageRow, DbError>> + Send;
    /// Servers of `owner_id` on `host_id` inside `tx`.
    fn owned_in(
        &self,
        tx: &mut Tx,
        host_id: &str,
        owner_id: &str,
    ) -> impl Future<Output = Result<i64, DbError>> + Send;
    /// Servers and owners of every host that has a server.
    fn usage_all(&self) -> impl Future<Output = Result<Vec<UsageRow>, DbError>> + Send;
    /// Servers of `owner_id` per host, for the hosts where there are any.
    fn owned_all(
        &self,
        owner_id: &str,
    ) -> impl Future<Output = Result<Vec<(String, i64)>, DbError>> + Send;
}

/// [`HostAllotmentRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlHostAllotmentRepo {
    db: Db,
}

impl SqlHostAllotmentRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, visibility, max_servers, max_servers_per_user, reserve_cpu_pct, reserve_ram_mb, reserve_disk_gb"
    };
}

mod sql {
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM hosts WHERE id = $1");
    pub const LIST: &str = concat!("SELECT ", columns!(), " FROM hosts ORDER BY created_at, id");
    pub const LOCK_PG: &str = "SELECT id FROM hosts WHERE id = $1 FOR UPDATE";
    pub const LOCK_SQLITE: &str = "SELECT id FROM hosts WHERE id = $1";
    pub const SET: &str = "UPDATE hosts SET visibility = $2, max_servers = $3, \
        max_servers_per_user = $4, reserve_cpu_pct = $5, reserve_ram_mb = $6, \
        reserve_disk_gb = $7 WHERE id = $1";
    pub const SET_VISIBILITY: &str = "UPDATE hosts SET visibility = $2 WHERE id = $1";
    pub const USAGE_ONE: &str = "SELECT CAST($1 AS TEXT) AS host_id, COUNT(*) AS servers, \
        COUNT(DISTINCT owner_id) AS users FROM game_servers WHERE host_id = $1";
    pub const OWNED_ONE: &str =
        "SELECT COUNT(*) FROM game_servers WHERE host_id = $1 AND owner_id = $2";
    pub const USAGE_ALL: &str = "SELECT host_id, COUNT(*) AS servers, \
        COUNT(DISTINCT owner_id) AS users FROM game_servers GROUP BY host_id";
    pub const OWNED_ALL: &str = "SELECT host_id, COUNT(*) FROM game_servers \
        WHERE owner_id = $1 GROUP BY host_id";
}

fn one(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

impl HostAllotmentRepo for SqlHostAllotmentRepo {
    async fn get(&self, id: &str) -> Result<AllotmentRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => sqlx::query_as(sql::GET).bind(id).fetch_one(&p.pool).await?,
        })
    }

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<AllotmentRow, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
            TxConn::Postgres(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
        })
    }

    async fn list(&self) -> Result<Vec<AllotmentRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::LIST).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::LIST).fetch_all(&p.pool).await?,
        })
    }

    async fn lock_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        let found: Option<String> = match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_scalar(sql::LOCK_SQLITE)
                    .bind(id)
                    .fetch_optional(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_scalar(sql::LOCK_PG)
                    .bind(id)
                    .fetch_optional(c)
                    .await?
            }
        };
        found.map(|_| ()).ok_or(DbError::NotFound)
    }

    async fn set_in(&self, tx: &mut Tx, row: &AllotmentRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::SET)
                    .bind(&row.id)
                    .bind(&row.visibility)
                    .bind(row.max_servers)
                    .bind(row.max_servers_per_user)
                    .bind(row.reserve_cpu_pct)
                    .bind(row.reserve_ram_mb)
                    .bind(row.reserve_disk_gb)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn set_visibility_in(
        &self,
        tx: &mut Tx,
        id: &str,
        visibility: &str,
    ) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::SET_VISIBILITY)
                    .bind(id)
                    .bind(visibility)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn usage_in(&self, tx: &mut Tx, host_id: &str) -> Result<UsageRow, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_as(sql::USAGE_ONE)
                    .bind(host_id)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_as(sql::USAGE_ONE)
                    .bind(host_id)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn owned_in(&self, tx: &mut Tx, host_id: &str, owner_id: &str) -> Result<i64, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_scalar(sql::OWNED_ONE)
                    .bind(host_id)
                    .bind(owner_id)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_scalar(sql::OWNED_ONE)
                    .bind(host_id)
                    .bind(owner_id)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn usage_all(&self) -> Result<Vec<UsageRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::USAGE_ALL).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::USAGE_ALL).fetch_all(&p.pool).await?,
        })
    }

    async fn owned_all(&self, owner_id: &str) -> Result<Vec<(String, i64)>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::OWNED_ALL)
                    .bind(owner_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::OWNED_ALL)
                    .bind(owner_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }
}
