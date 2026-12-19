//! Identity records of running game servers in `runtime.db`, written before the shim can
//! dial and read back after a Woven restart to re-attach (docs/dev/adr/0003).

use std::sync::Arc;

use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row, SqlitePool};
use zeroize::Zeroizing;

use super::StateError;
use super::secrets::{Sealer, SecretScope, delete_on, put_on};

/// How a server is supervised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    /// A `gw-game@<id>.service` systemd unit.
    Systemd,
    /// A named Job Object with a shim process.
    WindowsJob,
}

impl RuntimeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::WindowsJob => "windows_job",
        }
    }

    fn parse(text: &str) -> Result<Self, StateError> {
        match text {
            "systemd" => Ok(Self::Systemd),
            "windows_job" => Ok(Self::WindowsJob),
            other => Err(StateError::invalid(
                "runtime kind",
                format!("unknown kind `{other}`"),
            )),
        }
    }
}

/// What Woven needs to re-attach to one running server. Identity fields are filled per OS:
/// Linux uses the unit fields, Windows the shim and job fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRecord {
    /// Server id.
    pub server_id: String,
    /// New for every launch; part of the IPC proof.
    pub launch_id: String,
    /// Supervision mechanism.
    pub kind: RuntimeKind,
    /// Linux: `gw-game@<server_id>.service`.
    pub unit_name: Option<String>,
    /// Linux: the unit `InvocationID`.
    pub invocation_id: Option<String>,
    /// Linux: the unit `MainPID` (the shim).
    pub main_pid: Option<i64>,
    /// Windows: shim process id.
    pub shim_pid: Option<i64>,
    /// Windows: shim creation time as a `FILETIME`.
    pub shim_created_at: Option<i64>,
    /// Windows: the per-server job name.
    pub job_name: Option<String>,
    /// Shim build, once it has dialled.
    pub shim_version: Option<String>,
    /// Shim IPC protocol version, once it has dialled.
    pub shim_protocol: Option<i64>,
    /// Name of the sealed IPC secret in `runtime_secrets`; set by the repository.
    pub ipc_secret_name: String,
    /// Published ports as JSON.
    pub ports_json: String,
    /// Console log the shim writes.
    pub console_log_path: Option<String>,
    /// Last console sequence number stored.
    pub console_seq: i64,
    /// Unix seconds when the server was launched.
    pub launched_at: i64,
    /// Unix seconds when Woven last attached to the shim.
    pub last_attached_at: Option<i64>,
    /// The launch step, for a step other than the server's primary; `None` for the primary,
    /// whose record lives in `server_runtime`.
    pub step: Option<StepRef>,
}

/// Which non-primary launch step a runtime record is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRef {
    /// Launch step key.
    pub key: String,
    /// Position in start order (1 to 3; the primary has none). Names the unit or job, so a
    /// definition cannot choose those names.
    pub index: u8,
    /// The step's runtime channel ([`gw_protocol::launch::step_channel`]).
    pub channel_id: String,
}

impl RuntimeRecord {
    /// A record for a launch with every optional field empty.
    pub fn new(
        server_id: impl Into<String>,
        launch_id: impl Into<String>,
        kind: RuntimeKind,
        launched_at: i64,
    ) -> Self {
        Self {
            server_id: server_id.into(),
            launch_id: launch_id.into(),
            kind,
            unit_name: None,
            invocation_id: None,
            main_pid: None,
            shim_pid: None,
            shim_created_at: None,
            job_name: None,
            shim_version: None,
            shim_protocol: None,
            ipc_secret_name: String::new(),
            ports_json: "[]".to_owned(),
            console_log_path: None,
            console_seq: 0,
            launched_at,
            last_attached_at: None,
            step: None,
        }
    }

    /// The key the runtime endpoint knows this launch by: the server id for the primary, the
    /// step's channel id for other steps.
    pub fn channel(&self) -> &str {
        self.step
            .as_ref()
            .map_or(self.server_id.as_str(), |s| s.channel_id.as_str())
    }

    fn from_row(row: &SqliteRow) -> Result<Self, StateError> {
        Ok(Self {
            server_id: row.try_get("server_id")?,
            launch_id: row.try_get("launch_id")?,
            kind: RuntimeKind::parse(&row.try_get::<String, _>("runtime_kind")?)?,
            unit_name: row.try_get("unit_name")?,
            invocation_id: row.try_get("invocation_id")?,
            main_pid: row.try_get("main_pid")?,
            shim_pid: row.try_get("shim_pid")?,
            shim_created_at: row.try_get("shim_created_at")?,
            job_name: row.try_get("job_name")?,
            shim_version: row.try_get("shim_version")?,
            shim_protocol: row.try_get("shim_protocol")?,
            ipc_secret_name: row.try_get("ipc_secret_name")?,
            ports_json: row.try_get("ports_json")?,
            console_log_path: row.try_get("console_log_path")?,
            console_seq: row.try_get("console_seq")?,
            launched_at: row.try_get("launched_at")?,
            last_attached_at: row.try_get("last_attached_at")?,
            step: None,
        })
    }

    fn from_step_row(row: &SqliteRow) -> Result<Self, StateError> {
        let index: i64 = row.try_get("step_index")?;
        Ok(Self {
            server_id: row.try_get("server_id")?,
            launch_id: row.try_get("launch_id")?,
            kind: RuntimeKind::parse(&row.try_get::<String, _>("runtime_kind")?)?,
            unit_name: row.try_get("unit_name")?,
            invocation_id: row.try_get("invocation_id")?,
            main_pid: row.try_get("main_pid")?,
            shim_pid: row.try_get("shim_pid")?,
            shim_created_at: row.try_get("shim_created_at")?,
            job_name: row.try_get("job_name")?,
            shim_version: row.try_get("shim_version")?,
            shim_protocol: row.try_get("shim_protocol")?,
            ipc_secret_name: row.try_get("ipc_secret_name")?,
            ports_json: "[]".to_owned(),
            console_log_path: row.try_get("console_log_path")?,
            console_seq: row.try_get("console_seq")?,
            launched_at: row.try_get("launched_at")?,
            last_attached_at: row.try_get("last_attached_at")?,
            step: Some(StepRef {
                key: row.try_get("step_key")?,
                index: u8::try_from(index)
                    .map_err(|_| StateError::invalid("step record", "step index out of range"))?,
                channel_id: row.try_get("channel_id")?,
            }),
        })
    }
}

// Named columns, so a newer runtime schema with extra columns still reads. The table's
// `restart_count` and `restart_window_started_at` columns are left at their defaults: the
// crash-loop counters live in `server_reconcile`, kept across launches.
const COLUMNS: &str = "server_id, launch_id, runtime_kind, unit_name, invocation_id, main_pid, \
    shim_pid, shim_created_at, job_name, shim_version, shim_protocol, ipc_secret_name, ports_json, \
    console_log_path, console_seq, launched_at, last_attached_at";

const STEP_COLUMNS: &str = "server_id, step_key, step_index, channel_id, launch_id, runtime_kind, \
    unit_name, invocation_id, main_pid, shim_pid, shim_created_at, job_name, shim_version, \
    shim_protocol, ipc_secret_name, console_log_path, console_seq, launched_at, last_attached_at";

fn secret_name(launch_id: &str) -> String {
    format!("ipc/{launch_id}")
}

/// Runtime records and their sealed IPC secrets.
#[derive(Debug, Clone)]
pub struct RuntimeRepo {
    pool: SqlitePool,
    sealer: Arc<Sealer>,
}

impl RuntimeRepo {
    pub(super) fn new(pool: SqlitePool, sealer: Arc<Sealer>) -> Self {
        Self { pool, sealer }
    }

    /// Store the record of a new launch together with its IPC secret, in one transaction,
    /// replacing the previous launch of the same server and its secret. Call it before the
    /// shim can dial (before `ResumeThread` on Windows, before `StartUnit` on Linux).
    pub async fn register_launch(
        &self,
        record: &RuntimeRecord,
        ipc_secret: &[u8],
    ) -> Result<(), StateError> {
        if let Some(step) = &record.step {
            return self.register_step(record, step, ipc_secret).await;
        }
        let name = secret_name(&record.launch_id);
        let mut tx = self.pool.begin().await?;
        let previous: Option<String> =
            sqlx::query_scalar("SELECT ipc_secret_name FROM server_runtime WHERE server_id = ?1")
                .bind(&record.server_id)
                .fetch_optional(&mut *tx)
                .await?;
        put_on(
            &mut tx,
            &self.sealer,
            SecretScope::Runtime,
            &name,
            ipc_secret,
        )
        .await?;
        sqlx::query(
            "INSERT INTO server_runtime (server_id, launch_id, runtime_kind, unit_name, \
             invocation_id, main_pid, shim_pid, shim_created_at, job_name, shim_version, \
             shim_protocol, ipc_secret_name, ports_json, console_log_path, console_seq, \
             launched_at, last_attached_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) \
             ON CONFLICT(server_id) DO UPDATE SET \
             launch_id = excluded.launch_id, runtime_kind = excluded.runtime_kind, \
             unit_name = excluded.unit_name, invocation_id = excluded.invocation_id, \
             main_pid = excluded.main_pid, shim_pid = excluded.shim_pid, \
             shim_created_at = excluded.shim_created_at, job_name = excluded.job_name, \
             shim_version = excluded.shim_version, shim_protocol = excluded.shim_protocol, \
             ipc_secret_name = excluded.ipc_secret_name, ports_json = excluded.ports_json, \
             console_log_path = excluded.console_log_path, console_seq = excluded.console_seq, \
             launched_at = excluded.launched_at, last_attached_at = excluded.last_attached_at",
        )
        .bind(&record.server_id)
        .bind(&record.launch_id)
        .bind(record.kind.as_str())
        .bind(&record.unit_name)
        .bind(&record.invocation_id)
        .bind(record.main_pid)
        .bind(record.shim_pid)
        .bind(record.shim_created_at)
        .bind(&record.job_name)
        .bind(&record.shim_version)
        .bind(record.shim_protocol)
        .bind(&name)
        .bind(&record.ports_json)
        .bind(&record.console_log_path)
        .bind(record.console_seq)
        .bind(record.launched_at)
        .bind(record.last_attached_at)
        .execute(&mut *tx)
        .await?;
        if let Some(previous) = previous.filter(|p| *p != name) {
            delete_on(&mut tx, SecretScope::Runtime, &previous).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn register_step(
        &self,
        record: &RuntimeRecord,
        step: &StepRef,
        ipc_secret: &[u8],
    ) -> Result<(), StateError> {
        let name = secret_name(&record.launch_id);
        let mut tx = self.pool.begin().await?;
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT ipc_secret_name FROM server_step_runtime WHERE server_id = ?1 AND step_key = ?2",
        )
        .bind(&record.server_id)
        .bind(&step.key)
        .fetch_optional(&mut *tx)
        .await?;
        put_on(
            &mut tx,
            &self.sealer,
            SecretScope::Runtime,
            &name,
            ipc_secret,
        )
        .await?;
        sqlx::query(
            "INSERT INTO server_step_runtime (server_id, step_key, step_index, channel_id, \
             launch_id, runtime_kind, unit_name, invocation_id, main_pid, shim_pid, \
             shim_created_at, job_name, shim_version, shim_protocol, ipc_secret_name, \
             console_log_path, console_seq, launched_at, last_attached_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
             ?18, ?19) \
             ON CONFLICT(server_id, step_key) DO UPDATE SET \
             step_index = excluded.step_index, channel_id = excluded.channel_id, \
             launch_id = excluded.launch_id, runtime_kind = excluded.runtime_kind, \
             unit_name = excluded.unit_name, invocation_id = excluded.invocation_id, \
             main_pid = excluded.main_pid, shim_pid = excluded.shim_pid, \
             shim_created_at = excluded.shim_created_at, job_name = excluded.job_name, \
             shim_version = excluded.shim_version, shim_protocol = excluded.shim_protocol, \
             ipc_secret_name = excluded.ipc_secret_name, \
             console_log_path = excluded.console_log_path, console_seq = excluded.console_seq, \
             launched_at = excluded.launched_at, last_attached_at = excluded.last_attached_at",
        )
        .bind(&record.server_id)
        .bind(&step.key)
        .bind(i64::from(step.index))
        .bind(&step.channel_id)
        .bind(&record.launch_id)
        .bind(record.kind.as_str())
        .bind(&record.unit_name)
        .bind(&record.invocation_id)
        .bind(record.main_pid)
        .bind(record.shim_pid)
        .bind(record.shim_created_at)
        .bind(&record.job_name)
        .bind(&record.shim_version)
        .bind(record.shim_protocol)
        .bind(&name)
        .bind(&record.console_log_path)
        .bind(record.console_seq)
        .bind(record.launched_at)
        .bind(record.last_attached_at)
        .execute(&mut *tx)
        .await?;
        if let Some(previous) = previous.filter(|p| *p != name) {
            delete_on(&mut tx, SecretScope::Runtime, &previous).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The record of `server_id`'s primary launch step.
    pub async fn get(&self, server_id: &str) -> Result<Option<RuntimeRecord>, StateError> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_runtime WHERE server_id = ?1"
        )))
        .bind(server_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(RuntimeRecord::from_row).transpose()
    }

    /// Every primary record, ordered by server id; the set Woven re-attaches to at start
    /// together with [`Self::list_steps`].
    pub async fn list(&self) -> Result<Vec<RuntimeRecord>, StateError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM server_runtime ORDER BY server_id"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(RuntimeRecord::from_row).collect()
    }

    /// Every record of a non-primary launch step, ordered by server and start order.
    pub async fn list_steps(&self) -> Result<Vec<RuntimeRecord>, StateError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STEP_COLUMNS} FROM server_step_runtime ORDER BY server_id, step_index"
        )))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(RuntimeRecord::from_step_row).collect()
    }

    /// The records of `server_id`'s non-primary launch steps, in start order.
    pub async fn steps_of(&self, server_id: &str) -> Result<Vec<RuntimeRecord>, StateError> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STEP_COLUMNS} FROM server_step_runtime WHERE server_id = ?1 \
             ORDER BY step_index"
        )))
        .bind(server_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(RuntimeRecord::from_step_row).collect()
    }

    /// The record the runtime endpoint knows as `channel`: a server's primary record by its
    /// server id, or a step record by its channel id.
    pub async fn get_channel(&self, channel: &str) -> Result<Option<RuntimeRecord>, StateError> {
        if let Some(record) = self.get(channel).await? {
            return Ok(Some(record));
        }
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STEP_COLUMNS} FROM server_step_runtime WHERE channel_id = ?1"
        )))
        .bind(channel)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(RuntimeRecord::from_step_row).transpose()
    }

    /// The IPC secret of the current launch on `channel` (a server id or a step's channel
    /// id); wiped when dropped.
    pub async fn ipc_secret(
        &self,
        server_id: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, StateError> {
        let primary = sqlx::query_scalar::<_, String>(
            "SELECT ipc_secret_name FROM server_runtime WHERE server_id = ?1",
        )
        .bind(server_id)
        .fetch_optional(&self.pool)
        .await?;
        let name = match primary {
            Some(name) => Some(name),
            None => {
                sqlx::query_scalar::<_, String>(
                    "SELECT ipc_secret_name FROM server_step_runtime WHERE channel_id = ?1",
                )
                .bind(server_id)
                .fetch_optional(&self.pool)
                .await?
            }
        };
        let Some(name) = name else {
            return Ok(None);
        };
        let row = sqlx::query("SELECT ciphertext, nonce FROM runtime_secrets WHERE name = ?1")
            .bind(&name)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Err(StateError::invalid(
                "runtime record",
                format!("secret `{name}` of server {server_id} is missing"),
            ));
        };
        let ciphertext: Vec<u8> = row.try_get("ciphertext")?;
        let nonce: Vec<u8> = row.try_get("nonce")?;
        self.sealer
            .open(SecretScope::Runtime, &name, &ciphertext, &nonce)
            .map(Some)
    }

    /// Fill in the Linux unit identity once the unit is active. `channel` is the server id
    /// for the primary or a step's channel id ([`RuntimeRecord::channel`]).
    pub async fn set_unit_identity(
        &self,
        channel: &str,
        invocation_id: &str,
        main_pid: i64,
    ) -> Result<(), StateError> {
        self.exec_both(
            "UPDATE server_runtime SET invocation_id = ?2, main_pid = ?3 WHERE server_id = ?1",
            "UPDATE server_step_runtime SET invocation_id = ?2, main_pid = ?3 \
             WHERE channel_id = ?1",
            |q| q.bind(channel).bind(invocation_id).bind(main_pid),
        )
        .await
    }

    /// Record the shim build and protocol it announced on `channel`.
    pub async fn set_shim_info(
        &self,
        channel: &str,
        version: &str,
        protocol: i64,
    ) -> Result<(), StateError> {
        self.exec_both(
            "UPDATE server_runtime SET shim_version = ?2, shim_protocol = ?3 WHERE server_id = ?1",
            "UPDATE server_step_runtime SET shim_version = ?2, shim_protocol = ?3 \
             WHERE channel_id = ?1",
            |q| q.bind(channel).bind(version).bind(protocol),
        )
        .await
    }

    /// Store the last console sequence number received on `channel`; it never moves
    /// backwards.
    pub async fn set_console_seq(&self, channel: &str, seq: i64) -> Result<(), StateError> {
        self.exec_both(
            "UPDATE server_runtime SET console_seq = MAX(console_seq, ?2) WHERE server_id = ?1",
            "UPDATE server_step_runtime SET console_seq = MAX(console_seq, ?2) \
             WHERE channel_id = ?1",
            |q| q.bind(channel).bind(seq),
        )
        .await
    }

    /// Record a successful attach on `channel`.
    pub async fn mark_attached(&self, channel: &str, now: i64) -> Result<(), StateError> {
        self.exec_both(
            "UPDATE server_runtime SET last_attached_at = ?2 WHERE server_id = ?1",
            "UPDATE server_step_runtime SET last_attached_at = ?2 WHERE channel_id = ?1",
            |q| q.bind(channel).bind(now),
        )
        .await
    }

    /// Forget a server's primary launch that is no longer running, with its IPC secret;
    /// returns whether a record existed. Step records are removed with
    /// [`Self::remove_channel`].
    pub async fn remove(&self, server_id: &str) -> Result<bool, StateError> {
        self.remove_where(
            "SELECT ipc_secret_name FROM server_runtime WHERE server_id = ?1",
            "DELETE FROM server_runtime WHERE server_id = ?1",
            server_id,
        )
        .await
    }

    /// Forget the launch on `channel` (a server id for the primary, or a step's channel id)
    /// with its IPC secret; returns whether a record existed.
    pub async fn remove_channel(&self, channel: &str) -> Result<bool, StateError> {
        if self.remove(channel).await? {
            return Ok(true);
        }
        self.remove_where(
            "SELECT ipc_secret_name FROM server_step_runtime WHERE channel_id = ?1",
            "DELETE FROM server_step_runtime WHERE channel_id = ?1",
            channel,
        )
        .await
    }

    async fn remove_where(
        &self,
        select: &'static str,
        delete: &'static str,
        key: &str,
    ) -> Result<bool, StateError> {
        let mut tx = self.pool.begin().await?;
        let name: Option<String> = sqlx::query_scalar(select)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(name) = name else {
            return Ok(false);
        };
        sqlx::query(delete).bind(key).execute(&mut *tx).await?;
        delete_on(&mut tx, SecretScope::Runtime, &name).await?;
        tx.commit().await?;
        Ok(true)
    }

    // A channel is either a server id (`server_runtime`) or a step's channel id
    // (`server_step_runtime`), never both, so the same update runs on both tables.
    async fn exec_both<'q>(
        &self,
        primary: &'static str,
        step: &'static str,
        bind: impl Fn(
            sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
        ) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    ) -> Result<(), StateError> {
        let mut tx = self.pool.begin().await?;
        bind(sqlx::query(primary)).execute(&mut *tx).await?;
        bind(sqlx::query(step)).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
