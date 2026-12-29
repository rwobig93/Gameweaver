//! Managed servers and settings in `woven.db`.

use serde::de::DeserializeOwned;
use sqlx::{AssertSqlSafe, Row, SqlitePool};

use super::StateError;

/// A managed server as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRecord {
    /// Server id (UUID text).
    pub server_id: String,
    /// Game definition id.
    pub game_id: String,
    /// Absolute install directory.
    pub install_dir: String,
    /// State the server asked for.
    pub desired_state: String,
    /// State Woven last observed.
    pub actual_state: String,
    /// Installed build, when known.
    pub build_version: Option<String>,
    /// The validated resolved definition received from the server.
    pub definition_json: String,
    /// Hash of the configuration last applied.
    pub config_hash: String,
    /// Unix seconds of the last update.
    pub updated_at: i64,
}

/// Stored definition of a server whose first install did not finish; nothing starts from it.
pub const NO_DEFINITION: &str = "{}";

/// What a finished install or update changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstalledRelease<'a> {
    /// Game definition id.
    pub game_id: &'a str,
    /// The definition that belongs to the installed files; `None` keeps the stored one.
    pub definition_json: Option<&'a str>,
    /// Installed build.
    pub build_version: &'a str,
}

impl ServerRecord {
    /// Whether an install of this server ever finished. A record without one was made by an
    /// install that failed or was interrupted.
    pub fn is_installed(&self) -> bool {
        !matches!(self.actual_state.as_str(), "not_installed" | "installing")
    }

    /// Parse `definition_json` into the caller's definition type. A stored definition is data
    /// another local user might have edited, so the executor re-validates through this
    /// before acting on it.
    pub fn definition<T: DeserializeOwned>(&self) -> Result<T, StateError> {
        serde_json::from_str(&self.definition_json)
            .map_err(|e| StateError::invalid("server definition", e.to_string()))
    }

    fn from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Self, StateError> {
        let record = Self {
            server_id: row.try_get("server_id")?,
            game_id: row.try_get("game_id")?,
            install_dir: row.try_get("install_dir")?,
            desired_state: row.try_get("desired_state")?,
            actual_state: row.try_get("actual_state")?,
            build_version: row.try_get("build_version")?,
            definition_json: row.try_get("definition_json")?,
            config_hash: row.try_get("config_hash")?,
            updated_at: row.try_get("updated_at")?,
        };
        if !serde_json::from_str::<serde_json::Value>(&record.definition_json)
            .is_ok_and(|v| v.is_object())
        {
            return Err(StateError::invalid(
                "server definition",
                format!("server {} does not hold a JSON object", record.server_id),
            ));
        }
        Ok(record)
    }
}

const COLUMNS: &str = "server_id, game_id, install_dir, desired_state, actual_state, \
    build_version, definition_json, config_hash, updated_at";

/// Server rows.
#[derive(Debug, Clone)]
pub struct ServerRepo {
    pool: SqlitePool,
}

impl ServerRepo {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Insert or replace the whole row for `record.server_id` in one statement.
    pub async fn upsert(&self, record: &ServerRecord) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO servers (server_id, game_id, install_dir, desired_state, actual_state, \
             build_version, definition_json, config_hash, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT(server_id) DO UPDATE SET \
             game_id = excluded.game_id, install_dir = excluded.install_dir, \
             desired_state = excluded.desired_state, actual_state = excluded.actual_state, \
             build_version = excluded.build_version, definition_json = excluded.definition_json, \
             config_hash = excluded.config_hash, updated_at = excluded.updated_at",
        )
        .bind(&record.server_id)
        .bind(&record.game_id)
        .bind(&record.install_dir)
        .bind(&record.desired_state)
        .bind(&record.actual_state)
        .bind(&record.build_version)
        .bind(&record.definition_json)
        .bind(&record.config_hash)
        .bind(record.updated_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record that `release` is installed, leaving every other column as it is. The definition
    /// and the build change in one statement, so they always belong together.
    pub async fn set_installed(
        &self,
        server_id: &str,
        release: InstalledRelease<'_>,
        now: i64,
    ) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE servers SET game_id = ?2, definition_json = COALESCE(?3, definition_json), \
             build_version = ?4, updated_at = ?5 WHERE server_id = ?1",
        )
        .bind(server_id)
        .bind(release.game_id)
        .bind(release.definition_json)
        .bind(release.build_version)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        // An older definition must not come back with the next start.
        if release.definition_json.is_some() {
            forget_start_profile(&mut tx, server_id).await?;
        }
        tx.commit().await?;
        Ok(changed > 0)
    }

    /// Record the state Woven observed, leaving every other column as it is.
    pub async fn set_actual_state(
        &self,
        server_id: &str,
        actual_state: &str,
        now: i64,
    ) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE servers SET actual_state = ?2, updated_at = ?3 WHERE server_id = ?1",
        )
        .bind(server_id)
        .bind(actual_state)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(changed > 0)
    }

    /// Record that the profile a start brought is in place and forget that it was under way.
    pub async fn set_profile(
        &self,
        server_id: &str,
        definition_json: &str,
        config_hash: &str,
        now: i64,
    ) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE servers SET definition_json = ?2, config_hash = ?3, updated_at = ?4 \
             WHERE server_id = ?1",
        )
        .bind(server_id)
        .bind(definition_json)
        .bind(config_hash)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        forget_start_profile(&mut tx, server_id).await?;
        tx.commit().await?;
        Ok(changed > 0)
    }

    /// Record the hash of the configuration last applied, leaving every other column as it is.
    pub async fn set_config_hash(
        &self,
        server_id: &str,
        config_hash: &str,
        now: i64,
    ) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query(
            "UPDATE servers SET config_hash = ?2, updated_at = ?3 WHERE server_id = ?1",
        )
        .bind(server_id)
        .bind(config_hash)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(changed > 0)
    }

    /// The server `server_id`, if managed.
    pub async fn get(&self, server_id: &str) -> Result<Option<ServerRecord>, StateError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM servers WHERE server_id = ?1"
        )))
        .bind(server_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(ServerRecord::from_row).transpose()
    }

    /// Every managed server, ordered by id.
    pub async fn list(&self) -> Result<Vec<ServerRecord>, StateError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM servers ORDER BY server_id"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(ServerRecord::from_row).collect()
    }

    /// Set the desired state, leaving every other column as it is. Returns the desired state
    /// it replaced, or `None` when the server is not managed.
    pub async fn set_desired(
        &self,
        server_id: &str,
        desired_state: &str,
        now: i64,
    ) -> Result<Option<String>, StateError> {
        let mut tx = self.pool.begin().await?;
        let previous: Option<String> =
            sqlx::query_scalar("SELECT desired_state FROM servers WHERE server_id = ?1")
                .bind(server_id)
                .fetch_optional(&mut *tx)
                .await?;
        if previous.is_some() {
            sqlx::query(
                "UPDATE servers SET desired_state = ?2, updated_at = ?3 WHERE server_id = ?1",
            )
            .bind(server_id)
            .bind(desired_state)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(previous)
    }

    /// Forget a server and its sealed launch values; returns whether it existed.
    pub async fn delete(&self, server_id: &str) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let removed = sqlx::query("DELETE FROM servers WHERE server_id = ?1")
            .bind(server_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        sqlx::query("DELETE FROM local_secrets WHERE name = ?1")
            .bind(crate::runtime::launch_values::secret_name(server_id))
            .execute(&mut *tx)
            .await?;
        forget_start_profile(&mut tx, server_id).await?;
        tx.commit().await?;
        Ok(removed > 0)
    }
}

/// The `local_secrets` name of the profile that is being applied to `server_id`.
pub fn start_profile_name(server_id: &str) -> String {
    format!("start-profile/{server_id}")
}

async fn forget_start_profile(
    conn: &mut sqlx::SqliteConnection,
    server_id: &str,
) -> Result<(), StateError> {
    sqlx::query("DELETE FROM local_secrets WHERE name = ?1")
        .bind(start_profile_name(server_id))
        .execute(conn)
        .await?;
    Ok(())
}

/// Small key-value settings.
#[derive(Debug, Clone)]
pub struct SettingsRepo {
    pool: SqlitePool,
}

impl SettingsRepo {
    pub(super) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The value of `key`.
    pub async fn get(&self, key: &str) -> Result<Option<String>, StateError> {
        Ok(
            sqlx::query_scalar("SELECT value FROM settings WHERE key = ?1")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// Set `key` to `value`.
    pub async fn set(&self, key: &str, value: &str) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
