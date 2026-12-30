//! Ports allocated to game servers on a host.
//!
//! A row is one port and one transport (`tcp` or `udp`, never both); the primary key
//! `(host_id, port, protocol)` rejects every overlap on a host. Inserts use
//! `ON CONFLICT DO NOTHING` and report whether the row went in, so a lost race does not abort
//! the surrounding transaction (PostgreSQL would refuse every later statement of it).

use std::future::Future;

use crate::repo::game_servers::Ports;
use crate::{Db, DbError, Tx, TxConn};

/// One allocated port.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct PortAllocation {
    /// The host the port is on.
    pub host_id: String,
    /// Port number.
    pub port: i64,
    /// `tcp` or `udp`.
    pub protocol: String,
    /// The server that holds it.
    pub server_id: String,
    /// `game`, `peer`, `query` or `rcon`.
    pub role: String,
}

/// Storage for port allocations.
pub trait PortAllocationRepo: Send + Sync {
    /// Every allocation on `host_id`, by port and protocol.
    fn for_host_in(
        &self,
        tx: &mut Tx,
        host_id: &str,
    ) -> impl Future<Output = Result<Vec<PortAllocation>, DbError>> + Send;
    /// Every allocation on `host_id` outside a transaction.
    fn for_host(
        &self,
        host_id: &str,
    ) -> impl Future<Output = Result<Vec<PortAllocation>, DbError>> + Send;
    /// The allocations of `server_id`, by role and protocol.
    fn for_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Vec<PortAllocation>, DbError>> + Send;
    /// Insert `allocation`; `false` when the port and transport are taken on the host (or the
    /// server already holds the role). [`DbError::Conflict`] when the host or server is
    /// unknown.
    fn insert_in(
        &self,
        tx: &mut Tx,
        allocation: &PortAllocation,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Remove `allocation`; one that is not stored like that changes nothing.
    fn release_in(
        &self,
        tx: &mut Tx,
        allocation: &PortAllocation,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove every allocation of `server_id`; returns how many.
    fn delete_for_server_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Record the ports on the server row without bumping its version, for a server being
    /// created.
    fn assign_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
        ports: Ports,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the ports on the server row when its version is `expected_version`, and bump
    /// the version; [`DbError::VersionConflict`] otherwise.
    fn set_ports_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
        ports: Ports,
        expected_version: i64,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`PortAllocationRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlPortAllocationRepo {
    db: Db,
}

impl SqlPortAllocationRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const FOR_HOST: &str = "SELECT host_id, port, protocol, server_id, role \
        FROM port_allocations WHERE host_id = $1 ORDER BY port, protocol";
    pub const FOR_SERVER: &str = "SELECT host_id, port, protocol, server_id, role \
        FROM port_allocations WHERE server_id = $1 ORDER BY role, protocol";
    pub const INSERT: &str = "INSERT INTO port_allocations (host_id, port, protocol, server_id, role) \
        VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING";
    pub const RELEASE: &str = "DELETE FROM port_allocations WHERE host_id = $1 AND port = $2 \
        AND protocol = $3 AND server_id = $4 AND role = $5";
    pub const DELETE_FOR_SERVER: &str = "DELETE FROM port_allocations WHERE server_id = $1";
    pub const ASSIGN: &str = "UPDATE game_servers SET game_port = $2, peer_port = $3, \
        query_port = $4, rcon_port = $5 WHERE id = $1";
    pub const SET_PORTS: &str = "UPDATE game_servers SET game_port = $2, peer_port = $3, \
        query_port = $4, rcon_port = $5, updated_at = $6, version = version + 1 \
        WHERE id = $1 AND version = $7";
}

macro_rules! in_tx {
    ($tx:expr, |$conn:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($conn) => $body,
            TxConn::Postgres($conn) => $body,
        }
    };
}

impl PortAllocationRepo for SqlPortAllocationRepo {
    async fn for_host_in(
        &self,
        tx: &mut Tx,
        host_id: &str,
    ) -> Result<Vec<PortAllocation>, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query_as(sql::FOR_HOST)
            .bind(host_id)
            .fetch_all(c)
            .await?))
    }

    async fn for_host(&self, host_id: &str) -> Result<Vec<PortAllocation>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::FOR_HOST)
                    .bind(host_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::FOR_HOST)
                    .bind(host_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn for_server(&self, server_id: &str) -> Result<Vec<PortAllocation>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::FOR_SERVER)
                    .bind(server_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::FOR_SERVER)
                    .bind(server_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn insert_in(&self, tx: &mut Tx, a: &PortAllocation) -> Result<bool, DbError> {
        let affected = in_tx!(tx, |c| sqlx::query(sql::INSERT)
            .bind(&a.host_id)
            .bind(a.port)
            .bind(&a.protocol)
            .bind(&a.server_id)
            .bind(&a.role)
            .execute(c)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn release_in(&self, tx: &mut Tx, a: &PortAllocation) -> Result<(), DbError> {
        in_tx!(tx, |c| sqlx::query(sql::RELEASE)
            .bind(&a.host_id)
            .bind(a.port)
            .bind(&a.protocol)
            .bind(&a.server_id)
            .bind(&a.role)
            .execute(c)
            .await?
            .rows_affected());
        Ok(())
    }

    async fn delete_for_server_in(&self, tx: &mut Tx, server_id: &str) -> Result<u64, DbError> {
        Ok(in_tx!(tx, |c| sqlx::query(sql::DELETE_FOR_SERVER)
            .bind(server_id)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn assign_in(&self, tx: &mut Tx, server_id: &str, ports: Ports) -> Result<(), DbError> {
        let affected = in_tx!(tx, |c| sqlx::query(sql::ASSIGN)
            .bind(server_id)
            .bind(ports.game)
            .bind(ports.peer)
            .bind(ports.query)
            .bind(ports.rcon)
            .execute(c)
            .await?
            .rows_affected());
        if affected == 0 {
            return Err(DbError::NotFound);
        }
        Ok(())
    }

    async fn set_ports_in(
        &self,
        tx: &mut Tx,
        server_id: &str,
        ports: Ports,
        expected_version: i64,
        at: &str,
    ) -> Result<(), DbError> {
        let affected = in_tx!(tx, |c| sqlx::query(sql::SET_PORTS)
            .bind(server_id)
            .bind(ports.game)
            .bind(ports.peer)
            .bind(ports.query)
            .bind(ports.rcon)
            .bind(at)
            .bind(expected_version)
            .execute(c)
            .await?
            .rows_affected());
        DbError::expect_version_match(affected)
    }
}
