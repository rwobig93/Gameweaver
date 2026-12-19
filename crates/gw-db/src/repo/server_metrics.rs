//! One-minute rollups of per-server metrics.
//!
//! `minute` is the start of the minute as fixed-width RFC 3339 UTC text, so string
//! comparison orders it. Player and network columns are `None` when the game or the host
//! cannot report them.

use std::future::Future;

use crate::{Db, DbError};

/// One row of `server_metrics_1m`.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct ServerMetricsRow {
    /// Game server id.
    pub server_id: String,
    /// Start of the minute.
    pub minute: String,
    /// Average CPU use as a percentage of one core.
    pub cpu_avg: f64,
    /// Average resident memory, in bytes.
    pub ram_avg: i64,
    /// Average players online, when the game reports it.
    pub players_avg: Option<f64>,
    /// Average receive rate in bytes per second, when the host accounts it.
    pub rx_avg: Option<i64>,
    /// Average send rate in bytes per second, when the host accounts it.
    pub tx_avg: Option<i64>,
}

/// Storage for server metric rollups.
pub trait ServerMetricsRepo: Send + Sync {
    /// Insert the rows, replacing a row of the same server and minute.
    fn upsert(&self, rows: &[ServerMetricsRow])
    -> impl Future<Output = Result<(), DbError>> + Send;
    /// Rows of `server_id` from `from` (inclusive) up to `to` (exclusive), oldest first.
    fn range(
        &self,
        server_id: &str,
        from: &str,
        to: &str,
    ) -> impl Future<Output = Result<Vec<ServerMetricsRow>, DbError>> + Send;
    /// Delete rows of minutes before `cutoff`; returns how many.
    fn delete_before(&self, cutoff: &str) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`ServerMetricsRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlServerMetricsRepo {
    db: Db,
}

impl SqlServerMetricsRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const UPSERT: &str = "INSERT INTO server_metrics_1m \
        (server_id, minute, cpu_avg, ram_avg, players_avg, rx_avg, tx_avg) \
        VALUES ($1, $2, $3, $4, $5, $6, $7) \
        ON CONFLICT (server_id, minute) DO UPDATE SET cpu_avg = excluded.cpu_avg, \
        ram_avg = excluded.ram_avg, players_avg = excluded.players_avg, \
        rx_avg = excluded.rx_avg, tx_avg = excluded.tx_avg";
    pub const RANGE: &str = "SELECT server_id, minute, cpu_avg, ram_avg, players_avg, rx_avg, tx_avg \
        FROM server_metrics_1m WHERE server_id = $1 AND minute >= $2 AND minute < $3 \
        ORDER BY minute";
    pub const DELETE_BEFORE: &str = "DELETE FROM server_metrics_1m WHERE minute < $1";
}

impl ServerMetricsRepo for SqlServerMetricsRepo {
    async fn upsert(&self, rows: &[ServerMetricsRow]) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        let rows = rows.to_vec();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    for row in &rows {
                        macro_rules! run {
                            ($c:expr) => {
                                sqlx::query(sql::UPSERT)
                                    .bind(&row.server_id)
                                    .bind(&row.minute)
                                    .bind(row.cpu_avg)
                                    .bind(row.ram_avg)
                                    .bind(row.players_avg)
                                    .bind(row.rx_avg)
                                    .bind(row.tx_avg)
                                    .execute($c)
                                    .await?
                                    .rows_affected()
                            };
                        }
                        match tx.conn() {
                            crate::TxConn::Sqlite(c) => run!(c),
                            crate::TxConn::Postgres(c) => run!(c),
                        };
                    }
                    Ok(())
                })
            })
            .await
    }

    async fn range(
        &self,
        server_id: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<ServerMetricsRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::RANGE)
                    .bind(server_id)
                    .bind(from)
                    .bind(to)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::RANGE)
                    .bind(server_id)
                    .bind(from)
                    .bind(to)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn delete_before(&self, cutoff: &str) -> Result<u64, DbError> {
        macro_rules! run {
            ($e:expr) => {
                sqlx::query(sql::DELETE_BEFORE)
                    .bind(cutoff)
                    .execute($e)
                    .await?
                    .rows_affected()
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.writer),
            Db::Postgres(p) => run!(&p.pool),
        })
    }
}
