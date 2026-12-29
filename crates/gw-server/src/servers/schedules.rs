//! Scheduled tasks of game servers: restart, console and RCON commands, backups, updates and
//! log cleanups on a cron or daily-time schedule, with an optional in-game warning.
//!
//! Every schedule keeps its next run in the database. The `server_schedules.dispatch` job calls
//! [`ScheduleService::tick`] every minute with the scheduler's clock; the tick checks that the
//! account behind each schedule still holds the verbs of its action (and disables the schedule
//! when it does not), sends warnings that are due, and starts the runs that are due. A run
//! becomes a normal command attributed to the system actor `schedule`; the audit entry of
//! the run names the schedule and the account it runs as.
//!
//! A server has one scheduled run at a time: a run that comes due while an earlier one's
//! command is still open is recorded as skipped. A run that came due more than
//! [`MISSED_GRACE`] ago (the server was down) follows the schedule's missed-run policy: skipped,
//! or run once now however many runs were missed. History is bounded to [`HISTORY_KEEP`] runs
//! per schedule.

pub mod cleanup;
pub mod task;

use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::http::StatusCode;
use gw_db::repo::commands::{CANCELED, EXPIRED, FAILED, SUCCEEDED};
use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::server_schedules::{
    KIND_CRON, KIND_DAILY_AT, OUTCOME_FAILED, OUTCOME_MISSED, OUTCOME_RUNNING, OUTCOME_SKIPPED,
    OUTCOME_SUCCEEDED, ServerScheduleRepo, ServerScheduleRow, ServerScheduleRunRow,
    SqlServerScheduleRepo,
};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use gw_db::{Db, DbError};
use gw_gamedef::{Os, ResourceType};
use gw_protocol::command::{CommandKind, Sensitive};
use gw_protocol::event::ResultData;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use uuid::Uuid;

use self::cleanup::CleanupPlan;
use self::task::{
    Cadence, MAX_NAME, MAX_WARN_SECS, MissedPolicy, TaskAction, TaskParams, WarnVia,
    check_template, render_warning,
};
use super::backups::BackupKind;
use super::config::host_os;
use super::console::check_input;
use super::files::{self, Settled};
use super::service::{ServerAction, ServerService, scope_of};
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::AuthState;
use crate::error::ApiError;
use crate::jobs::clock::stamp;
use crate::jobs::registry::JobDeps;
use crate::jobs::schedule::parse_timezone;
use crate::jobs::{Clock, Job, JobContext, JobFuture, JobReport, Schedule, SystemClock};
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, EffectiveGrants};
use crate::woven::WovenState;
use crate::woven::commands::{CommandActor, NewCommand};

/// Most schedules of one server.
pub const MAX_PER_SERVER: usize = 20;
/// Runs kept per schedule.
pub const HISTORY_KEEP: i64 = 50;
/// How late a run may start and still count as on time; later ones follow the missed policy.
pub const MISSED_GRACE: SignedDuration = SignedDuration::from_mins(5);
/// How long a run may wait for its command before it is recorded as lost.
const STALE_RUN: SignedDuration = SignedDuration::from_hours(6);
/// Actor name of everything the schedules start.
const ACTOR: &str = "schedule";

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

fn db(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("schedule not found"),
        DbError::Conflict => ApiError::Conflict("the change conflicts with existing data".into()),
        other => ApiError::internal(other),
    }
}

fn parse_stamp(text: &str) -> Option<Timestamp> {
    text.parse().ok()
}

/// A short failure text that never carries internal detail.
fn reason(error: &ApiError) -> String {
    let text = match error {
        ApiError::Coded { code, message, .. } => format!("{code}: {message}"),
        ApiError::Internal(_) => "internal error".to_owned(),
        other => other.to_string(),
    };
    text.chars().take(400).collect()
}

/// A schedule to create or replace.
#[derive(Debug, Clone)]
pub struct ScheduleInput {
    /// Name shown to users.
    pub name: String,
    /// `cron` or `daily_at`.
    pub kind: String,
    /// The cron fields or `HH:MM`.
    pub schedule: String,
    /// IANA zone; the server's job time zone when absent.
    pub tz: Option<String>,
    /// The action's name.
    pub action: String,
    /// The action's parameters.
    pub params: serde_json::Value,
    /// Seconds ahead of a run to warn; 0 for no warning.
    pub warn_before_secs: i64,
    /// Warning text template.
    pub warn_command_template: String,
    /// `console` or `rcon`.
    pub warn_via: String,
    /// `skip` or `run_once`.
    pub missed_policy: String,
    /// Whether the schedule runs.
    pub enabled: bool,
}

/// A validated schedule input.
struct Checked {
    name: String,
    kind: &'static str,
    expr: String,
    tz_name: String,
    cadence: Cadence,
    action: TaskAction,
    params: TaskParams,
    warn_before_secs: i64,
    warn_command_template: String,
    warn_via: WarnVia,
    missed: MissedPolicy,
    enabled: bool,
}

/// Why a run starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// The schedule came due.
    Due,
    /// A person asked for it.
    Manual,
}

/// What one pass of the dispatcher did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Runs started.
    pub started: u32,
    /// Runs left out (overlap or missed).
    pub skipped: u32,
    /// Warnings sent.
    pub warned: u32,
    /// Schedules disabled because their account lost a permission.
    pub disabled: u32,
}

/// Whether the account behind a schedule may still run it.
enum Standing {
    Allowed(Box<Authz>),
    Lost(&'static str),
    Unknown,
}

/// Scheduled tasks, attached to [`ServerService`].
pub struct ScheduleService {
    db: Db,
    repo: SqlServerScheduleRepo,
    woven: Arc<WovenState>,
    auth: Arc<AuthState>,
    tz_name: String,
    clock: RwLock<Arc<dyn Clock>>,
}

impl std::fmt::Debug for ScheduleService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduleService").finish_non_exhaustive()
    }
}

/// Attach scheduled tasks to `service`; schedules without a zone use `tz_name`.
pub fn register(service: &Arc<ServerService>, tz_name: &str) {
    let tz_name =
        parse_timezone(tz_name).map_or_else(|_| "UTC".to_owned(), |_| tz_name.trim().to_owned());
    drop(service.schedules.set(Arc::new(ScheduleService {
        db: service.db.clone(),
        repo: SqlServerScheduleRepo::new(service.db.clone()),
        woven: Arc::clone(&service.woven),
        auth: Arc::clone(&service.auth),
        tz_name,
        clock: RwLock::new(Arc::new(SystemClock)),
    })));
}

impl ScheduleService {
    /// The repository.
    pub fn repo(&self) -> &SqlServerScheduleRepo {
        &self.repo
    }

    /// Use `clock` for the times of new and changed schedules.
    pub fn use_clock(&self, clock: Arc<dyn Clock>) {
        *self
            .clock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = clock;
    }

    fn now(&self) -> Timestamp {
        self.clock
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .now()
    }

    /// The zone schedules use when they name none.
    pub fn default_tz(&self) -> &str {
        &self.tz_name
    }

    /// Whether `authz` may see the parameters of a schedule with `action` on `server`: only
    /// those who could run the action.
    pub fn may_see_params(authz: &Authz, server: &GameServerRow, action: &str) -> bool {
        TaskAction::parse(action).is_some_and(|a| Self::require(authz, server, a).is_ok())
    }

    fn require(authz: &Authz, server: &GameServerRow, action: TaskAction) -> Result<(), ApiError> {
        let scope = scope_of(server);
        for verb in action.verbs() {
            authz.authorize(*verb, Some(&scope))?;
        }
        Ok(())
    }

    fn check(&self, input: &ScheduleInput, now: Timestamp) -> Result<Checked, ApiError> {
        let name = input.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control)
        {
            return Err(ApiError::Validation(format!(
                "name: 1 to {MAX_NAME} characters without control characters"
            )));
        }
        let kind = match input.kind.as_str() {
            "cron" => KIND_CRON,
            "daily_at" => KIND_DAILY_AT,
            _ => return Err(ApiError::Validation("kind: `cron` or `daily_at`".into())),
        };
        let tz_name = input
            .tz
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map_or_else(|| self.tz_name.clone(), str::to_owned);
        let tz = parse_timezone(&tz_name).map_err(|e| ApiError::Validation(format!("tz: {e}")))?;
        let expr = input.schedule.trim().to_owned();
        let cadence = Cadence::parse(kind, &expr, &tz)?;
        let action = TaskAction::parse(&input.action).ok_or_else(|| {
            ApiError::Validation(
                "action: `restart`, `command`, `rcon`, `backup`, `update` or `cleanup`".into(),
            )
        })?;
        cadence.check_gap(action, now)?;
        let params = TaskParams::parse(action, &input.params)?;
        if !(0..=MAX_WARN_SECS).contains(&input.warn_before_secs) {
            return Err(ApiError::Validation(format!(
                "warn_before_secs: 0 to {MAX_WARN_SECS}"
            )));
        }
        let template = input.warn_command_template.trim().to_owned();
        if input.warn_before_secs > 0 && template.is_empty() {
            return Err(ApiError::Validation(
                "warn_command_template: required with warn_before_secs".into(),
            ));
        }
        if !template.is_empty() {
            check_template(&template)?;
        }
        let warn_via = WarnVia::parse(&input.warn_via)
            .ok_or_else(|| ApiError::Validation("warn_via: `console` or `rcon`".into()))?;
        let missed = MissedPolicy::parse(&input.missed_policy)
            .ok_or_else(|| ApiError::Validation("missed_policy: `skip` or `run_once`".into()))?;
        Ok(Checked {
            name,
            kind,
            expr,
            tz_name,
            cadence,
            action,
            params,
            warn_before_secs: input.warn_before_secs,
            warn_command_template: template,
            warn_via,
            missed,
            enabled: input.enabled,
        })
    }

    /// The next `count` runs a schedule of `kind`, `schedule` and `tz` would have.
    pub fn preview(
        &self,
        kind: &str,
        schedule: &str,
        tz: Option<&str>,
        count: usize,
    ) -> Result<(String, Vec<String>), ApiError> {
        let tz_name = tz
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map_or_else(|| self.tz_name.clone(), str::to_owned);
        let zone =
            parse_timezone(&tz_name).map_err(|e| ApiError::Validation(format!("tz: {e}")))?;
        let cadence = Cadence::parse(kind, schedule, &zone)?;
        let times = cadence
            .upcoming(self.now(), count)
            .into_iter()
            .map(stamp)
            .collect();
        Ok((tz_name, times))
    }

    /// The schedules of `server`.
    pub async fn list(&self, server: &GameServerRow) -> Result<Vec<ServerScheduleRow>, ApiError> {
        self.repo.for_server(&server.id).await.map_err(db)
    }

    /// The schedule `id` of `server`; 404 for a schedule of another server.
    pub async fn get(
        &self,
        server: &GameServerRow,
        id: &str,
    ) -> Result<ServerScheduleRow, ApiError> {
        self.repo
            .get(id)
            .await
            .map_err(db)?
            .filter(|row| row.server_id == server.id)
            .ok_or_else(|| ApiError::not_found("schedule not found"))
    }

    /// The newest runs of a schedule of `server`.
    pub async fn runs(
        &self,
        server: &GameServerRow,
        id: &str,
        limit: i64,
    ) -> Result<Vec<ServerScheduleRunRow>, ApiError> {
        let row = self.get(server, id).await?;
        self.repo.runs(&row.id, limit).await.map_err(db)
    }

    fn row_of(
        id: String,
        server: &GameServerRow,
        checked: &Checked,
        run_as: Option<String>,
        next_run_at: Option<String>,
        at: &str,
    ) -> ServerScheduleRow {
        ServerScheduleRow {
            id,
            server_id: server.id.clone(),
            name: checked.name.clone(),
            schedule_kind: checked.kind.to_owned(),
            schedule: checked.expr.clone(),
            tz: checked.tz_name.clone(),
            action: checked.action.as_str().to_owned(),
            params_json: checked.params.to_json().to_string(),
            warn_before_secs: checked.warn_before_secs,
            warn_command_template: checked.warn_command_template.clone(),
            warn_via: checked.warn_via.as_str().to_owned(),
            missed_policy: checked.missed.as_str().to_owned(),
            enabled: checked.enabled,
            disabled_reason: None,
            created_by: run_as.clone(),
            run_as,
            next_run_at,
            warned_for: None,
            last_run_at: None,
            last_outcome: None,
            created_at: at.to_owned(),
            updated_at: at.to_owned(),
        }
    }

    fn audit(&self, action: &'static str, authz: &Authz, row: &ServerScheduleRow, ip: IpAddr) {
        self.auth.audit(
            AuditEvent::new(action, audit_actor(authz))
                .target("server_schedule", &row.id)
                .ip(ip)
                .summary(format!(
                    "{} schedule {} of server {}",
                    row.action,
                    crate::audit::summary::label(&row.name),
                    row.server_id
                ))
                .changes(json!({
                    "server": row.server_id,
                    "action": row.action,
                    "schedule_kind": row.schedule_kind,
                    "schedule": row.schedule,
                    "tz": row.tz,
                    "enabled": row.enabled,
                    "run_as": row.run_as,
                })),
        );
    }

    /// Create a schedule on `server`. The caller needs the verbs of its action.
    pub async fn create(
        &self,
        authz: &Authz,
        server: &GameServerRow,
        input: &ScheduleInput,
        ip: IpAddr,
    ) -> Result<ServerScheduleRow, ApiError> {
        let now = self.now();
        let checked = self.check(input, now)?;
        Self::require(authz, server, checked.action)?;
        let existing = self.repo.for_server(&server.id).await.map_err(db)?;
        if existing.len() >= MAX_PER_SERVER {
            return Err(coded(
                StatusCode::CONFLICT,
                "schedule_limit",
                format!("a server has at most {MAX_PER_SERVER} schedules"),
            ));
        }
        let next = checked
            .enabled
            .then(|| checked.cadence.next_after(now))
            .flatten()
            .map(stamp);
        let row = Self::row_of(
            gw_db::new_id(),
            server,
            &checked,
            authz.account_id().map(str::to_owned),
            next,
            &stamp(now),
        );
        self.repo.insert(&row).await.map_err(db)?;
        self.audit("server.schedule.create", authz, &row, ip);
        Ok(row)
    }

    /// Replace schedule `id` of `server`. The caller needs the verbs of the old and the new
    /// action and becomes the account the schedule runs as.
    pub async fn update(
        &self,
        authz: &Authz,
        server: &GameServerRow,
        id: &str,
        input: &ScheduleInput,
        ip: IpAddr,
    ) -> Result<ServerScheduleRow, ApiError> {
        let old = self.get(server, id).await?;
        if let Some(action) = TaskAction::parse(&old.action) {
            Self::require(authz, server, action)?;
        }
        let now = self.now();
        let checked = self.check(input, now)?;
        Self::require(authz, server, checked.action)?;
        let next = checked
            .enabled
            .then(|| checked.cadence.next_after(now))
            .flatten()
            .map(stamp);
        let mut row = Self::row_of(
            old.id.clone(),
            server,
            &checked,
            authz.account_id().map(str::to_owned),
            next,
            &old.created_at,
        );
        row.created_by = old.created_by;
        row.last_run_at = old.last_run_at;
        row.last_outcome = old.last_outcome;
        row.created_at = old.created_at;
        row.updated_at = stamp(now);
        if !self.repo.update(&row).await.map_err(db)? {
            return Err(ApiError::not_found("schedule not found"));
        }
        self.audit("server.schedule.update", authz, &row, ip);
        Ok(row)
    }

    /// Delete schedule `id` of `server`. The caller needs the verbs of its action.
    pub async fn delete(
        &self,
        authz: &Authz,
        server: &GameServerRow,
        id: &str,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        let row = self.get(server, id).await?;
        if let Some(action) = TaskAction::parse(&row.action) {
            Self::require(authz, server, action)?;
        }
        self.repo.delete(&row.id).await.map_err(db)?;
        self.audit("server.schedule.delete", authz, &row, ip);
        Ok(())
    }

    /// Run schedule `id` of `server` now for the caller, who needs the verbs of its action.
    /// The next regular run stays as it was.
    pub async fn run_now(
        &self,
        servers: &ServerService,
        authz: &Authz,
        server: &GameServerRow,
        id: &str,
    ) -> Result<ServerScheduleRunRow, ApiError> {
        let row = self.get(server, id).await?;
        let action = TaskAction::parse(&row.action)
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("stored action")))?;
        Self::require(authz, server, action)?;
        let at = self.now();
        let run = self
            .fire(servers, server, &row, authz, at, at, Trigger::Manual)
            .await
            .map_err(db)?;
        if run.outcome == OUTCOME_SKIPPED {
            return Err(coded(
                StatusCode::CONFLICT,
                "schedule_busy",
                "an earlier scheduled run of this server is still active",
            ));
        }
        Ok(run)
    }

    /// One pass of the dispatcher at `at`: end the runs whose commands finished, check the
    /// accounts, send due warnings and start due runs.
    pub async fn tick(
        &self,
        servers: &ServerService,
        at: Timestamp,
    ) -> Result<TickReport, DbError> {
        let mut report = TickReport::default();
        self.settle(at).await?;
        for row in self.repo.active().await? {
            let Some(action) = TaskAction::parse(&row.action) else {
                continue;
            };
            let Ok(server) = servers.find(&row.server_id).await else {
                continue;
            };
            let Some(account) = row.run_as.clone() else {
                self.disable(&row, "the account behind the schedule no longer exists", at)
                    .await?;
                report.disabled += 1;
                continue;
            };
            let authz = match self.standing(&account, &server, action).await {
                Standing::Allowed(authz) => *authz,
                Standing::Lost(why) => {
                    self.disable(&row, why, at).await?;
                    report.disabled += 1;
                    continue;
                }
                Standing::Unknown => continue,
            };
            let Some(next) = row.next_run_at.as_deref().and_then(parse_stamp) else {
                continue;
            };
            if Self::warn_due(&row, next, at) {
                let left = next.duration_since(at).as_secs();
                match self.warn(servers, &server, &row, left).await {
                    Ok(()) => report.warned += 1,
                    Err(error) => {
                        tracing::debug!(schedule = %row.id, error = %reason(&error), "a schedule warning was not sent");
                    }
                }
                self.repo
                    .set_warned(&row.id, row.next_run_at.as_deref().unwrap_or_default())
                    .await?;
            }
            if at >= next {
                let run = self
                    .fire(servers, &server, &row, &authz, next, at, Trigger::Due)
                    .await?;
                match run.outcome.as_str() {
                    OUTCOME_SKIPPED | OUTCOME_MISSED => report.skipped += 1,
                    _ => report.started += 1,
                }
            }
        }
        Ok(report)
    }

    fn warn_due(row: &ServerScheduleRow, next: Timestamp, at: Timestamp) -> bool {
        row.warn_before_secs > 0
            && !row.warn_command_template.is_empty()
            && at < next
            && next.duration_since(at).as_secs() <= row.warn_before_secs
            && row.warned_for.as_deref() != row.next_run_at.as_deref()
    }

    async fn standing(
        &self,
        account: &str,
        server: &GameServerRow,
        action: TaskAction,
    ) -> Standing {
        let users = SqlUserRepo::new(self.db.clone());
        let user = match users.get(account).await {
            Ok(user) => user,
            Err(DbError::NotFound) => return Standing::Lost("the account no longer exists"),
            Err(_) => return Standing::Unknown,
        };
        let Ok(grants) = EffectiveGrants::load(&self.db, account).await else {
            return Standing::Unknown;
        };
        let authz = Authz::for_user(&user, Arc::new(grants));
        match Self::require(&authz, server, action) {
            Ok(()) => Standing::Allowed(Box::new(authz)),
            Err(_) => Standing::Lost("the account lost a permission the schedule needs"),
        }
    }

    async fn disable(
        &self,
        row: &ServerScheduleRow,
        why: &'static str,
        at: Timestamp,
    ) -> Result<(), DbError> {
        self.repo.disable(&row.id, why, &stamp(at)).await?;
        self.auth.audit(
            AuditEvent::new(
                "server.schedule.disable",
                AuditActor::System { name: ACTOR },
            )
            .target("server_schedule", &row.id)
            .summary(format!(
                "schedule {} of server {} disabled",
                crate::audit::summary::label(&row.name),
                row.server_id
            ))
            .changes(json!({ "reason": why, "run_as": row.run_as, "created_by": row.created_by })),
        );
        Ok(())
    }

    /// Whether the game of `server` can take a console line or RCON command now.
    fn reachable(servers: &ServerService, server: &GameServerRow) -> Result<Uuid, ApiError> {
        if server.delete_requested_at.is_some() {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_deleting",
                "the server is being deleted",
            ));
        }
        if !servers.woven.hub().is_online(&server.host_id) {
            return Err(coded(
                StatusCode::CONFLICT,
                "host_offline",
                "the server's host is not connected",
            ));
        }
        if !matches!(server.actual_state.as_str(), "running" | "starting") {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_not_running",
                "the server is not running",
            ));
        }
        Uuid::parse_str(&server.id).map_err(ApiError::internal)
    }

    /// The actor of the commands a schedule queues: the schedule, for its owner.
    fn actor_of(row: &ServerScheduleRow) -> CommandActor {
        CommandActor::Schedule {
            id: row.id.clone(),
            owner: row.created_by.clone(),
        }
    }

    async fn warn(
        &self,
        servers: &ServerService,
        server: &GameServerRow,
        row: &ServerScheduleRow,
        left_secs: i64,
    ) -> Result<(), ApiError> {
        let action = TaskAction::parse(&row.action).unwrap_or(TaskAction::Restart);
        let line = render_warning(&row.warn_command_template, left_secs, action);
        check_input("warning", &line)?;
        let actor = Self::actor_of(row);
        let server_id = Self::reachable(servers, server)?;
        let kind = match WarnVia::parse(&row.warn_via).unwrap_or(WarnVia::Console) {
            WarnVia::Console => CommandKind::ConsoleInput {
                server_id,
                line: Sensitive::new(line),
                step: None,
            },
            WarnVia::Rcon => CommandKind::RconCommand {
                server_id,
                command: Sensitive::new(line),
            },
        };
        servers
            .commands()
            .enqueue(NewCommand::new(server.host_id.clone(), kind, actor.clone()))
            .await?;
        Ok(())
    }

    /// Start or record the run of `row` that was due at `due`, as seen at `at`.
    #[allow(clippy::too_many_arguments)]
    async fn fire(
        &self,
        servers: &ServerService,
        server: &GameServerRow,
        row: &ServerScheduleRow,
        authz: &Authz,
        due: Timestamp,
        at: Timestamp,
        trigger: Trigger,
    ) -> Result<ServerScheduleRunRow, DbError> {
        let next = if trigger == Trigger::Due {
            Self::next_run(row, at).map(stamp)
        } else {
            row.next_run_at.clone()
        };
        let mut run = ServerScheduleRunRow {
            id: gw_db::new_id(),
            schedule_id: row.id.clone(),
            server_id: row.server_id.clone(),
            scheduled_for: stamp(due),
            started_at: stamp(at),
            finished_at: None,
            outcome: OUTCOME_RUNNING.to_owned(),
            message: String::new(),
            command_id: None,
        };
        let late = at.duration_since(due) > MISSED_GRACE;
        let skip_missed = trigger == Trigger::Due
            && late
            && MissedPolicy::parse(&row.missed_policy) == Some(MissedPolicy::Skip);
        if skip_missed {
            OUTCOME_MISSED.clone_into(&mut run.outcome);
            "came due while the server was down".clone_into(&mut run.message);
            run.finished_at = Some(stamp(at));
            self.repo.insert_run(&run).await?;
        } else if !self
            .repo
            .running_for_server(&row.server_id)
            .await?
            .is_empty()
        {
            OUTCOME_SKIPPED.clone_into(&mut run.outcome);
            "an earlier scheduled run of this server is still active".clone_into(&mut run.message);
            run.finished_at = Some(stamp(at));
            self.repo.insert_run(&run).await?;
        } else {
            // Stored before the action is queued, so a run that is still waiting for its
            // command blocks the next one even when the queueing itself takes a while.
            self.repo.insert_run(&run).await?;
            let (outcome, message) = match self.dispatch(servers, server, row).await {
                Ok((Some(command), message)) => {
                    self.repo
                        .attach_command(&run.id, &command, &message)
                        .await?;
                    run.command_id = Some(command);
                    (OUTCOME_RUNNING, message)
                }
                Ok((None, message)) => (OUTCOME_SUCCEEDED, message),
                Err(error) => (OUTCOME_FAILED, reason(&error)),
            };
            if outcome != OUTCOME_RUNNING {
                self.repo
                    .finish_run(&run.id, outcome, &message, &stamp(at))
                    .await?;
                run.finished_at = Some(stamp(at));
            }
            run.outcome = outcome.to_owned();
            run.message = message;
        }
        self.repo
            .mark_run(&row.id, &stamp(at), next.as_deref(), &run.outcome)
            .await?;
        self.repo.prune_runs(&row.id, HISTORY_KEEP).await?;
        self.audit_run(row, &run, authz);
        Ok(run)
    }

    fn next_run(row: &ServerScheduleRow, after: Timestamp) -> Option<Timestamp> {
        let tz = parse_timezone(&row.tz).ok()?;
        Cadence::parse(&row.schedule_kind, &row.schedule, &tz)
            .ok()?
            .next_after(after)
    }

    fn audit_run(&self, row: &ServerScheduleRow, run: &ServerScheduleRunRow, by: &Authz) {
        self.auth.audit(
            AuditEvent::new("server.schedule.run", AuditActor::System { name: ACTOR })
                .target("server_schedule", &row.id)
                .summary(format!(
                    "{} of server {} by schedule {}: {}",
                    row.action,
                    row.server_id,
                    crate::audit::summary::label(&row.name),
                    run.outcome
                ))
                .changes(json!({
                    "run": run.id,
                    "server": row.server_id,
                    "action": row.action,
                    "outcome": run.outcome,
                    "command": run.command_id,
                    "created_by": row.created_by,
                    "run_as": row.run_as,
                    "started_by": by.account_id(),
                })),
        );
    }

    /// Queue the action of `row`; returns the command whose end ends the run, if any, and a
    /// short summary.
    async fn dispatch(
        &self,
        servers: &ServerService,
        server: &GameServerRow,
        row: &ServerScheduleRow,
    ) -> Result<(Option<String>, String), ApiError> {
        let action = TaskAction::parse(&row.action)
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("stored action")))?;
        let actor = Self::actor_of(row);
        let params: serde_json::Value =
            serde_json::from_str(&row.params_json).map_err(ApiError::internal)?;
        let params = TaskParams::parse(action, &params)?;
        if server.delete_requested_at.is_some() {
            return Err(coded(
                StatusCode::CONFLICT,
                "server_deleting",
                "the server is being deleted",
            ));
        }
        let installed = || -> Result<(), ApiError> {
            if ServerService::has_files(server) {
                Ok(())
            } else {
                Err(coded(
                    StatusCode::CONFLICT,
                    "server_not_installed",
                    "the server is not installed",
                ))
            }
        };
        match (action, params) {
            (TaskAction::Restart, _) => {
                installed()?;
                let queued = servers
                    .run_action(None, Some(&actor), server, ServerAction::Restart, None)
                    .await?;
                Ok((Some(queued.id), "restart queued".to_owned()))
            }
            (TaskAction::Update, TaskParams::Update { validate }) => {
                installed()?;
                let queued = servers
                    .run_action(
                        None,
                        Some(&actor),
                        server,
                        ServerAction::Update { validate },
                        None,
                    )
                    .await?;
                Ok((Some(queued.id), "update queued".to_owned()))
            }
            (TaskAction::Backup, _) => {
                let backups = servers.backups.get().ok_or_else(|| {
                    ApiError::internal(anyhow::anyhow!("backups are not attached"))
                })?;
                let backup = backups
                    .create_for(
                        servers,
                        None,
                        Some(&actor),
                        server,
                        BackupKind::Scheduled,
                        "",
                        None,
                    )
                    .await?;
                Ok((backup.command_id, "backup queued".to_owned()))
            }
            (TaskAction::Command, TaskParams::Command(line)) => {
                check_input("line", &line)?;
                let server_id = Self::reachable(servers, server)?;
                let queued = servers
                    .commands()
                    .enqueue(NewCommand::new(
                        server.host_id.clone(),
                        CommandKind::ConsoleInput {
                            server_id,
                            line: Sensitive::new(line),
                            step: None,
                        },
                        actor.clone(),
                    ))
                    .await?;
                Ok((Some(queued.id), "console line queued".to_owned()))
            }
            (TaskAction::Rcon, TaskParams::Rcon(command)) => {
                check_input("command", &command)?;
                let server_id = Self::reachable(servers, server)?;
                let queued = servers
                    .commands()
                    .enqueue(NewCommand::new(
                        server.host_id.clone(),
                        CommandKind::RconCommand {
                            server_id,
                            command: Sensitive::new(command),
                        },
                        actor.clone(),
                    ))
                    .await?;
                Ok((Some(queued.id), "RCON command queued".to_owned()))
            }
            (TaskAction::Cleanup, TaskParams::Cleanup(plan)) => {
                self.cleanup(servers, server, &plan, &actor).await
            }
            _ => Err(ApiError::internal(anyhow::anyhow!(
                "stored parameters do not fit the action"
            ))),
        }
    }

    /// The log directory a cleanup of `plan` works in: a `log_path_root` resource of the
    /// server's definition, never anything the plan spells out as a path.
    async fn cleanup_root(
        servers: &ServerService,
        server: &GameServerRow,
        plan: &CleanupPlan,
    ) -> Result<String, ApiError> {
        let host = servers.host(&server.host_id).await?;
        let os = host_os(&host.os).ok_or_else(|| {
            coded(
                StatusCode::CONFLICT,
                "host_os_unknown",
                "the host has not reported its operating system yet",
            )
        })?;
        let effective = servers.effective_config(server).await?;
        effective
            .resolved
            .resources
            .iter()
            .filter(|r| r.kind == ResourceType::LogPathRoot && r.key == plan.root)
            .find_map(|r| {
                let path = match os {
                    Os::Windows => r.path_windows.as_deref(),
                    Os::Linux => r.path_linux.as_deref(),
                }?;
                gw_common::paths::validate_relative(path).ok()
            })
            .ok_or_else(|| {
                coded(
                    StatusCode::CONFLICT,
                    "cleanup_root_unknown",
                    format!("the game defines no log directory `{}`", plan.root),
                )
            })
    }

    async fn cleanup(
        &self,
        servers: &ServerService,
        server: &GameServerRow,
        plan: &CleanupPlan,
        actor: &CommandActor,
    ) -> Result<(Option<String>, String), ApiError> {
        let dir = Self::cleanup_root(servers, server, plan).await?;
        let server_id = files::check_writable(servers, server).await?;
        let commands = servers.commands();
        let mut finished = commands.subscribe_finished();
        let listing = commands
            .enqueue(NewCommand::new(
                server.host_id.clone(),
                CommandKind::FileList {
                    server_id,
                    path: dir.clone(),
                },
                actor.clone(),
            ))
            .await?;
        let settled =
            files::settle(servers, &mut finished, &listing.id, files::RESULT_WAIT).await?;
        let Settled::Done(Some(ResultData::DirListing { entries, .. })) = settled else {
            return Err(coded(
                StatusCode::GATEWAY_TIMEOUT,
                "cleanup_listing_failed",
                "the host did not list the directory in time",
            ));
        };
        let now_ms = self.now().as_millisecond();
        let doomed = plan.doomed(&dir, &entries, now_ms);
        let mut last = None;
        for path in &doomed {
            let queued = commands
                .enqueue(NewCommand::new(
                    server.host_id.clone(),
                    CommandKind::FileDelete {
                        server_id,
                        path: path.clone(),
                        recursive: false,
                    },
                    actor.clone(),
                ))
                .await?;
            last = Some(queued.id);
        }
        Ok((last, format!("{} files queued for deletion", doomed.len())))
    }

    /// End the runs whose command finished, and the ones that waited too long.
    async fn settle(&self, at: Timestamp) -> Result<(), DbError> {
        for run in self.repo.running().await? {
            let command = match &run.command_id {
                Some(id) => self.woven.commands().get(id).await?,
                None => None,
            };
            let ended = command.as_ref().and_then(|c| match c.state.as_str() {
                SUCCEEDED => Some((OUTCOME_SUCCEEDED, String::new())),
                FAILED | CANCELED | EXPIRED => Some((
                    OUTCOME_FAILED,
                    c.message
                        .clone()
                        .unwrap_or_else(|| format!("the command {}", c.state)),
                )),
                _ => None,
            });
            let stale = parse_stamp(&run.started_at)
                .is_none_or(|started| at.duration_since(started) > STALE_RUN);
            let Some((outcome, message)) = ended
                .or_else(|| stale.then(|| (OUTCOME_FAILED, "no result was reported".to_owned())))
            else {
                continue;
            };
            let message: String = if message.is_empty() {
                run.message.clone()
            } else {
                message.chars().take(400).collect()
            };
            if self
                .repo
                .finish_run(&run.id, outcome, &message, &stamp(at))
                .await?
            {
                self.repo.set_outcome(&run.schedule_id, outcome).await?;
            }
        }
        Ok(())
    }
}

/// Starts the scheduled tasks that are due, every minute.
pub struct ScheduleDispatch {
    servers: Option<Arc<ServerService>>,
}

impl ScheduleDispatch {
    /// The job for the server described by `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            servers: deps.servers.clone(),
        }
    }
}

impl Job for ScheduleDispatch {
    fn name(&self) -> &'static str {
        "server_schedules.dispatch"
    }

    fn description(&self) -> &'static str {
        "Send warnings and start the scheduled tasks of game servers that are due"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(Duration::from_mins(1))
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let Some(servers) = &self.servers else {
                return Ok(JobReport::new("no servers"));
            };
            let Some(schedules) = servers.schedules.get() else {
                return Ok(JobReport::new("no schedules"));
            };
            let report = schedules.tick(servers, ctx.clock.now()).await?;
            Ok(JobReport::new(format!(
                "{} started, {} skipped, {} warned, {} disabled",
                report.started, report.skipped, report.warned, report.disabled
            )))
        })
    }
}
