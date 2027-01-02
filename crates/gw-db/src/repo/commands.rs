//! Commands leased to Woven hosts and the sealed payload fields they reference.
//!
//! Every state change is a compare-and-set on the expected previous state, so racing
//! dispatchers, result handlers and the lease job never apply a transition twice. A partial
//! unique index allows one active mutating command per server; a dispatch that would break it
//! is reported as [`ClaimOutcome::Busy`] and leaves the command queued.
//!
//! A queued install that waits for the file of its game ([`super::install_waits`]) is not dispatched.
//! It stays `queued` for everything else, so later commands of its server line up behind it.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller, so string comparison
//! orders them. SQL uses `$n` placeholders, which both dialects accept.

use std::future::Future;

use sqlx::AssertSqlSafe;

use crate::{Db, DbError, Tx, TxConn};

/// Waiting for dispatch.
pub const QUEUED: &str = "queued";
/// Sent to Woven, not acknowledged yet.
pub const DISPATCHED: &str = "dispatched";
/// Acknowledged by Woven.
pub const ACKED: &str = "acked";
/// Woven reported progress.
pub const RUNNING: &str = "running";
/// Finished successfully.
pub const SUCCEEDED: &str = "succeeded";
/// Finished with an error.
pub const FAILED: &str = "failed";
/// Stopped on request.
pub const CANCELED: &str = "canceled";
/// The lease or deadline ran out.
pub const EXPIRED: &str = "expired";

/// Every state, in life-cycle order.
pub const STATES: &[&str] = &[
    QUEUED, DISPATCHED, ACKED, RUNNING, SUCCEEDED, FAILED, CANCELED, EXPIRED,
];
/// States in which Woven holds the command under a lease.
pub const ACTIVE: &[&str] = &[DISPATCHED, ACKED, RUNNING];
/// States that are not final.
pub const OPEN: &[&str] = &[QUEUED, DISPATCHED, ACKED, RUNNING];
/// States from which a result from the owning host is still recorded.
pub const RESULT_FROM: &[&str] = &[QUEUED, DISPATCHED, ACKED, RUNNING, EXPIRED];

/// One row of `commands`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct CommandRow {
    /// Command id (`UUIDv7`), also the id Woven reports against.
    pub id: String,
    /// The host the command runs on.
    pub host_id: String,
    /// The game server, for server commands.
    pub server_id: Option<String>,
    /// Command kind, such as `server_start`.
    pub kind: String,
    /// Whether the command holds the server's single active slot.
    pub mutating: bool,
    /// The command as JSON, with secret fields replaced by secret ids.
    pub payload_json: String,
    /// The account that asked for it; `None` for commands the server issued itself.
    pub actor_id: Option<String>,
    /// The command this one acts on (cancellations and Steam Guard codes).
    pub target_id: Option<String>,
    /// One of [`STATES`].
    pub state: String,
    /// Dispatches so far.
    pub attempt: i64,
    /// Dispatches allowed.
    pub max_attempts: i64,
    /// While active, when the server may take the command back.
    pub lease_until: Option<String>,
    /// Absolute deadline after which an open command expires.
    pub expires_at: Option<String>,
    /// Woven version that proves a Woven update succeeded.
    pub expect_version: Option<String>,
    /// Latest progress phase.
    pub phase: Option<String>,
    /// Latest progress percent, 0 to 100.
    pub percent: Option<i64>,
    /// Latest progress detail, or the failure detail.
    pub message: Option<String>,
    /// Stable code of a failure.
    pub error_code: Option<String>,
    /// Data the command returned, as JSON.
    pub result_json: Option<String>,
    /// A result arrived after the command had expired.
    pub completed_after_expiry: bool,
    /// Enqueue time.
    pub created_at: String,
    /// First dispatch.
    pub started_at: Option<String>,
    /// When it reached a final state.
    pub finished_at: Option<String>,
    /// Last change.
    pub updated_at: String,
}

/// Result of [`CommandRepo::claim`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// The command is now dispatched with a fresh lease.
    Claimed,
    /// The command was no longer queued, or had used its attempts.
    Lost,
    /// Another mutating command of the same server is active; the command stays queued.
    Busy,
}

/// The final state written by [`CommandRepo::finish_in`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
    /// [`SUCCEEDED`], [`FAILED`], [`CANCELED`] or [`EXPIRED`].
    pub state: &'static str,
    /// When.
    pub at: String,
    /// Failure code.
    pub error_code: Option<String>,
    /// Detail; keeps the latest progress message when `None`.
    pub message: Option<String>,
    /// Data the command returned.
    pub result_json: Option<String>,
    /// The result arrived after the command had expired.
    pub completed_after_expiry: bool,
}

/// What a caller may see in [`CommandRepo::list`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandVisibility {
    /// Every server command.
    pub all_server_commands: bool,
    /// Leave private servers out of `all_server_commands`, and removed ones that were private or
    /// of which nobody knows; `servers` and `server_hosts` still select them.
    pub hide_private_servers: bool,
    /// Server commands of these servers.
    pub servers: Vec<String>,
    /// Server commands on these hosts.
    pub server_hosts: Vec<String>,
    /// Every host command (no server).
    pub all_host_commands: bool,
    /// Host commands of these hosts.
    pub hosts: Vec<String>,
}

/// Sort orders of [`CommandRepo::list`]; ties are broken by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandSort {
    /// Creation order (ids are time-ordered).
    Created,
    /// Last change.
    Updated,
    /// State name.
    State,
    /// Kind name.
    Kind,
}

impl CommandSort {
    const fn column(self) -> &'static str {
        match self {
            Self::Created => "id",
            Self::Updated => "updated_at",
            Self::State => "state",
            Self::Kind => "kind",
        }
    }
}

/// Query of [`CommandRepo::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandFilter {
    /// What the caller may see.
    pub visibility: CommandVisibility,
    /// Only this server.
    pub server_id: Option<String>,
    /// Only this host.
    pub host_id: Option<String>,
    /// Only these states; empty for every state.
    pub states: Vec<String>,
    /// Only rows last changed at or after this time.
    pub since: Option<String>,
    /// Only this kind.
    pub kind: Option<String>,
    /// Leave these kinds out.
    pub exclude_kinds: Vec<String>,
    /// Kind or message containing this text.
    pub q: Option<String>,
    /// Order.
    pub sort: CommandSort,
    /// Newest or largest first.
    pub descending: bool,
    /// Rows to skip.
    pub offset: u64,
    /// Rows to return.
    pub limit: u64,
}

/// Storage for commands.
pub trait CommandRepo: Send + Sync {
    /// Insert a queued command inside `tx`; store its sealed secrets first.
    fn insert_in(
        &self,
        tx: &mut Tx,
        row: &CommandRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Record that payload field `position` of `command_id` is sealed as `secret_id`.
    fn insert_secret_in(
        &self,
        tx: &mut Tx,
        command_id: &str,
        position: i64,
        secret_id: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The sealed payload fields of `command_id`, by position.
    fn secret_ids(
        &self,
        command_id: &str,
    ) -> impl Future<Output = Result<Vec<(i64, String)>, DbError>> + Send;
    /// Delete the sealed payload fields of `command_id` and their secrets.
    fn drop_secrets_in(
        &self,
        tx: &mut Tx,
        command_id: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// The command `id`.
    fn get(&self, id: &str) -> impl Future<Output = Result<Option<CommandRow>, DbError>> + Send;
    /// The command `id` inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<Option<CommandRow>, DbError>> + Send;
    /// The cancellation of `target_id`, if one was requested.
    fn cancel_of(
        &self,
        target_id: &str,
    ) -> impl Future<Output = Result<Option<CommandRow>, DbError>> + Send;
    /// Queued commands of `host_id` that never wait for a server: non-mutating ones and
    /// mutating ones without a server. Oldest first.
    fn queued_unserialized(
        &self,
        host_id: &str,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<CommandRow>, DbError>> + Send;
    /// For each server of `host_id` without an active mutating command, its oldest queued
    /// mutating command, unless that is an install that waits for its file. Oldest first.
    fn queued_heads(
        &self,
        host_id: &str,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<CommandRow>, DbError>> + Send;
    /// Move a queued command to dispatched, count the attempt and set its lease. A deadline
    /// in `expires_at` replaces the stored one.
    fn claim(
        &self,
        id: &str,
        at: &str,
        lease_until: &str,
        expires_at: Option<&str>,
    ) -> impl Future<Output = Result<ClaimOutcome, DbError>> + Send;
    /// Undo a claim whose frame never reached the session: back to queued, attempt not
    /// counted.
    fn release(&self, id: &str, at: &str) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Dispatched to acked, for the owning host only; extends the lease.
    fn ack(
        &self,
        id: &str,
        host_id: &str,
        lease_until: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Record progress of an active command of `host_id`: running, phase, percent and message;
    /// extends the lease.
    #[allow(clippy::too_many_arguments)]
    fn progress(
        &self,
        id: &str,
        host_id: &str,
        phase: &str,
        percent: Option<i64>,
        message: &str,
        lease_until: &str,
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Extend the leases of the active commands of `host_id` among `ids`; a lease never
    /// passes the command's deadline. Returns how many changed.
    fn extend_leases(
        &self,
        host_id: &str,
        ids: &[String],
        lease_until: &str,
        at: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Extend the lease of every active command, up to its deadline.
    fn extend_all_active(
        &self,
        lease_until: &str,
        at: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
    /// Move `id` from one of `from` to a final state inside `tx`; `false` when it was in
    /// none of them. An install that waited for its file stops waiting.
    fn finish_in(
        &self,
        tx: &mut Tx,
        id: &str,
        from: &[&str],
        finish: &Finish,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Move `id` from one of `from` back to queued inside `tx`, when it has attempts left.
    fn requeue_in(
        &self,
        tx: &mut Tx,
        id: &str,
        from: &[&str],
        at: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Up to `limit` open commands whose lease (active ones) or deadline (any open one)
    /// ended before `now`. Oldest first.
    fn lapsed(
        &self,
        now: &str,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<CommandRow>, DbError>> + Send;
    /// Open commands of `kind` on `host_id`.
    fn open_of_kind(
        &self,
        host_id: &str,
        kind: &str,
    ) -> impl Future<Output = Result<Vec<CommandRow>, DbError>> + Send;
    /// One page of the commands `filter` selects, and how many it selects in total.
    fn list(
        &self,
        filter: &CommandFilter,
    ) -> impl Future<Output = Result<(Vec<CommandRow>, u64), DbError>> + Send;
    /// Whether `visibility` selects the command `id`, as [`Self::list`] does.
    fn shows(
        &self,
        visibility: &CommandVisibility,
        id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Delete commands in a final state that finished before `before`, with their sealed
    /// fields. A command whose cancellation is still open is kept. Returns how many were
    /// deleted.
    fn delete_finished_before(
        &self,
        before: &str,
    ) -> impl Future<Output = Result<u64, DbError>> + Send;
}

/// [`CommandRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlCommandRepo {
    db: Db,
}

impl SqlCommandRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

macro_rules! on_reader {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.reader;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_writer {
    ($db:expr, |$e:ident| $body:expr) => {
        match $db {
            Db::Sqlite(p) => {
                let $e = &p.writer;
                $body
            }
            Db::Postgres(p) => {
                let $e = &p.pool;
                $body
            }
        }
    };
}

macro_rules! on_tx {
    ($tx:expr, |$c:ident| $body:expr) => {
        match $tx.conn() {
            TxConn::Sqlite($c) => $body,
            TxConn::Postgres($c) => $body,
        }
    };
}

/// A lease ending at `$1`, never shorter than the current one and never past the command's
/// deadline: a command held until a fixed deadline keeps it.
const CAPPED_LEASE: &str = "CASE WHEN expires_at IS NOT NULL AND expires_at < $1 THEN expires_at \
     WHEN lease_until IS NOT NULL AND lease_until > $1 THEN lease_until ELSE $1 END";

mod sql {
    // A command for a server that is gone, such as the delete of its backup, takes over whether the
    // server was private from the commands before it.
    pub const INSERT: &str = "INSERT INTO commands (id, host_id, server_id, kind, mutating, payload_json, actor_id, target_id, state, attempt, max_attempts, lease_until, expires_at, expect_version, phase, percent, message, error_code, result_json, completed_after_expiry, created_at, started_at, finished_at, updated_at, server_private) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, CASE WHEN EXISTS (SELECT 1 FROM game_servers g WHERE g.id = $3) THEN NULL ELSE (SELECT c.server_private FROM commands c WHERE c.server_id = $3 AND c.server_private IS NOT NULL LIMIT 1) END)";
    pub const INSERT_SECRET: &str =
        "INSERT INTO command_secrets (command_id, position, secret_id) VALUES ($1, $2, $3)";
    pub const SECRET_IDS: &str =
        "SELECT position, secret_id FROM command_secrets WHERE command_id = $1 ORDER BY position";
    pub const DROP_SECRETS: &str = "DELETE FROM command_secrets WHERE command_id = $1";
    pub const GET: &str = "SELECT * FROM commands WHERE id = $1";
    pub const CANCEL_OF: &str = "SELECT * FROM commands WHERE target_id = $1 AND kind = 'cancel'";
    pub const QUEUED_UNSERIALIZED: &str = "SELECT * FROM commands WHERE host_id = $1 AND state = 'queued' AND (NOT mutating OR server_id IS NULL) ORDER BY id LIMIT $2";
    pub const QUEUED_HEADS: &str = "SELECT c.* FROM commands c WHERE c.host_id = $1 AND c.state = 'queued' AND c.mutating AND c.server_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM commands e WHERE e.server_id = c.server_id AND e.mutating AND e.state = 'queued' AND e.id < c.id) AND NOT EXISTS (SELECT 1 FROM commands a WHERE a.server_id = c.server_id AND a.mutating AND a.state IN ('dispatched', 'acked', 'running')) AND NOT EXISTS (SELECT 1 FROM install_waits w WHERE w.command_id = c.id) ORDER BY c.id LIMIT $2";
    pub const CLAIM: &str = "UPDATE commands SET state = 'dispatched', attempt = attempt + 1, lease_until = $1, expires_at = COALESCE($2, expires_at), started_at = COALESCE(started_at, $3), updated_at = $3, phase = NULL, percent = NULL WHERE id = $4 AND state = 'queued' AND attempt < max_attempts AND NOT EXISTS (SELECT 1 FROM install_waits w WHERE w.command_id = commands.id)";
    pub const DROP_WAIT: &str = "DELETE FROM install_waits WHERE command_id = $1";
    pub const RELEASE: &str = "UPDATE commands SET state = 'queued', attempt = attempt - 1, lease_until = NULL, updated_at = $1 WHERE id = $2 AND state = 'dispatched' AND attempt > 0";
    pub const OPEN_OF_KIND: &str = "SELECT * FROM commands WHERE host_id = $1 AND kind = $2 AND state IN ('queued', 'dispatched', 'acked', 'running') ORDER BY id";
    pub const DELETE_FINISHED: &str = "DELETE FROM commands WHERE state IN ('succeeded', 'failed', 'canceled', 'expired') AND COALESCE(finished_at, updated_at) < $1 AND NOT EXISTS (SELECT 1 FROM commands c WHERE c.target_id = commands.id AND c.state IN ('queued', 'dispatched', 'acked', 'running'))";
    pub const LAPSED: &str = "SELECT * FROM commands WHERE (state IN ('dispatched', 'acked', 'running') AND lease_until < $1) OR (state IN ('queued', 'dispatched', 'acked', 'running') AND expires_at < $1) ORDER BY id LIMIT $2";
}

fn ack_sql() -> String {
    format!(
        "UPDATE commands SET state = 'acked', lease_until = {CAPPED_LEASE}, updated_at = $2 WHERE id = $3 AND host_id = $4 AND state = 'dispatched'"
    )
}

fn progress_sql() -> String {
    format!(
        "UPDATE commands SET state = 'running', lease_until = {CAPPED_LEASE}, updated_at = $2, phase = $3, percent = $4, message = $5 WHERE id = $6 AND host_id = $7 AND state IN ('dispatched', 'acked', 'running')"
    )
}

fn placeholders(first: usize, count: usize) -> String {
    (first..first + count)
        .map(|n| format!("${n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn extend_sql(ids: usize) -> String {
    format!(
        "UPDATE commands SET lease_until = {CAPPED_LEASE}, updated_at = $2 WHERE host_id = $3 AND state IN ('dispatched', 'acked', 'running') AND id IN ({})",
        placeholders(4, ids)
    )
}

fn extend_all_sql() -> String {
    format!(
        "UPDATE commands SET lease_until = {CAPPED_LEASE}, updated_at = $2 WHERE state IN ('dispatched', 'acked', 'running')"
    )
}

fn finish_sql(from: usize) -> String {
    format!(
        "UPDATE commands SET state = $1, finished_at = $2, updated_at = $2, lease_until = NULL, error_code = $3, message = COALESCE($4, message), result_json = $5, completed_after_expiry = $6 WHERE id = $7 AND state IN ({})",
        placeholders(8, from)
    )
}

fn requeue_sql(from: usize) -> String {
    format!(
        "UPDATE commands SET state = 'queued', lease_until = NULL, phase = NULL, percent = NULL, updated_at = $1 WHERE id = $2 AND attempt < max_attempts AND state IN ({})",
        placeholders(3, from)
    )
}

/// Whether the server of a command is private. What the commands of a removed server keep counts
/// once its row is gone, and a server of which nobody knows counts as private.
const SERVER_PRIVATE: &str = "COALESCE((SELECT g.is_private FROM game_servers g \
     WHERE g.id = commands.server_id), commands.server_private, TRUE)";

/// The condition on the commands that `vis` selects.
fn visible_where(vis: &CommandVisibility, bind: &mut impl FnMut(&str) -> String) -> String {
    let mut any_of = |column: &str, ids: &[String]| {
        let list: Vec<String> = ids.iter().map(|id| bind(id)).collect();
        format!("{column} IN ({})", list.join(", "))
    };
    let mut server_terms = Vec::new();
    if vis.all_server_commands {
        server_terms.push(if vis.hide_private_servers {
            format!("NOT {SERVER_PRIVATE}")
        } else {
            "1 = 1".to_owned()
        });
    }
    if !vis.servers.is_empty() {
        server_terms.push(any_of("server_id", &vis.servers));
    }
    if !vis.server_hosts.is_empty() {
        server_terms.push(any_of("host_id", &vis.server_hosts));
    }
    let mut host_terms = Vec::new();
    if vis.all_host_commands {
        host_terms.push("1 = 1".to_owned());
    }
    if !vis.hosts.is_empty() {
        host_terms.push(any_of("host_id", &vis.hosts));
    }
    let or = |terms: Vec<String>| {
        if terms.is_empty() {
            "1 = 0".to_owned()
        } else {
            terms.join(" OR ")
        }
    };
    format!(
        "((server_id IS NOT NULL AND ({})) OR (server_id IS NULL AND ({})))",
        or(server_terms),
        or(host_terms)
    )
}

/// The `WHERE` clause and its values for a list query.
fn list_where(filter: &CommandFilter) -> (String, Vec<String>) {
    let mut values: Vec<String> = Vec::new();
    let mut bind = |value: &str| {
        values.push(value.to_owned());
        format!("${}", values.len())
    };
    let mut clauses = vec![visible_where(&filter.visibility, &mut bind)];
    if let Some(server) = &filter.server_id {
        clauses.push(format!("server_id = {}", bind(server)));
    }
    if let Some(host) = &filter.host_id {
        clauses.push(format!("host_id = {}", bind(host)));
    }
    if !filter.states.is_empty() {
        let list: Vec<String> = filter.states.iter().map(|s| bind(s)).collect();
        clauses.push(format!("state IN ({})", list.join(", ")));
    }
    if let Some(since) = &filter.since {
        clauses.push(format!("updated_at >= {}", bind(since)));
    }
    if let Some(kind) = &filter.kind {
        clauses.push(format!("kind = {}", bind(kind)));
    }
    if !filter.exclude_kinds.is_empty() {
        let list: Vec<String> = filter.exclude_kinds.iter().map(|k| bind(k)).collect();
        clauses.push(format!("kind NOT IN ({})", list.join(", ")));
    }
    if let Some(q) = &filter.q {
        let pattern = format!("%{}%", escape_like(q));
        let p = bind(&pattern);
        clauses.push(format!(
            "(kind LIKE {p} ESCAPE '\\' OR COALESCE(message, '') LIKE {p} ESCAPE '\\')"
        ));
    }
    (clauses.join(" AND "), values)
}

fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

macro_rules! bind_row {
    ($query:expr, $r:expr) => {
        $query
            .bind(&$r.id)
            .bind(&$r.host_id)
            .bind(&$r.server_id)
            .bind(&$r.kind)
            .bind($r.mutating)
            .bind(&$r.payload_json)
            .bind(&$r.actor_id)
            .bind(&$r.target_id)
            .bind(&$r.state)
            .bind($r.attempt)
            .bind($r.max_attempts)
            .bind(&$r.lease_until)
            .bind(&$r.expires_at)
            .bind(&$r.expect_version)
            .bind(&$r.phase)
            .bind($r.percent)
            .bind(&$r.message)
            .bind(&$r.error_code)
            .bind(&$r.result_json)
            .bind($r.completed_after_expiry)
            .bind(&$r.created_at)
            .bind(&$r.started_at)
            .bind(&$r.finished_at)
            .bind(&$r.updated_at)
    };
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

impl CommandRepo for SqlCommandRepo {
    async fn insert_in(&self, tx: &mut Tx, row: &CommandRow) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            bind_row!(sqlx::query(sql::INSERT), row).execute(c).await?;
        });
        Ok(())
    }

    async fn insert_secret_in(
        &self,
        tx: &mut Tx,
        command_id: &str,
        position: i64,
        secret_id: &str,
    ) -> Result<(), DbError> {
        on_tx!(tx, |c| {
            sqlx::query(sql::INSERT_SECRET)
                .bind(command_id)
                .bind(position)
                .bind(secret_id)
                .execute(c)
                .await?;
        });
        Ok(())
    }

    async fn secret_ids(&self, command_id: &str) -> Result<Vec<(i64, String)>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::SECRET_IDS)
            .bind(command_id)
            .fetch_all(e)
            .await?))
    }

    async fn drop_secrets_in(&self, tx: &mut Tx, command_id: &str) -> Result<u64, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query(sql::DROP_SECRETS)
            .bind(command_id)
            .execute(c)
            .await?
            .rows_affected()))
    }

    async fn get(&self, id: &str) -> Result<Option<CommandRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(e)
            .await?))
    }

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<Option<CommandRow>, DbError> {
        Ok(on_tx!(tx, |c| sqlx::query_as(sql::GET)
            .bind(id)
            .fetch_optional(c)
            .await?))
    }

    async fn cancel_of(&self, target_id: &str) -> Result<Option<CommandRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::CANCEL_OF)
            .bind(target_id)
            .fetch_optional(e)
            .await?))
    }

    async fn queued_unserialized(
        &self,
        host_id: &str,
        limit: u32,
    ) -> Result<Vec<CommandRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(
            sql::QUEUED_UNSERIALIZED
        )
        .bind(host_id)
        .bind(i64::from(limit))
        .fetch_all(e)
        .await?))
    }

    async fn queued_heads(&self, host_id: &str, limit: u32) -> Result<Vec<CommandRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::QUEUED_HEADS)
            .bind(host_id)
            .bind(i64::from(limit))
            .fetch_all(e)
            .await?))
    }

    async fn claim(
        &self,
        id: &str,
        at: &str,
        lease_until: &str,
        expires_at: Option<&str>,
    ) -> Result<ClaimOutcome, DbError> {
        let result = on_writer!(&self.db, |e| sqlx::query(sql::CLAIM)
            .bind(lease_until)
            .bind(expires_at)
            .bind(at)
            .bind(id)
            .execute(e)
            .await
            .map(|done| done.rows_affected()));
        match result.map_err(DbError::from) {
            Ok(0) => Ok(ClaimOutcome::Lost),
            Ok(_) => Ok(ClaimOutcome::Claimed),
            Err(DbError::Conflict) => Ok(ClaimOutcome::Busy),
            Err(error) => Err(error),
        }
    }

    async fn release(&self, id: &str, at: &str) -> Result<bool, DbError> {
        let affected = on_writer!(&self.db, |e| sqlx::query(sql::RELEASE)
            .bind(at)
            .bind(id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn ack(
        &self,
        id: &str,
        host_id: &str,
        lease_until: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let sql = ack_sql();
        let affected = on_writer!(&self.db, |e| sqlx::query(AssertSqlSafe(sql))
            .bind(lease_until)
            .bind(at)
            .bind(id)
            .bind(host_id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn progress(
        &self,
        id: &str,
        host_id: &str,
        phase: &str,
        percent: Option<i64>,
        message: &str,
        lease_until: &str,
        at: &str,
    ) -> Result<bool, DbError> {
        let sql = progress_sql();
        let affected = on_writer!(&self.db, |e| sqlx::query(AssertSqlSafe(sql))
            .bind(lease_until)
            .bind(at)
            .bind(phase)
            .bind(percent)
            .bind(message)
            .bind(id)
            .bind(host_id)
            .execute(e)
            .await?
            .rows_affected());
        Ok(affected > 0)
    }

    async fn extend_leases(
        &self,
        host_id: &str,
        ids: &[String],
        lease_until: &str,
        at: &str,
    ) -> Result<u64, DbError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let sql = extend_sql(ids.len());
        Ok(on_writer!(&self.db, |e| {
            let mut query = sqlx::query(AssertSqlSafe(sql))
                .bind(lease_until)
                .bind(at)
                .bind(host_id);
            for id in ids {
                query = query.bind(id);
            }
            query.execute(e).await?.rows_affected()
        }))
    }

    async fn extend_all_active(&self, lease_until: &str, at: &str) -> Result<u64, DbError> {
        let sql = extend_all_sql();
        Ok(on_writer!(&self.db, |e| sqlx::query(AssertSqlSafe(sql))
            .bind(lease_until)
            .bind(at)
            .execute(e)
            .await?
            .rows_affected()))
    }

    async fn finish_in(
        &self,
        tx: &mut Tx,
        id: &str,
        from: &[&str],
        finish: &Finish,
    ) -> Result<bool, DbError> {
        if from.is_empty() {
            return Ok(false);
        }
        let sql = finish_sql(from.len());
        let affected = on_tx!(tx, |c| {
            let mut query = sqlx::query(AssertSqlSafe(sql))
                .bind(finish.state)
                .bind(&finish.at)
                .bind(&finish.error_code)
                .bind(&finish.message)
                .bind(&finish.result_json)
                .bind(finish.completed_after_expiry)
                .bind(id);
            for state in from {
                query = query.bind(*state);
            }
            query.execute(c).await?.rows_affected()
        });
        if affected > 0 {
            on_tx!(tx, |c| {
                sqlx::query(sql::DROP_WAIT).bind(id).execute(c).await?;
            });
        }
        Ok(affected > 0)
    }

    async fn requeue_in(
        &self,
        tx: &mut Tx,
        id: &str,
        from: &[&str],
        at: &str,
    ) -> Result<bool, DbError> {
        if from.is_empty() {
            return Ok(false);
        }
        let sql = requeue_sql(from.len());
        let affected = on_tx!(tx, |c| {
            let mut query = sqlx::query(AssertSqlSafe(sql)).bind(at).bind(id);
            for state in from {
                query = query.bind(*state);
            }
            query.execute(c).await?.rows_affected()
        });
        Ok(affected > 0)
    }

    async fn lapsed(&self, now: &str, limit: u32) -> Result<Vec<CommandRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::LAPSED)
            .bind(now)
            .bind(i64::from(limit))
            .fetch_all(e)
            .await?))
    }

    async fn open_of_kind(&self, host_id: &str, kind: &str) -> Result<Vec<CommandRow>, DbError> {
        Ok(on_reader!(&self.db, |e| sqlx::query_as(sql::OPEN_OF_KIND)
            .bind(host_id)
            .bind(kind)
            .fetch_all(e)
            .await?))
    }

    async fn list(&self, filter: &CommandFilter) -> Result<(Vec<CommandRow>, u64), DbError> {
        let (clause, values) = list_where(filter);
        let dir = if filter.descending { "DESC" } else { "ASC" };
        let column = filter.sort.column();
        let page = format!(
            "SELECT * FROM commands WHERE {clause} ORDER BY {column} {dir}, id {dir} LIMIT ${} OFFSET ${}",
            values.len() + 1,
            values.len() + 2
        );
        let total = format!("SELECT COUNT(*) FROM commands WHERE {clause}");
        let (limit, offset) = (signed(filter.limit), signed(filter.offset));
        let rows: Vec<CommandRow> = on_reader!(&self.db, |e| {
            let mut query = sqlx::query_as(AssertSqlSafe(page));
            for value in &values {
                query = query.bind(value);
            }
            query.bind(limit).bind(offset).fetch_all(e).await?
        });
        let n: i64 = on_reader!(&self.db, |e| {
            let mut query = sqlx::query_scalar(AssertSqlSafe(total));
            for value in &values {
                query = query.bind(value);
            }
            query.fetch_one(e).await?
        });
        Ok((rows, count(n)))
    }

    async fn shows(&self, visibility: &CommandVisibility, id: &str) -> Result<bool, DbError> {
        let mut values: Vec<String> = Vec::new();
        let clause = visible_where(visibility, &mut |value: &str| {
            values.push(value.to_owned());
            format!("${}", values.len())
        });
        let sql = format!(
            "SELECT COUNT(*) FROM commands WHERE id = ${} AND {clause}",
            values.len() + 1
        );
        let n: i64 = on_reader!(&self.db, |e| {
            let mut query = sqlx::query_scalar(AssertSqlSafe(sql));
            for value in &values {
                query = query.bind(value);
            }
            query.bind(id).fetch_one(e).await?
        });
        Ok(n > 0)
    }

    async fn delete_finished_before(&self, before: &str) -> Result<u64, DbError> {
        Ok(on_writer!(&self.db, |e| sqlx::query(sql::DELETE_FINISHED)
            .bind(before)
            .execute(e)
            .await?
            .rows_affected()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_patterns_escape_wildcards() {
        assert_eq!(escape_like("a%b_c\\d"), "a\\%b\\_c\\\\d");
    }

    #[test]
    fn hidden_by_default() {
        let filter = CommandFilter {
            visibility: CommandVisibility::default(),
            server_id: None,
            host_id: None,
            states: Vec::new(),
            since: None,
            kind: None,
            exclude_kinds: Vec::new(),
            q: None,
            sort: CommandSort::Created,
            descending: false,
            offset: 0,
            limit: 10,
        };
        let (clause, values) = list_where(&filter);
        assert_eq!(values.len(), 0);
        assert_eq!(
            clause,
            "((server_id IS NOT NULL AND (1 = 0)) OR (server_id IS NULL AND (1 = 0)))"
        );
    }

    #[test]
    fn placeholders_are_numbered_from_first() {
        assert_eq!(placeholders(3, 2), "$3, $4");
        assert!(finish_sql(2).ends_with("IN ($8, $9)"));
    }
}
