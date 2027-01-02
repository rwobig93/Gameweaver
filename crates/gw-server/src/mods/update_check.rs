//! The `mods.update_check` job: find newer versions of the mods servers have and tell the
//! owners of those servers. Nothing is installed.
//!
//! Workshop items are looked up in batches through the Steam Web API (their `time_updated`);
//! manual mods compare against the newest file of the same name in the game's file store.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use gw_db::Db;
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::mods::{ModRepo, ModRow, SOURCE_MANUAL, SOURCE_WORKSHOP, SqlModRepo};
use gw_protocol::browser::NotificationLevel;

use super::workshop::{WorkshopClient, parse_item};
use super::{is_newer, manual};
use crate::auth::{now, timestamp};
use crate::events::EventBus;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Progress, Schedule};
use crate::notifications::{NewNotification, Notifier};

/// Time between checks unless an operator reschedules the job.
const CHECK_INTERVAL: Duration = Duration::from_hours(1);

/// Counts of one check.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UpdateReport {
    /// Mods checked.
    pub checked: usize,
    /// Mods with a newer version found by this check.
    pub updated: usize,
    /// Mods whose check failed.
    pub failed: usize,
    /// Notifications sent.
    pub notified: usize,
}

/// Checks the mods servers have for newer versions.
#[derive(Debug, Clone)]
pub struct UpdateChecker {
    db: Db,
    events: Arc<EventBus>,
    progress: Progress,
}

impl UpdateChecker {
    /// The checker over `db`, publishing notifications on `events`.
    pub fn new(db: Db, events: Arc<EventBus>) -> Self {
        Self {
            db,
            events,
            progress: Progress::detached(),
        }
    }

    /// Report to `progress` what the check does.
    #[must_use]
    pub fn with_progress(mut self, progress: &Progress) -> Self {
        self.progress = progress.clone();
        self
    }

    /// Check every mod in use: workshop items through `workshop`, manual mods through the
    /// file store. A newer version is recorded once and its servers' owners are told.
    pub async fn check(
        &self,
        workshop: Option<&WorkshopClient>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> anyhow::Result<UpdateReport> {
        let repo = SqlModRepo::new(self.db.clone());
        let mut report = UpdateReport::default();
        let at = timestamp(now());
        let mut newer: Vec<ModRow> = Vec::new();

        let workshop_mods = repo.in_use(SOURCE_WORKSHOP).await?;
        if !workshop_mods.is_empty() {
            report.checked += workshop_mods.len();
            self.progress
                .stage("mods from the workshop", Some(workshop_mods.len()));
            match workshop {
                Some(client) => {
                    let ids: Vec<u64> = workshop_mods
                        .iter()
                        .filter_map(|m| parse_item(&m.external_id))
                        .collect();
                    match cancel.run_until_cancelled(client.details(&ids)).await {
                        None => report.checked = 0,
                        Some(Ok(items)) => {
                            let times: BTreeMap<u64, u64> =
                                items.iter().map(|i| (i.item_id, i.time_updated)).collect();
                            for row in workshop_mods {
                                let found = parse_item(&row.external_id)
                                    .and_then(|id| times.get(&id).copied());
                                self.progress.advance(1);
                                let Some(time) = found else {
                                    self.progress.warn(&format!(
                                        "{}: the workshop does not know it",
                                        row.name
                                    ));
                                    report.failed += 1;
                                    continue;
                                };
                                let latest = time.to_string();
                                if is_newer(SOURCE_WORKSHOP, &row.latest_version, &latest)
                                    || row.latest_version.is_empty()
                                {
                                    repo.set_latest(&row.id, &latest, None, &at).await?;
                                    if !row.latest_version.is_empty() {
                                        self.found(&row.name);
                                        newer.push(ModRow {
                                            latest_version: latest,
                                            ..row
                                        });
                                    }
                                }
                            }
                        }
                        Some(Err(error)) => {
                            self.progress.error(&format!("the workshop: {error}"));
                            tracing::warn!(%error, "workshop update check failed");
                            report.failed += workshop_mods.len();
                        }
                    }
                }
                None => report.failed += workshop_mods.len(),
            }
        }

        let manual_mods = repo.in_use(SOURCE_MANUAL).await?;
        if !manual_mods.is_empty() {
            self.progress
                .stage("mods from uploaded files", Some(manual_mods.len()));
        }
        for row in manual_mods {
            // The owners still hear of what was found before, because it is found only once.
            if cancel.is_cancelled() {
                break;
            }
            self.progress.advance(1);
            report.checked += 1;
            let file = match manual::newest(&self.db, &row.game_id, &row.external_id).await {
                Ok(Some(file)) => file,
                Ok(None) => continue,
                Err(error) => {
                    self.progress.warn(&format!("{}: {error}", row.name));
                    tracing::warn!(%error, "manual mod update check failed");
                    report.failed += 1;
                    continue;
                }
            };
            if row.file_id.as_deref() != Some(file.id.as_str())
                || row.latest_version != file.version
            {
                repo.set_latest(&row.id, &file.version, Some(&file.id), &at)
                    .await?;
                if is_newer(SOURCE_MANUAL, &row.latest_version, &file.version) {
                    self.found(&row.name);
                    newer.push(ModRow {
                        latest_version: file.version.clone(),
                        file_id: Some(file.id.clone()),
                        ..row
                    });
                }
            }
        }

        report.updated = newer.len();
        report.notified = self.notify(&newer).await?;
        Ok(report)
    }

    fn found(&self, name: &str) {
        self.progress.count("updated", 1);
        self.progress
            .info(&format!("{name}: a newer version is available"));
    }

    /// Tell the owner of each server whose installed version is older than the new one.
    async fn notify(&self, newer: &[ModRow]) -> anyhow::Result<usize> {
        if newer.is_empty() {
            return Ok(0);
        }
        let repo = SqlModRepo::new(self.db.clone());
        let servers = SqlGameServerRepo::new(self.db.clone());
        let notifier = Notifier::new(self.db.clone(), Arc::clone(&self.events));
        let mut sent = 0;
        let mut told: BTreeSet<(String, String, String)> = BTreeSet::new();
        for row in newer {
            for server_id in repo.servers_with(&row.id).await? {
                let Some(view) = repo.server_mod(&server_id, &row.id).await? else {
                    continue;
                };
                if !is_newer(
                    &row.source,
                    &view.server_mod.installed_version,
                    &row.latest_version,
                ) {
                    continue;
                }
                let Ok(server) = servers.get(&server_id).await else {
                    continue;
                };
                let Some(owner) = server.owner_id.clone() else {
                    continue;
                };
                if !told.insert((owner.clone(), server.id.clone(), row.id.clone())) {
                    continue;
                }
                let note = NewNotification::new(
                    owner,
                    NotificationLevel::Info,
                    truncate(&format!("Mod update available: {}", row.name), 200),
                )
                .body(truncate(
                    &format!(
                        "A newer version of {} is available for {}. Use Update mods to install it.",
                        row.name, server.name
                    ),
                    2000,
                ))
                .link(format!("/servers/{}", server.id));
                match notifier.notify(note).await {
                    Ok(_) => sent += 1,
                    Err(error) => tracing::warn!(%error, "cannot notify a server owner"),
                }
            }
        }
        Ok(sent)
    }
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Checks the mods of servers for updates every hour.
pub struct ModUpdateCheck {
    db: Db,
    events: Arc<EventBus>,
}

impl ModUpdateCheck {
    /// The job over the database and event bus of `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            events: deps.events.clone().unwrap_or_default(),
        }
    }
}

impl Job for ModUpdateCheck {
    fn name(&self) -> &'static str {
        "mods.update_check"
    }

    fn description(&self) -> &'static str {
        "Look for newer versions of the mods servers have and tell their owners"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(CHECK_INTERVAL)
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let client = WorkshopClient::shared();
            if let Err(error) = &client {
                tracing::warn!(%error, "the workshop client cannot be built");
            }
            let report = UpdateChecker::new(self.db.clone(), Arc::clone(&self.events))
                .with_progress(&ctx.progress)
                .check(client.ok().as_deref(), &ctx.cancel)
                .await?;
            Ok(JobReport::new(format!(
                "{} mods checked, {} updated, {} failed, {} owners told",
                report.checked, report.updated, report.failed, report.notified
            )))
        })
    }
}
