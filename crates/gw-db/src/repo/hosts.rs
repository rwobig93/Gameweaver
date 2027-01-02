//! Woven hosts: one row per enrolled host.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. SQL uses `$n`
//! placeholders, which both dialects accept.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `hosts`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct HostRow {
    /// Row id (`UUIDv7`); also the common name of the host's client certificates.
    pub id: String,
    /// Name shown in the UI.
    pub name: String,
    /// The account that enrolled the host; `None` once that account is deleted.
    pub owner_id: Option<String>,
    /// Disabled hosts are refused on connect; their certificates are revoked.
    pub enabled: bool,
    /// Operating system reported by Woven.
    pub os: String,
    /// CPU architecture reported by Woven.
    pub arch: String,
    /// Woven version reported by Woven.
    pub woven_version: String,
    /// Last time the host was seen connected.
    pub last_seen_at: Option<String>,
    /// Enrollment time.
    pub created_at: String,
}

/// Storage for hosts.
pub trait HostRepo: Send + Sync {
    /// Insert a host; [`DbError::Conflict`] when the id exists or the owner is unknown.
    fn create_in(
        &self,
        tx: &mut Tx,
        host: &HostRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// One host; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<HostRow, DbError>> + Send;
    /// One host inside `tx`; [`DbError::NotFound`] when the id is unknown.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<HostRow, DbError>> + Send;
    /// Every host, oldest first.
    fn list(&self) -> impl Future<Output = Result<Vec<HostRow>, DbError>> + Send;
    /// Enable or disable a host; [`DbError::NotFound`] when the id is unknown.
    fn set_enabled_in(
        &self,
        tx: &mut Tx,
        id: &str,
        enabled: bool,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record when the host was last seen; [`DbError::NotFound`] when the id is unknown.
    fn set_last_seen(&self, id: &str, at: &str)
    -> impl Future<Output = Result<(), DbError>> + Send;
    /// Delete a host; [`DbError::NotFound`] when the id is unknown.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`HostRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlHostRepo {
    db: Db,
}

impl SqlHostRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! columns {
    () => {
        "id, name, owner_id, enabled, os, arch, woven_version, last_seen_at, created_at"
    };
}

mod sql {
    pub const INSERT: &str = concat!(
        "INSERT INTO hosts (",
        columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
    );
    pub const GET: &str = concat!("SELECT ", columns!(), " FROM hosts WHERE id = $1");
    pub const LIST: &str = concat!("SELECT ", columns!(), " FROM hosts ORDER BY created_at, id");
    pub const SET_ENABLED: &str = "UPDATE hosts SET enabled = $2 WHERE id = $1";
    pub const SET_SEEN: &str = "UPDATE hosts SET last_seen_at = $2 WHERE id = $1";
    pub const DELETE: &str = "DELETE FROM hosts WHERE id = $1";
}

fn one(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

impl HostRepo for SqlHostRepo {
    async fn create_in(&self, tx: &mut Tx, host: &HostRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::INSERT)
                    .bind(&host.id)
                    .bind(&host.name)
                    .bind(&host.owner_id)
                    .bind(host.enabled)
                    .bind(&host.os)
                    .bind(&host.arch)
                    .bind(&host.woven_version)
                    .bind(&host.last_seen_at)
                    .bind(&host.created_at)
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

    async fn get(&self, id: &str) -> Result<HostRow, DbError> {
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

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<HostRow, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
            TxConn::Postgres(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
        })
    }

    async fn list(&self) -> Result<Vec<HostRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::LIST).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::LIST).fetch_all(&p.pool).await?,
        })
    }

    async fn set_enabled_in(&self, tx: &mut Tx, id: &str, enabled: bool) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::SET_ENABLED)
                    .bind(id)
                    .bind(enabled)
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

    async fn set_last_seen(&self, id: &str, at: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($e:expr) => {
                sqlx::query(sql::SET_SEEN)
                    .bind(id)
                    .bind(at)
                    .execute($e)
                    .await?
                    .rows_affected()
            };
        }
        one(match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::DELETE)
                    .bind(id)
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
}

/// What a host reports about itself and the settings the server keeps per host: one row of
/// `hosts`, columns added after enrollment.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct HostTelemetryRow {
    /// Host id.
    pub id: String,
    /// The latest inventory as JSON text, once Woven has reported one.
    pub inventory_json: Option<String>,
    /// When the inventory arrived.
    pub inventory_at: Option<String>,
    /// How Woven is installed (`tarball`, `deb`, ...); empty before the first inventory.
    pub install_kind: String,
    /// Target triple of the Woven binary; empty before the first inventory.
    pub target: String,
    /// Versions the host's updater rolled back or failed to apply, as a JSON array.
    pub failed_versions: String,
    /// Port ranges the server may allocate from, such as `27015-27050,7777-7800`.
    pub port_ranges: String,
    /// `public` or `private`; who may create servers on the host.
    pub visibility: String,
    /// What its Woven announced it can do, as a JSON array.
    pub capabilities: String,
}

/// What `hello` told the server about a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostHello<'a> {
    /// Operating system family.
    pub os: &'a str,
    /// CPU architecture.
    pub arch: &'a str,
    /// Woven release.
    pub woven_version: &'a str,
    /// Failed update versions as a JSON array.
    pub failed_versions: &'a str,
    /// What it can do, as a JSON array.
    pub capabilities: &'a str,
}

/// What an inventory told the server about a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInventory<'a> {
    /// The inventory as JSON text.
    pub json: &'a str,
    /// When it arrived.
    pub at: &'a str,
    /// Install kind from its build info; empty when not reported.
    pub install_kind: &'a str,
    /// Target triple from its build info; empty when not reported.
    pub target: &'a str,
}

/// Telemetry and editable settings of hosts.
pub trait HostTelemetryRepo: Send + Sync {
    /// One host's telemetry columns; [`DbError::NotFound`] when the id is unknown.
    fn telemetry(&self, id: &str)
    -> impl Future<Output = Result<HostTelemetryRow, DbError>> + Send;
    /// One host's telemetry columns inside `tx`; [`DbError::NotFound`] when the id is unknown.
    fn telemetry_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<HostTelemetryRow, DbError>> + Send;
    /// Every host's telemetry columns.
    fn list_telemetry(&self)
    -> impl Future<Output = Result<Vec<HostTelemetryRow>, DbError>> + Send;
    /// Record what `hello` reported; [`DbError::NotFound`] when the id is unknown.
    fn set_hello(
        &self,
        id: &str,
        hello: &HostHello<'_>,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the latest inventory; [`DbError::NotFound`] when the id is unknown.
    fn set_inventory(
        &self,
        id: &str,
        inventory: &HostInventory<'_>,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Rename a host; [`DbError::NotFound`] when the id is unknown.
    fn set_name_in(
        &self,
        tx: &mut Tx,
        id: &str,
        name: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set the port ranges; [`DbError::NotFound`] when the id is unknown.
    fn set_port_ranges_in(
        &self,
        tx: &mut Tx,
        id: &str,
        ranges: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set the owner column; `false` without a change when it names `owner_id` already or the id
    /// is unknown. [`DbError::Conflict`] when the account does not exist.
    fn set_owner_in(
        &self,
        tx: &mut Tx,
        id: &str,
        owner_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
}

mod telemetry_sql {
    pub const GET: &str = "SELECT id, inventory_json, inventory_at, install_kind, target, failed_versions, port_ranges, visibility, capabilities FROM hosts WHERE id = $1";
    pub const LIST: &str = "SELECT id, inventory_json, inventory_at, install_kind, target, failed_versions, port_ranges, visibility, capabilities FROM hosts ORDER BY created_at, id";
    pub const SET_HELLO: &str = "UPDATE hosts SET os = $2, arch = $3, woven_version = $4, failed_versions = $5, capabilities = $6 WHERE id = $1";
    pub const SET_INVENTORY: &str = "UPDATE hosts SET inventory_json = $2, inventory_at = $3, install_kind = $4, target = $5 WHERE id = $1";
    pub const SET_NAME: &str = "UPDATE hosts SET name = $2 WHERE id = $1";
    pub const SET_PORT_RANGES: &str = "UPDATE hosts SET port_ranges = $2 WHERE id = $1";
    pub const SET_OWNER: &str =
        "UPDATE hosts SET owner_id = $2 WHERE id = $1 AND (owner_id IS NULL OR owner_id <> $2)";
}

impl HostTelemetryRepo for SqlHostRepo {
    async fn telemetry(&self, id: &str) -> Result<HostTelemetryRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(telemetry_sql::GET)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(telemetry_sql::GET)
                    .bind(id)
                    .fetch_one(&p.pool)
                    .await?
            }
        })
    }

    async fn telemetry_in(&self, tx: &mut Tx, id: &str) -> Result<HostTelemetryRow, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_as(telemetry_sql::GET)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_as(telemetry_sql::GET)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn list_telemetry(&self) -> Result<Vec<HostTelemetryRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(telemetry_sql::LIST)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(telemetry_sql::LIST)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn set_hello(&self, id: &str, hello: &HostHello<'_>) -> Result<(), DbError> {
        macro_rules! run {
            ($e:expr) => {
                sqlx::query(telemetry_sql::SET_HELLO)
                    .bind(id)
                    .bind(hello.os)
                    .bind(hello.arch)
                    .bind(hello.woven_version)
                    .bind(hello.failed_versions)
                    .bind(hello.capabilities)
                    .execute($e)
                    .await?
                    .rows_affected()
            };
        }
        one(match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn set_inventory(&self, id: &str, inventory: &HostInventory<'_>) -> Result<(), DbError> {
        macro_rules! run {
            ($e:expr) => {
                sqlx::query(telemetry_sql::SET_INVENTORY)
                    .bind(id)
                    .bind(inventory.json)
                    .bind(inventory.at)
                    .bind(inventory.install_kind)
                    .bind(inventory.target)
                    .execute($e)
                    .await?
                    .rows_affected()
            };
        }
        one(match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn set_name_in(&self, tx: &mut Tx, id: &str, name: &str) -> Result<(), DbError> {
        set_text_in(tx, telemetry_sql::SET_NAME, id, name).await
    }

    async fn set_port_ranges_in(&self, tx: &mut Tx, id: &str, ranges: &str) -> Result<(), DbError> {
        set_text_in(tx, telemetry_sql::SET_PORT_RANGES, id, ranges).await
    }

    async fn set_owner_in(&self, tx: &mut Tx, id: &str, owner_id: &str) -> Result<bool, DbError> {
        match set_text_in(tx, telemetry_sql::SET_OWNER, id, owner_id).await {
            Ok(()) => Ok(true),
            Err(DbError::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

async fn set_text_in(tx: &mut Tx, sql: &'static str, id: &str, value: &str) -> Result<(), DbError> {
    macro_rules! run {
        ($c:expr) => {
            sqlx::query(sql)
                .bind(id)
                .bind(value)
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
