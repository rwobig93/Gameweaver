//! The license agreements of games that a user accepts for each server.
//!
//! A row goes with its game. A game without one has no license question.

use std::collections::BTreeMap;
use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Storage for the license agreements of games.
pub trait GameLicenseRepo: Send + Sync {
    /// Where the license of a game is published; `None` for a game without one.
    fn url(&self, game_id: &str) -> impl Future<Output = Result<Option<String>, DbError>> + Send;
    /// The addresses of every game that has a license, by game id.
    fn all(&self) -> impl Future<Output = Result<BTreeMap<String, String>, DbError>> + Send;
    /// Set the license of a game, or take it away with `None`. [`DbError::Conflict`] when the
    /// game is unknown.
    fn set_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        url: Option<&str>,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

const URL: &str = "SELECT url FROM game_licenses WHERE game_id = $1";
const ALL: &str = "SELECT game_id, url FROM game_licenses";
const SET: &str = "INSERT INTO game_licenses (game_id, url) VALUES ($1, $2) \
    ON CONFLICT (game_id) DO UPDATE SET url = excluded.url";
const CLEAR: &str = "DELETE FROM game_licenses WHERE game_id = $1";

/// [`GameLicenseRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlGameLicenseRepo {
    db: Db,
}

impl SqlGameLicenseRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

impl GameLicenseRepo for SqlGameLicenseRepo {
    async fn url(&self, game_id: &str) -> Result<Option<String>, DbError> {
        macro_rules! run {
            ($pool:expr) => {
                sqlx::query_scalar(URL)
                    .bind(game_id)
                    .fetch_optional($pool)
                    .await?
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn all(&self) -> Result<BTreeMap<String, String>, DbError> {
        let rows: Vec<(String, String)> = match &self.db {
            Db::Sqlite(p) => sqlx::query_as(ALL).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(ALL).fetch_all(&p.pool).await?,
        };
        Ok(rows.into_iter().collect())
    }

    async fn set_in(&self, tx: &mut Tx, game_id: &str, url: Option<&str>) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                match url {
                    Some(url) => {
                        sqlx::query(SET).bind(game_id).bind(url).execute($c).await?;
                    }
                    None => {
                        sqlx::query(CLEAR).bind(game_id).execute($c).await?;
                    }
                }
            };
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        }
        Ok(())
    }
}
