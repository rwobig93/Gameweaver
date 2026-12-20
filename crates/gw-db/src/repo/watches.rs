//! Accounts watching a server or a host, which decides who hears about its events. Rows go
//! with the user or the entity; owners need no row.

use std::future::Future;

use crate::{Db, DbError};

/// What can be watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    /// A game server.
    Server,
    /// A host.
    Host,
}

struct Statements {
    add: &'static str,
    remove: &'static str,
    watching: &'static str,
    watchers: &'static str,
}

impl WatchKind {
    fn sql(self) -> Statements {
        match self {
            Self::Server => Statements {
                add: "INSERT INTO server_watches (server_id, user_id, created_at) \
                    VALUES ($1, $2, $3) ON CONFLICT (server_id, user_id) DO NOTHING",
                remove: "DELETE FROM server_watches WHERE server_id = $1 AND user_id = $2",
                watching: "SELECT COUNT(*) FROM server_watches \
                    WHERE server_id = $1 AND user_id = $2",
                watchers: "SELECT user_id FROM server_watches WHERE server_id = $1 \
                    ORDER BY user_id",
            },
            Self::Host => Statements {
                add: "INSERT INTO host_watches (host_id, user_id, created_at) \
                    VALUES ($1, $2, $3) ON CONFLICT (host_id, user_id) DO NOTHING",
                remove: "DELETE FROM host_watches WHERE host_id = $1 AND user_id = $2",
                watching: "SELECT COUNT(*) FROM host_watches \
                    WHERE host_id = $1 AND user_id = $2",
                watchers: "SELECT user_id FROM host_watches WHERE host_id = $1 \
                    ORDER BY user_id",
            },
        }
    }
}

/// Storage for watches.
pub trait WatchRepo: Send + Sync {
    /// Start watching; watching again is a no-op. [`DbError::Conflict`] when the user or the
    /// entity does not exist.
    fn add(
        &self,
        kind: WatchKind,
        entity_id: &str,
        user_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Stop watching; returns whether there was a watch.
    fn remove(
        &self,
        kind: WatchKind,
        entity_id: &str,
        user_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Whether `user_id` watches the entity.
    fn watching(
        &self,
        kind: WatchKind,
        entity_id: &str,
        user_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Ids of the accounts watching the entity.
    fn watchers(
        &self,
        kind: WatchKind,
        entity_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
}

/// [`WatchRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlWatchRepo {
    db: Db,
}

impl SqlWatchRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

impl WatchRepo for SqlWatchRepo {
    async fn add(
        &self,
        kind: WatchKind,
        entity_id: &str,
        user_id: &str,
        at: &str,
    ) -> Result<(), DbError> {
        let sql = kind.sql().add;
        match &self.db {
            Db::Sqlite(p) => {
                sqlx::query(sql)
                    .bind(entity_id)
                    .bind(user_id)
                    .bind(at)
                    .execute(&p.writer)
                    .await?;
            }
            Db::Postgres(p) => {
                sqlx::query(sql)
                    .bind(entity_id)
                    .bind(user_id)
                    .bind(at)
                    .execute(&p.pool)
                    .await?;
            }
        }
        Ok(())
    }

    async fn remove(
        &self,
        kind: WatchKind,
        entity_id: &str,
        user_id: &str,
    ) -> Result<bool, DbError> {
        let sql = kind.sql().remove;
        let affected = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql)
                .bind(entity_id)
                .bind(user_id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql)
                .bind(entity_id)
                .bind(user_id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(affected > 0)
    }

    async fn watching(
        &self,
        kind: WatchKind,
        entity_id: &str,
        user_id: &str,
    ) -> Result<bool, DbError> {
        let sql = kind.sql().watching;
        let count: i64 = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql)
                    .bind(entity_id)
                    .bind(user_id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql)
                    .bind(entity_id)
                    .bind(user_id)
                    .fetch_one(&p.pool)
                    .await?
            }
        };
        Ok(count > 0)
    }

    async fn watchers(&self, kind: WatchKind, entity_id: &str) -> Result<Vec<String>, DbError> {
        let sql = kind.sql().watchers;
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql)
                    .bind(entity_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql)
                    .bind(entity_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }
}
