//! What happened before the demo started: backups and schedules, activity, notifications,
//! audit entries and metric history.

use anyhow::Context;
use gw_db::repo::audit::{AuditRepo, AuditRow, SqlAuditRepo};
use gw_db::repo::backups::{BackupRepo, BackupRow, BackupScheduleRow, SqlBackupRepo};
use gw_db::repo::commands::{CommandRepo, CommandRow, SqlCommandRepo};
use gw_db::repo::host_metrics::{HostMetricsRepo, HostMetricsRow, SqlHostMetricsRepo};
use gw_db::repo::notifications::{NotificationRepo, NotificationRow, SqlNotificationRepo};
use gw_db::repo::server_metrics::{ServerMetricsRepo, ServerMetricsRow, SqlServerMetricsRepo};
use gw_db::repo::server_schedules::{
    KIND_CRON, KIND_DAILY_AT, OUTCOME_SUCCEEDED, ServerScheduleRepo, ServerScheduleRow,
    SqlServerScheduleRepo,
};
use gw_db::{Db, new_id};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ServerRunState;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::clock::DemoClock;
use super::data::{DemoServer, HostRef};
use super::people::People;
use super::woven::{HOSTS, HostSpec};
use crate::auth::{now, timestamp};

const DAY: i64 = 24 * 60;
const MINUTES_OF_HISTORY: i64 = DAY;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// A slow wave around zero, so a series moves but is at its base value at minute zero.
#[allow(clippy::cast_precision_loss)]
fn swing(minute: i64, period: f64) -> f64 {
    let t = minute as f64 / period;
    t.sin() * 0.7 + (t * 3.7).sin() * 0.3
}

/// An audit entry: who did what, when and how it ended.
struct Entry {
    minutes: i64,
    actor: &'static str,
    action: &'static str,
    target: &'static str,
    server: Option<&'static str>,
    outcome: &'static str,
    ip: &'static str,
    summary: &'static str,
    /// The setting changed, with its value before and after as JSON.
    setting: Option<(&'static str, &'static str, &'static str)>,
}

/// A changed setting, recorded the way the settings API does.
const fn setting(
    minutes: i64,
    key: &'static str,
    before: &'static str,
    after: &'static str,
) -> Entry {
    Entry {
        setting: Some((key, before, after)),
        ..entry(
            minutes,
            "alex.morgan",
            "setting.update",
            "setting",
            None,
            "",
        )
    }
}

const fn entry(
    minutes: i64,
    actor: &'static str,
    action: &'static str,
    target: &'static str,
    server: Option<&'static str>,
    summary: &'static str,
) -> Entry {
    Entry {
        minutes,
        actor,
        action,
        target,
        server,
        outcome: "success",
        ip: "192.0.2.50",
        summary,
        setting: None,
    }
}

const AUDIT: &[Entry] = &[
    entry(8, "casey.quinn", "auth.login", "user", None, "signed in"),
    entry(
        12,
        "alex.morgan",
        "server.start",
        "server",
        Some("Arena Nights"),
        "started Arena Nights",
    ),
    entry(
        26,
        "casey.quinn",
        "backup.create",
        "server",
        Some("Survival World"),
        "backed up Survival World",
    ),
    entry(
        41,
        "jamie.lee",
        "server.update",
        "server",
        Some("Creative Build"),
        "changed the settings of Creative Build",
    ),
    Entry {
        outcome: "denied",
        ip: "198.51.100.23",
        ..entry(
            67,
            "jamie.lee",
            "authz.denied",
            "server",
            Some("Stone Keep"),
            "was refused to stop Stone Keep",
        )
    },
    entry(
        95,
        "casey.quinn",
        "user.invite",
        "user",
        None,
        "invited robin.okafor@example.com",
    ),
    entry(
        150,
        "casey.quinn",
        "role.create",
        "role",
        None,
        "created the role Event Host",
    ),
    entry(
        152,
        "casey.quinn",
        "role.assign",
        "user",
        None,
        "gave sam.rivera the role Event Host",
    ),
    entry(
        240,
        "alex.morgan",
        "profile.update",
        "profile",
        None,
        "edited the Stonehaven default profile",
    ),
    entry(
        410,
        "sam.rivera",
        "server.schedule.run",
        "server",
        Some("Hardcore Weekend"),
        "ran a schedule of Hardcore Weekend",
    ),
    Entry {
        outcome: "error",
        ..entry(
            620,
            "casey.quinn",
            "server.start",
            "server",
            Some("Stone Keep Test"),
            "could not start Stone Keep Test",
        )
    },
    setting(200, "metrics.server_retention_days", "14", "30"),
    setting(202, "metrics.host_retention_days", "30", "90"),
    setting(DAY + 90, "security.autoblock.threshold", "20", "10"),
    setting(3 * DAY + 15, "updates.keep_snapshots", "1", "3"),
    setting(3 * DAY + 16, "updates.health_timeout_secs", "300", "600"),
    setting(5 * DAY + 45, "auth.registration_enabled", "true", "false"),
    entry(
        DAY + 30,
        "alex.morgan",
        "game.file.upload",
        "game",
        None,
        "uploaded dustline-arena-0.9.2.tar.gz",
    ),
    Entry {
        outcome: "denied",
        ip: "203.0.113.77",
        ..entry(
            DAY + 300,
            "taylor.brooks",
            "auth.login",
            "user",
            None,
            "sign-in refused: account disabled",
        )
    },
    entry(
        2 * DAY,
        "casey.quinn",
        "host.enroll_token_create",
        "host",
        None,
        "created a token for Garage Box",
    ),
    entry(
        6 * DAY,
        "casey.quinn",
        "server.create",
        "server",
        Some("Survival World"),
        "created Survival World",
    ),
];

/// Writes the history of a seeded demo.
pub(super) struct History<'a> {
    db: &'a Db,
    clock: DemoClock,
    people: &'a People,
    hosts: &'a [HostRef],
    servers: &'a [DemoServer],
}

impl<'a> History<'a> {
    pub(super) fn new(
        db: &'a Db,
        clock: DemoClock,
        people: &'a People,
        hosts: &'a [HostRef],
        servers: &'a [DemoServer],
    ) -> Self {
        Self {
            db,
            clock,
            people,
            hosts,
            servers,
        }
    }

    pub(super) async fn insert(&self) -> anyhow::Result<()> {
        self.backups().await?;
        self.schedules().await?;
        self.activity().await?;
        self.notifications().await?;
        self.metrics().await
    }

    fn server(&self, name: &str) -> anyhow::Result<&DemoServer> {
        self.servers
            .iter()
            .find(|s| s.name == name)
            .with_context(|| format!("no demo server {name}"))
    }

    async fn backups(&self) -> anyhow::Result<()> {
        let repo = SqlBackupRepo::new(self.db.clone());
        let taken = [
            (
                "Survival World",
                "manual",
                40,
                "Before the weekend event",
                0,
            ),
            ("Survival World", "scheduled", 600, "", 1),
            ("Survival World", "scheduled", 600 + DAY, "", 2),
            (
                "Survival World",
                "pre_update",
                30 * 60,
                "Taken before updating to 1.21.4",
                3,
            ),
            ("Survival World", "scheduled", 600 + 2 * DAY, "", 4),
            ("Stone Keep", "scheduled", 610, "", 5),
            ("Stone Keep", "manual", 2 * DAY, "Keep finished", 6),
            ("Hardcore Weekend", "manual", 5 * DAY, "Week one", 7),
        ];
        for (name, kind, minutes, note, number) in taken {
            let server = self.server(name)?;
            let id = new_id();
            let at = self.clock.ago(minutes);
            let row = BackupRow {
                id: id.clone(),
                server_id: Some(server.id.clone()),
                source_server_id: server.id.clone(),
                owner_id: Some(self.people.admin().to_owned()),
                server_name_snapshot: server.name.to_owned(),
                host_id: server.host_id.clone(),
                game_id: server.game_id.clone(),
                kind: kind.to_owned(),
                status: "ready".to_owned(),
                size: 188_743_680 - number * 2_621_440,
                sha256: "c3".repeat(32),
                path_on_woven: format!("{}/{id}.tar.gz", server.id),
                include_json: r#"["world","server.properties"]"#.to_owned(),
                files: 412 - number * 3,
                skipped_json: "[]".to_owned(),
                skipped_total: 0,
                unsent_json: "[]".to_owned(),
                note: note.to_owned(),
                error: None,
                command_id: None,
                created_at: at.clone(),
                updated_at: at,
            };
            let repo = repo.clone();
            self.db
                .tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
                .await
                .context("cannot store a backup")?;
        }
        for (name, last_run, keep) in [("Survival World", 600, 7), ("Stone Keep", 610, 5)] {
            repo.put_schedule(&BackupScheduleRow {
                server_id: self.server(name)?.id.clone(),
                cron: Some(self.clock.daily_cron(last_run)),
                keep_last: keep,
                pre_update: true,
                // Far enough ahead that no run starts while the demo is up.
                next_run_at: Some(self.clock.ahead(DAY - last_run)),
                last_run_at: Some(self.clock.ago(last_run)),
                updated_at: self.clock.ago(6 * DAY),
            })
            .await
            .context("cannot store backup settings")?;
        }
        Ok(())
    }

    async fn schedules(&self) -> anyhow::Result<()> {
        let repo = SqlServerScheduleRepo::new(self.db.clone());
        let server = self.server("Survival World")?;
        let admin = self.people.admin();
        let planned = [
            (
                "Nightly restart",
                KIND_DAILY_AT,
                "05:00",
                "restart",
                "{}",
                true,
            ),
            (
                "Friday event notice",
                KIND_CRON,
                "0 18 * * 5",
                "command",
                r#"{"line":"say The event starts in one hour"}"#,
                true,
            ),
            (
                "Save before the weekend",
                KIND_CRON,
                "0 12 * * 6",
                "backup",
                "{}",
                false,
            ),
        ];
        for (name, kind, schedule, action, params, enabled) in planned {
            repo.insert(&ServerScheduleRow {
                id: new_id(),
                server_id: server.id.clone(),
                name: name.to_owned(),
                schedule_kind: kind.to_owned(),
                schedule: schedule.to_owned(),
                tz: "UTC".to_owned(),
                action: action.to_owned(),
                params_json: params.to_owned(),
                warn_before_secs: 0,
                warn_command_template: String::new(),
                warn_via: "console".to_owned(),
                missed_policy: "skip".to_owned(),
                enabled,
                disabled_reason: None,
                created_by: Some(admin.to_owned()),
                run_as: Some(admin.to_owned()),
                next_run_at: enabled.then(|| self.clock.ahead(DAY)),
                warned_for: None,
                last_run_at: enabled.then(|| self.clock.ago(9 * 60)),
                last_outcome: enabled.then(|| OUTCOME_SUCCEEDED.to_owned()),
                created_at: self.clock.ago(5 * DAY),
                updated_at: self.clock.ago(5 * DAY),
            })
            .await
            .context("cannot store a schedule")?;
        }
        Ok(())
    }

    async fn activity(&self) -> anyhow::Result<()> {
        let repo = SqlCommandRepo::new(self.db.clone());
        let past = [
            ("Arena Nights", "server_start", 12, "alex.morgan", None),
            ("Survival World", "server_restart", 180, "casey.quinn", None),
            ("Creative Build", "server_start", 300, "jamie.lee", None),
            ("Hardcore Weekend", "server_start", 410, "sam.rivera", None),
            (
                "Stone Keep Test",
                "server_start",
                620,
                "casey.quinn",
                Some("start_failed"),
            ),
            ("Stone Keep", "server_start", 700, "alex.morgan", None),
            ("Salvage Run", "server_stop", DAY, "jamie.lee", None),
        ];
        for (name, kind, minutes, actor, error) in past {
            let server = self.server(name)?;
            let server_id = Uuid::parse_str(&server.id)?;
            let payload = match kind {
                "server_stop" => CommandKind::ServerStop {
                    server_id,
                    graceful_timeout_secs: 30,
                },
                _ => CommandKind::ServerStart {
                    server_id,
                    profile: None,
                    first_start: false,
                },
            };
            let at = self.clock.ago(minutes);
            let finished = self.clock.ago(minutes - 1);
            let row = CommandRow {
                id: new_id(),
                host_id: server.host_id.clone(),
                server_id: Some(server.id.clone()),
                kind: kind.to_owned(),
                mutating: true,
                payload_json: serde_json::to_string(&payload)?,
                actor_id: Some(self.people.id(actor).to_owned()),
                target_id: None,
                state: if error.is_some() {
                    "failed"
                } else {
                    "succeeded"
                }
                .to_owned(),
                attempt: 1,
                max_attempts: 1,
                lease_until: None,
                expires_at: None,
                expect_version: None,
                phase: None,
                percent: None,
                message: error.map(|_| "the process exited during start".to_owned()),
                error_code: error.map(str::to_owned),
                result_json: None,
                completed_after_expiry: false,
                created_at: at.clone(),
                started_at: Some(at),
                finished_at: Some(finished.clone()),
                updated_at: finished,
            };
            let repo = repo.clone();
            self.db
                .tx(move |tx| Box::pin(async move { repo.insert_in(tx, &row).await }))
                .await
                .context("cannot store an activity")?;
        }
        Ok(())
    }

    async fn notifications(&self) -> anyhow::Result<()> {
        let repo = SqlNotificationRepo::new(self.db.clone());
        let crashed = self
            .servers
            .iter()
            .find(|s| s.state == ServerRunState::Crashed)
            .context("no crashed demo server")?;
        let items = [
            (
                "error",
                "Server crashed",
                "Stone Keep Test exited unexpectedly",
                Some(format!("/servers/{}", crashed.id)),
                12,
                false,
            ),
            (
                "warning",
                "Woven update available",
                "Garage Box runs an older Woven version",
                Some("/hosts".to_owned()),
                120,
                false,
            ),
            (
                "success",
                "Backup finished",
                "Survival World was backed up",
                None,
                40,
                true,
            ),
            (
                "info",
                "New account",
                "noor.haddad accepted an invitation",
                None,
                3 * DAY,
                true,
            ),
            (
                "info",
                "Host enrolled",
                "Garage Box joined as a new host",
                Some("/hosts".to_owned()),
                6 * DAY,
                true,
            ),
        ];
        for (level, title, body, link, minutes, read) in &items {
            let at = self.clock.ago(*minutes);
            repo.insert(&NotificationRow {
                id: new_id(),
                user_id: self.people.admin().to_owned(),
                level: (*level).to_owned(),
                title: (*title).to_owned(),
                body: (*body).to_owned(),
                link: link.clone(),
                created_at: at.clone(),
                read_at: read.then_some(at),
            })
            .await
            .context("cannot store a notification")?;
        }
        Ok(())
    }

    /// The audit trail. It pages by id, so this is stored once the hosts have connected: the
    /// entries the server wrote for that then come after these.
    pub(super) async fn audit(&self) -> anyhow::Result<()> {
        // Ids are time ordered and the log pages by them, so the oldest is stored first.
        let mut entries: Vec<&Entry> = AUDIT.iter().collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.minutes));
        let rows: Vec<AuditRow> = entries
            .into_iter()
            .map(|entry| AuditRow {
                id: new_id(),
                at: self.clock.ago(entry.minutes),
                actor_type: "user".to_owned(),
                actor_id: Some(self.people.id(entry.actor).to_owned()),
                actor_display: entry.actor.to_owned(),
                action: entry.action.to_owned(),
                target_type: Some(entry.target.to_owned()),
                target_id: entry
                    .server
                    .and_then(|name| self.server(name).ok())
                    .map(|s| s.id.clone())
                    .or_else(|| entry.setting.map(|(key, ..)| key.to_owned()))
                    .or_else(|| {
                        (entry.target == "user").then(|| self.people.id(entry.actor).to_owned())
                    }),
                outcome: entry.outcome.to_owned(),
                ip: Some(entry.ip.to_owned()),
                request_id: None,
                summary: match entry.setting {
                    Some((key, ..)) => format!("changed setting {key}"),
                    None => entry.summary.to_owned(),
                },
                changes: entry.setting.map(|(_, before, after)| {
                    format!(r#"{{"value":{{"before":{before},"after":{after}}}}}"#)
                }),
            })
            .collect();
        SqlAuditRepo::new(self.db.clone())
            .insert_batch(&rows)
            .await
            .context("cannot store audit entries")?;
        Ok(())
    }

    /// History up to the current minute, where it meets the values the hosts report. Its
    /// shape counts back from that minute, so every run draws the same curves.
    async fn metrics(&self) -> anyhow::Result<()> {
        let end = now()
            .replace_second(0)
            .and_then(|t| t.replace_nanosecond(0))
            .context("cannot round the current time")?;
        let minutes = -MINUTES_OF_HISTORY..0;
        let host_repo = SqlHostMetricsRepo::new(self.db.clone());
        for host in self.hosts {
            let spec = HOSTS.get(host.index).context("unknown demo host")?;
            let rows: Vec<HostMetricsRow> = minutes
                .clone()
                .map(|minute| Self::host_row(host, spec, end, minute))
                .collect();
            host_repo
                .upsert(&rows)
                .await
                .context("cannot store host history")?;
        }
        let server_repo = SqlServerMetricsRepo::new(self.db.clone());
        for server in self
            .servers
            .iter()
            .filter(|s| s.state == ServerRunState::Running)
        {
            let rows: Vec<ServerMetricsRow> = minutes
                .clone()
                .map(|minute| {
                    #[allow(clippy::cast_precision_loss)]
                    let memory = server.memory_bytes() as f64;
                    let players = f64::from(server.players.unwrap_or_default());
                    #[allow(clippy::cast_possible_truncation)]
                    ServerMetricsRow {
                        server_id: server.id.clone(),
                        minute: timestamp(end + Duration::minutes(minute)),
                        cpu_avg: f64::from(server.cpu) * (1.0 + 0.45 * swing(minute, 43.0)),
                        ram_avg: (memory * (1.0 + 0.12 * swing(minute, 97.0))) as i64,
                        players_avg: Some((players * (1.0 + 0.6 * swing(minute, 131.0))).round()),
                        rx_avg: None,
                        tx_avg: None,
                    }
                })
                .collect();
            server_repo
                .upsert(&rows)
                .await
                .context("cannot store server history")?;
        }
        Ok(())
    }

    #[allow(clippy::cast_possible_truncation)]
    fn host_row(
        host: &HostRef,
        spec: &HostSpec,
        end: OffsetDateTime,
        minute: i64,
    ) -> HostMetricsRow {
        HostMetricsRow {
            host_id: host.id.clone(),
            minute: timestamp(end + Duration::minutes(minute)),
            cpu_avg: f64::from(spec.cpu_percent) * (1.0 + 0.5 * swing(minute, 53.0)),
            ram_avg: (f64::from(spec.memory_used_gib) * GIB * (1.0 + 0.1 * swing(minute, 89.0)))
                as i64,
            rx_avg: (f64::from(spec.network.0) * (1.0 + 0.6 * swing(minute, 29.0))) as i64,
            tx_avg: (f64::from(spec.network.1) * (1.0 + 0.6 * swing(minute, 37.0))) as i64,
        }
    }
}
