//! Mods of games (`mods`) and the mods of each game server (`server_mods`).
//!
//! A `mods` row is shared by every server of its game; `server_mods` holds what one server has:
//! the state of its last mod command, the version its host reported, and the enabled flag and
//! load order users set. Deleting a server or a mod deletes its `server_mods` rows.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Mod sources a row may hold.
pub const SOURCES: [&str; 3] = ["workshop", "manual", "modrinth"];
/// A Steam Workshop item.
pub const SOURCE_WORKSHOP: &str = "workshop";
/// A file of the game's file store.
pub const SOURCE_MANUAL: &str = "manual";

/// The mod command of the row is running: an install or update.
pub const STATE_INSTALLING: &str = "installing";
/// The host reported the mod installed.
pub const STATE_INSTALLED: &str = "installed";
/// The last install failed and nothing is installed.
pub const STATE_FAILED: &str = "failed";
/// The uninstall command of the row is running.
pub const STATE_UNINSTALLING: &str = "uninstalling";

/// One row of `mods`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ModRow {
    /// Mod id.
    pub id: String,
    /// The game the mod belongs to.
    pub game_id: String,
    /// One of [`SOURCES`].
    pub source: String,
    /// Workshop item id, or the file name of a manual mod.
    pub external_id: String,
    /// Display name.
    pub name: String,
    /// Newest version known: the workshop `time_updated` or the version of the newest file.
    pub latest_version: String,
    /// When `latest_version` was last checked.
    pub latest_checked_at: Option<String>,
    /// The newest file of a manual mod.
    pub file_id: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// One row of `server_mods`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ServerModRow {
    /// The server.
    pub server_id: String,
    /// The mod.
    pub mod_id: String,
    /// One of the `STATE_*` values.
    pub state: String,
    /// Version the host reported after the last install; empty before.
    pub installed_version: String,
    /// The user wants the mod loaded.
    pub enabled: bool,
    /// Position among the server's mods, lowest first.
    pub load_order: i64,
    /// The last mod command for this row.
    pub command_id: Option<String>,
    /// Why the last command failed; empty otherwise.
    pub last_error: String,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// A `server_mods` row with its mod.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ServerModView {
    /// The server's row.
    #[sqlx(flatten)]
    pub server_mod: ServerModRow,
    /// The mod's game.
    pub game_id: String,
    /// One of [`SOURCES`].
    pub source: String,
    /// Workshop item id or file name.
    pub external_id: String,
    /// Display name.
    pub name: String,
    /// Newest version known.
    pub latest_version: String,
    /// When `latest_version` was last checked.
    pub latest_checked_at: Option<String>,
    /// The newest file of a manual mod.
    pub file_id: Option<String>,
}

/// Storage for mods and server mods.
pub trait ModRepo: Send + Sync {
    /// The mod of `game_id` with `source` and `external_id`.
    fn find(
        &self,
        game_id: &str,
        source: &str,
        external_id: &str,
    ) -> impl Future<Output = Result<Option<ModRow>, DbError>> + Send;
    /// The mod `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<ModRow>, DbError>> + Send;
    /// Store `row` inside `tx`; [`DbError::Conflict`] when the game already has the mod.
    fn create_in(
        &self,
        tx: &mut Tx,
        row: &ModRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record the newest version of mod `id` (and the newest file of a manual mod).
    fn set_latest(
        &self,
        id: &str,
        latest_version: &str,
        file_id: Option<&str>,
        checked_at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Mods of `source` that at least one server has.
    fn in_use(&self, source: &str) -> impl Future<Output = Result<Vec<ModRow>, DbError>> + Send;
    /// Id and version of the newest file of `game_id` named `filename`.
    fn newest_file_named(
        &self,
        game_id: &str,
        filename: &str,
    ) -> impl Future<Output = Result<Option<(String, String)>, DbError>> + Send;
    /// The mods of `server_id` by load order.
    fn for_server(
        &self,
        server_id: &str,
    ) -> impl Future<Output = Result<Vec<ServerModView>, DbError>> + Send;
    /// One mod of `server_id`.
    fn server_mod(
        &self,
        server_id: &str,
        mod_id: &str,
    ) -> impl Future<Output = Result<Option<ServerModView>, DbError>> + Send;
    /// Insert `row` or replace the state, command and error of an existing one inside `tx`;
    /// the installed version, flags and order of an existing row stay.
    fn put_in(
        &self,
        tx: &mut Tx,
        row: &ServerModRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Settle the row whose last command is `command_id`: its state, error and (when given)
    /// installed version. `false` when no row has that command any more.
    fn settle(
        &self,
        command_id: &str,
        state: &str,
        installed_version: Option<&str>,
        last_error: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete the row whose last command is `command_id`.
    fn delete_by_command(
        &self,
        command_id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Set the enabled flag and load order of one server mod.
    fn set_options(
        &self,
        server_id: &str,
        mod_id: &str,
        enabled: bool,
        load_order: i64,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Rows whose command has not been settled (installing or uninstalling).
    fn unsettled(&self) -> impl Future<Output = Result<Vec<ServerModRow>, DbError>> + Send;
    /// Ids of the servers that have mod `mod_id`.
    fn servers_with(
        &self,
        mod_id: &str,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
}

/// [`ModRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlModRepo {
    db: Db,
}

impl SqlModRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! mod_columns {
    () => {
        "id, game_id, source, external_id, name, latest_version, latest_checked_at, file_id, created_at, updated_at"
    };
}

macro_rules! view_select {
    () => {
        "SELECT s.server_id, s.mod_id, s.state, s.installed_version, s.enabled, s.load_order, \
         s.command_id, s.last_error, s.created_at, s.updated_at, m.game_id, m.source, \
         m.external_id, m.name, m.latest_version, m.latest_checked_at, m.file_id \
         FROM server_mods s JOIN mods m ON m.id = s.mod_id "
    };
}

macro_rules! server_mod_columns {
    () => {
        "server_id, mod_id, state, installed_version, enabled, load_order, command_id, last_error, created_at, updated_at"
    };
}

mod sql {
    pub const FIND_SQLITE: &str = concat!(
        "SELECT ",
        mod_columns!(),
        " FROM mods WHERE game_id = ? AND source = ? AND external_id = ?"
    );
    pub const FIND_PG: &str = concat!(
        "SELECT ",
        mod_columns!(),
        " FROM mods WHERE game_id = $1 AND source = $2 AND external_id = $3"
    );
    pub const GET_SQLITE: &str = concat!("SELECT ", mod_columns!(), " FROM mods WHERE id = ?");
    pub const GET_PG: &str = concat!("SELECT ", mod_columns!(), " FROM mods WHERE id = $1");
    pub const INSERT_SQLITE: &str = concat!(
        "INSERT INTO mods (",
        mod_columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    );
    pub const INSERT_PG: &str = concat!(
        "INSERT INTO mods (",
        mod_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"
    );
    pub const LATEST_SQLITE: &str = "UPDATE mods SET latest_version = ?, file_id = COALESCE(?, file_id), latest_checked_at = ?, updated_at = ? WHERE id = ?";
    pub const LATEST_PG: &str = "UPDATE mods SET latest_version = $1, file_id = COALESCE($2, file_id), latest_checked_at = $3, updated_at = $4 WHERE id = $5";
    pub const IN_USE_SQLITE: &str = concat!(
        "SELECT ",
        mod_columns!(),
        " FROM mods WHERE source = ? AND EXISTS (SELECT 1 FROM server_mods s WHERE s.mod_id = mods.id) ORDER BY id"
    );
    pub const IN_USE_PG: &str = concat!(
        "SELECT ",
        mod_columns!(),
        " FROM mods WHERE source = $1 AND EXISTS (SELECT 1 FROM server_mods s WHERE s.mod_id = mods.id) ORDER BY id"
    );
    pub const NEWEST_FILE_SQLITE: &str = "SELECT id, version FROM game_files WHERE game_id = ? AND filename = ? ORDER BY created_at DESC, id DESC LIMIT 1";
    pub const NEWEST_FILE_PG: &str = "SELECT id, version FROM game_files WHERE game_id = $1 AND filename = $2 ORDER BY created_at DESC, id DESC LIMIT 1";
    pub const FOR_SERVER_SQLITE: &str = concat!(
        view_select!(),
        "WHERE s.server_id = ? ORDER BY s.load_order, m.name, s.mod_id"
    );
    pub const FOR_SERVER_PG: &str = concat!(
        view_select!(),
        "WHERE s.server_id = $1 ORDER BY s.load_order, m.name, s.mod_id"
    );
    pub const ONE_SQLITE: &str = concat!(view_select!(), "WHERE s.server_id = ? AND s.mod_id = ?");
    pub const ONE_PG: &str = concat!(view_select!(), "WHERE s.server_id = $1 AND s.mod_id = $2");
    pub const PUT_SQLITE: &str = concat!(
        "INSERT INTO server_mods (",
        server_mod_columns!(),
        ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (server_id, mod_id) DO UPDATE SET \
         state = excluded.state, command_id = excluded.command_id, \
         last_error = excluded.last_error, updated_at = excluded.updated_at"
    );
    pub const PUT_PG: &str = concat!(
        "INSERT INTO server_mods (",
        server_mod_columns!(),
        ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT (server_id, mod_id) DO UPDATE SET \
         state = excluded.state, command_id = excluded.command_id, \
         last_error = excluded.last_error, updated_at = excluded.updated_at"
    );
    pub const SETTLE_SQLITE: &str = "UPDATE server_mods SET state = ?, installed_version = COALESCE(?, installed_version), last_error = ?, updated_at = ? WHERE command_id = ?";
    pub const SETTLE_PG: &str = "UPDATE server_mods SET state = $1, installed_version = COALESCE($2, installed_version), last_error = $3, updated_at = $4 WHERE command_id = $5";
    pub const DELETE_SQLITE: &str = "DELETE FROM server_mods WHERE command_id = ?";
    pub const DELETE_PG: &str = "DELETE FROM server_mods WHERE command_id = $1";
    pub const OPTIONS_SQLITE: &str = "UPDATE server_mods SET enabled = ?, load_order = ?, updated_at = ? WHERE server_id = ? AND mod_id = ?";
    pub const OPTIONS_PG: &str = "UPDATE server_mods SET enabled = $1, load_order = $2, updated_at = $3 WHERE server_id = $4 AND mod_id = $5";
    pub const SERVERS_WITH_SQLITE: &str =
        "SELECT server_id FROM server_mods WHERE mod_id = ? ORDER BY server_id";
    pub const SERVERS_WITH_PG: &str =
        "SELECT server_id FROM server_mods WHERE mod_id = $1 ORDER BY server_id";
    pub const UNSETTLED: &str = concat!(
        "SELECT ",
        server_mod_columns!(),
        " FROM server_mods WHERE state IN ('installing', 'uninstalling') ORDER BY updated_at"
    );
}

macro_rules! bind_mod {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.id)
            .bind(&$r.game_id)
            .bind(&$r.source)
            .bind(&$r.external_id)
            .bind(&$r.name)
            .bind(&$r.latest_version)
            .bind(&$r.latest_checked_at)
            .bind(&$r.file_id)
            .bind(&$r.created_at)
            .bind(&$r.updated_at)
    };
}

macro_rules! bind_server_mod {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.server_id)
            .bind(&$r.mod_id)
            .bind(&$r.state)
            .bind(&$r.installed_version)
            .bind($r.enabled)
            .bind($r.load_order)
            .bind(&$r.command_id)
            .bind(&$r.last_error)
            .bind(&$r.created_at)
            .bind(&$r.updated_at)
    };
}

impl ModRepo for SqlModRepo {
    async fn find(
        &self,
        game_id: &str,
        source: &str,
        external_id: &str,
    ) -> Result<Option<ModRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::FIND_SQLITE)
                    .bind(game_id)
                    .bind(source)
                    .bind(external_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::FIND_PG)
                    .bind(game_id)
                    .bind(source)
                    .bind(external_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn get(&self, id: &str) -> Result<Option<ModRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET_SQLITE)
                    .bind(id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::GET_PG)
                    .bind(id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn create_in(&self, tx: &mut Tx, row: &ModRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_mod!(sqlx::query(sql::INSERT_SQLITE), row)
                    .execute(&mut *c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_mod!(sqlx::query(sql::INSERT_PG), row)
                    .execute(&mut *c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn set_latest(
        &self,
        id: &str,
        latest_version: &str,
        file_id: Option<&str>,
        checked_at: &str,
    ) -> Result<bool, DbError> {
        let done = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::LATEST_SQLITE)
                .bind(latest_version)
                .bind(file_id)
                .bind(checked_at)
                .bind(checked_at)
                .bind(id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::LATEST_PG)
                .bind(latest_version)
                .bind(file_id)
                .bind(checked_at)
                .bind(checked_at)
                .bind(id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(done > 0)
    }

    async fn in_use(&self, source: &str) -> Result<Vec<ModRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::IN_USE_SQLITE)
                    .bind(source)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::IN_USE_PG)
                    .bind(source)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn newest_file_named(
        &self,
        game_id: &str,
        filename: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::NEWEST_FILE_SQLITE)
                    .bind(game_id)
                    .bind(filename)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::NEWEST_FILE_PG)
                    .bind(game_id)
                    .bind(filename)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn for_server(&self, server_id: &str) -> Result<Vec<ServerModView>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::FOR_SERVER_SQLITE)
                    .bind(server_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::FOR_SERVER_PG)
                    .bind(server_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn server_mod(
        &self,
        server_id: &str,
        mod_id: &str,
    ) -> Result<Option<ServerModView>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::ONE_SQLITE)
                    .bind(server_id)
                    .bind(mod_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::ONE_PG)
                    .bind(server_id)
                    .bind(mod_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn put_in(&self, tx: &mut Tx, row: &ServerModRow) -> Result<(), DbError> {
        match tx.conn() {
            TxConn::Sqlite(c) => {
                bind_server_mod!(sqlx::query(sql::PUT_SQLITE), row)
                    .execute(&mut *c)
                    .await?;
            }
            TxConn::Postgres(c) => {
                bind_server_mod!(sqlx::query(sql::PUT_PG), row)
                    .execute(&mut *c)
                    .await?;
            }
        }
        Ok(())
    }

    async fn settle(
        &self,
        command_id: &str,
        state: &str,
        installed_version: Option<&str>,
        last_error: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let done = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::SETTLE_SQLITE)
                .bind(state)
                .bind(installed_version)
                .bind(last_error)
                .bind(at)
                .bind(command_id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::SETTLE_PG)
                .bind(state)
                .bind(installed_version)
                .bind(last_error)
                .bind(at)
                .bind(command_id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(done > 0)
    }

    async fn delete_by_command(&self, command_id: &str) -> Result<bool, DbError> {
        let done = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::DELETE_SQLITE)
                .bind(command_id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::DELETE_PG)
                .bind(command_id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(done > 0)
    }

    async fn set_options(
        &self,
        server_id: &str,
        mod_id: &str,
        enabled: bool,
        load_order: i64,
        at: &str,
    ) -> Result<bool, DbError> {
        let done = match &self.db {
            Db::Sqlite(p) => sqlx::query(sql::OPTIONS_SQLITE)
                .bind(enabled)
                .bind(load_order)
                .bind(at)
                .bind(server_id)
                .bind(mod_id)
                .execute(&p.writer)
                .await?
                .rows_affected(),
            Db::Postgres(p) => sqlx::query(sql::OPTIONS_PG)
                .bind(enabled)
                .bind(load_order)
                .bind(at)
                .bind(server_id)
                .bind(mod_id)
                .execute(&p.pool)
                .await?
                .rows_affected(),
        };
        Ok(done > 0)
    }

    async fn unsettled(&self) -> Result<Vec<ServerModRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => sqlx::query_as(sql::UNSETTLED).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(sql::UNSETTLED).fetch_all(&p.pool).await?,
        })
    }

    async fn servers_with(&self, mod_id: &str) -> Result<Vec<String>, DbError> {
        let rows: Vec<(String,)> = match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::SERVERS_WITH_SQLITE)
                    .bind(mod_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::SERVERS_WITH_PG)
                    .bind(mod_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        };
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }
}
