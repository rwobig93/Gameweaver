//! What Steam says about the games: description, developers, publishers and genres, and when it is
//! asked again. The texts of the catalog entry are in
//! [`GameCatalogRow::applied_info`](super::catalog::GameCatalogRow::applied_info).

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One row of `game_steam_details`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SteamDetailsRow {
    /// The game.
    pub game_id: String,
    /// The Steam app the texts are about.
    pub steam_app_id: i64,
    /// Its description; empty when Steam has none.
    pub description: String,
    /// Developers as a JSON array of text.
    pub developers: String,
    /// Publishers as a JSON array of text.
    pub publishers: String,
    /// Genres as a JSON array of text.
    pub genres: String,
    /// When Steam last answered with a page; null before, also for texts that an earlier release
    /// stored with the game only.
    pub fetched_at: Option<String>,
    /// Answers without a page since then.
    pub failures: i32,
    /// When Steam is asked again; empty for as soon as possible.
    pub next_attempt_at: String,
}

/// Storage for what Steam says about games.
pub trait SteamDetailsRepo: Send + Sync {
    /// Every row.
    fn all(&self) -> impl Future<Output = Result<Vec<SteamDetailsRow>, DbError>> + Send;
    /// The rows of the games with one of `ids`.
    fn for_games(
        &self,
        ids: &[String],
    ) -> impl Future<Output = Result<Vec<SteamDetailsRow>, DbError>> + Send;
    /// The row of one game inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<SteamDetailsRow>, DbError>> + Send;
    /// Insert or replace the row of a game. Fails when the game does not exist.
    fn put_in(
        &self,
        tx: &mut Tx,
        row: &SteamDetailsRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`SteamDetailsRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlSteamDetailsRepo {
    db: Db,
}

impl SqlSteamDetailsRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const SELECT: &str = "SELECT game_id, steam_app_id, description, developers, publishers, \
        genres, fetched_at, failures, next_attempt_at FROM game_steam_details";
    pub const GET: &str = "SELECT game_id, steam_app_id, description, developers, publishers, \
        genres, fetched_at, failures, next_attempt_at FROM game_steam_details WHERE game_id = $1";
    pub const PUT: &str = "INSERT INTO game_steam_details (game_id, steam_app_id, description, \
        developers, publishers, genres, fetched_at, failures, next_attempt_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
        ON CONFLICT (game_id) DO UPDATE SET steam_app_id = excluded.steam_app_id, \
        description = excluded.description, developers = excluded.developers, \
        publishers = excluded.publishers, genres = excluded.genres, \
        fetched_at = excluded.fetched_at, failures = excluded.failures, \
        next_attempt_at = excluded.next_attempt_at";
}

impl SteamDetailsRepo for SqlSteamDetailsRepo {
    async fn all(&self) -> Result<Vec<SteamDetailsRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::SELECT).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::SELECT).fetch_all(&p.pool).await?,
        })
    }

    async fn for_games(&self, ids: &[String]) -> Result<Vec<SteamDetailsRow>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks: Vec<String> = (1..=ids.len()).map(|n| format!("${n}")).collect();
        let text = format!("{} WHERE game_id IN ({})", sql::SELECT, marks.join(", "));
        macro_rules! run {
            ($pool:expr) => {{
                let mut query = sqlx::query_as(sqlx::AssertSqlSafe(text));
                for id in ids {
                    query = query.bind(id);
                }
                query.fetch_all($pool).await?
            }};
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn get_in(&self, tx: &mut Tx, game_id: &str) -> Result<Option<SteamDetailsRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_as(sql::GET)
                    .bind(game_id)
                    .fetch_optional($c)
                    .await?
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn put_in(&self, tx: &mut Tx, row: &SteamDetailsRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::PUT)
                    .bind(&row.game_id)
                    .bind(row.steam_app_id)
                    .bind(&row.description)
                    .bind(&row.developers)
                    .bind(&row.publishers)
                    .bind(&row.genres)
                    .bind(&row.fetched_at)
                    .bind(row.failures)
                    .bind(&row.next_attempt_at)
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
}
