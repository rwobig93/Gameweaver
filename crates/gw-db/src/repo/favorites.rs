//! Servers users marked as favourites. Rows go with the user or the server.

use std::future::Future;

use crate::{Db, DbError};

/// Storage for favourites.
pub trait FavoriteRepo: Send + Sync {
    /// Mark `server_id` as a favourite of `user_id`; marking it again is a no-op.
    /// [`DbError::Conflict`] when the user or the server does not exist.
    fn add(
        &self,
        user_id: &str,
        server_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Remove the mark; returns whether there was one.
    fn remove(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Ids of the favourite servers of `user_id`, oldest mark first.
    fn server_ids(
        &self,
        user_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
}

/// [`FavoriteRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlFavoriteRepo {
    db: Db,
}

impl SqlFavoriteRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const ADD: &str = "INSERT INTO favorites (user_id, server_id, created_at) \
        VALUES ($1, $2, $3) ON CONFLICT (user_id, server_id) DO NOTHING";
    pub const REMOVE: &str = "DELETE FROM favorites WHERE user_id = $1 AND server_id = $2";
    pub const LIST: &str =
        "SELECT server_id FROM favorites WHERE user_id = $1 ORDER BY created_at, server_id";
}

impl FavoriteRepo for SqlFavoriteRepo {
    async fn add(&self, user_id: &str, server_id: &str, at: &str) -> Result<(), DbError> {
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(sql::ADD)
                    .bind(user_id)
                    .bind(server_id)
                    .bind(at)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                sqlx::query(sql::ADD)
                    .bind(user_id)
                    .bind(server_id)
                    .bind(at)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn remove(&self, user_id: &str, server_id: &str) -> Result<bool, DbError> {
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::REMOVE)
                .bind(user_id)
                .bind(server_id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::REMOVE)
                .bind(user_id)
                .bind(server_id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn server_ids(&self, user_id: &str) -> Result<Vec<String>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::LIST)
                    .bind(user_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::LIST)
                    .bind(user_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }
}
