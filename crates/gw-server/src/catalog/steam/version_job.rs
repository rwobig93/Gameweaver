//! The `steam.version_check` job: read the public build id of every Steam game that has a
//! server, record a new build as the game's version and tell the owners of affected servers.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, SqlGameRepo};
use gw_protocol::browser::{EventPayload, NotificationLevel};

use super::SteamCatalog;
use super::branches::{BranchBuild, SteamBranches};
use super::client::{AppInfo, SteamClient, SteamError};
use crate::auth::{now, timestamp};
use crate::catalog::games::GameUsages;
use crate::catalog::source::{CheckFuture, GameSource, SourceError, VersionInfo, VersionSource};
use crate::events::Topic;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Audience, Job, JobContext, JobFuture, JobReport, Schedule};
use crate::notifications::{NewNotification, Notifier};

/// Time between version checks unless an operator reschedules the job.
const CHECK_INTERVAL: Duration = Duration::from_mins(15);

/// Boxed future of a [`ServerOwners`] lookup.
pub type OwnersFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<String>, DbError>> + Send + 'a>>;

/// Tells who owns the servers of a game, so they hear about new versions.
pub trait ServerOwners: Send + Sync + std::fmt::Debug {
    /// Account ids of the owners of the servers that run `game_id`.
    fn owners_of_game<'a>(&'a self, game_id: &'a str) -> OwnersFuture<'a>;
}

static OWNERS: RwLock<Vec<Arc<dyn ServerOwners>>> = RwLock::new(Vec::new());

/// The registered [`ServerOwners`] sources.
#[derive(Debug, Clone, Copy)]
pub struct ServerOwnerSources;

impl ServerOwnerSources {
    /// Add a source. The servers feature registers one at startup.
    pub fn register(source: Arc<dyn ServerOwners>) {
        OWNERS
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(source);
    }

    /// The registered sources.
    pub fn all() -> Vec<Arc<dyn ServerOwners>> {
        OWNERS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Looks up the build id of a Steam game's server app.
#[derive(Debug, Clone)]
pub struct SteamVersionSource {
    client: Arc<SteamClient>,
}

impl SteamVersionSource {
    /// The strategy over `client`; register it for [`GameSource::Steam`].
    pub fn new(client: Arc<SteamClient>) -> Self {
        Self { client }
    }
}

impl SteamVersionSource {
    /// What Steam says about the game's server app, with the failure kept typed.
    async fn info(&self, game: &GameRow) -> Result<Option<AppInfo>, SteamError> {
        match game.steam_server_app_id {
            Some(app_id) => self.client.app_info(app_id).await,
            None => Ok(None),
        }
    }

    /// The newest build of the default branch.
    fn version(info: &AppInfo) -> Option<VersionInfo> {
        (!info.build_id.is_empty()).then(|| VersionInfo {
            version: info.build_id.clone(),
            build_id: info.build_id.clone(),
            notes: String::new(),
        })
    }
}

impl VersionSource for SteamVersionSource {
    fn check<'a>(&'a self, game: &'a GameRow) -> CheckFuture<'a> {
        Box::pin(async move {
            let info = self.info(game).await;
            let info = info.map_err(|e| SourceError::Check(e.to_string()))?;
            Ok(info.as_ref().and_then(Self::version))
        })
    }
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// The source has no build id for the game.
    NoBuild,
    /// The build is the one already recorded.
    Unchanged,
    /// The first build recorded for the game.
    First(String),
    /// A newer build; the owners of affected servers were told.
    Updated {
        /// The build before.
        from: String,
        /// The build now.
        to: String,
    },
    /// The default branch is at the same build; other branches the servers use have a newer one,
    /// and the owners were told.
    BranchUpdated(Vec<BranchBuild>),
}

impl CheckOutcome {
    /// What is new, when the owners of servers were told of something.
    fn news(&self) -> Option<String> {
        match self {
            Self::NoBuild | Self::Unchanged | Self::First(_) => None,
            Self::Updated { from, to } => Some(format!("build {from} -> {to}")),
            Self::BranchUpdated(news) => {
                let builds: Vec<String> = news
                    .iter()
                    .map(|n| format!("build {} -> {} on branch {}", n.from, n.to, n.branch))
                    .collect();
                Some(builds.join(", "))
            }
        }
    }
}

/// Counts of one version check run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// Games checked.
    pub checked: usize,
    /// Games with a new build.
    pub updated: usize,
    /// Games whose check failed.
    pub failed: usize,
}

impl SteamCatalog {
    /// Check one Steam game and record a new build.
    pub async fn check_game(
        &self,
        game: &GameRow,
        owners: &[Arc<dyn ServerOwners>],
    ) -> anyhow::Result<CheckOutcome> {
        if GameSource::parse(&game.source_kind) != Some(GameSource::Steam) {
            anyhow::bail!("not a Steam game");
        }
        let source = SteamVersionSource::new(Arc::clone(&self.client));
        let Some(info) = source.info(game).await? else {
            return Ok(CheckOutcome::NoBuild);
        };
        let at = timestamp(now());
        let branches = SteamBranches::of(&self.db, game).await?;
        let mut check = branches.check(&info, &at).await?;
        // The first build is what the servers have or are about to get.
        check.news.retain(|news| !news.from.is_empty());
        for news in &check.news {
            let what = format!(
                "Build {} of {} on the Steam branch {} is available for your servers on {:?} hosts.",
                news.to, game.name, news.branch, news.os
            );
            self.notify_owners(game, what, owners).await;
        }
        let public = self
            .check_default(game, &info, at, branches.uses_default(), owners)
            .await?;
        if let Some(branch) = check.refused {
            return Err(SteamError::Branch(branch).into());
        }
        Ok(match public {
            CheckOutcome::NoBuild | CheckOutcome::Unchanged if !check.news.is_empty() => {
                CheckOutcome::BranchUpdated(check.news)
            }
            public => public,
        })
    }

    /// Record the build of the default branch. The owners hear of a new one when servers are
    /// installed from it.
    async fn check_default(
        &self,
        game: &GameRow,
        info: &AppInfo,
        at: String,
        tell: bool,
        owners: &[Arc<dyn ServerOwners>],
    ) -> anyhow::Result<CheckOutcome> {
        let Some(found) = SteamVersionSource::version(info) else {
            return Ok(CheckOutcome::NoBuild);
        };
        if found.version == game.latest_version {
            let (repo, id, stamp) = (SqlGameRepo::new(self.db.clone()), game.id.clone(), at);
            self.db
                .tx(move |tx| Box::pin(async move { repo.mark_checked_in(tx, &id, &stamp).await }))
                .await?;
            return Ok(CheckOutcome::Unchanged);
        }
        let (repo, version) = (
            SqlGameRepo::new(self.db.clone()),
            GameVersionRow {
                id: gw_db::new_id(),
                game_id: game.id.clone(),
                version: found.version.clone(),
                build_id: found.build_id,
                detected_at: at.clone(),
                source: "steam".to_owned(),
                notes: found.notes,
                is_current: true,
            },
        );
        self.db
            .tx(move |tx| Box::pin(async move { repo.record_version_in(tx, &version).await }))
            .await?;
        let payload = EventPayload::GameVersion {
            latest_version: found.version.clone(),
            at,
        };
        if let Err(error) = self.events.publish(&Topic::game(&game.id), payload) {
            tracing::warn!(%error, "cannot publish a game version event");
        }
        if game.latest_version.is_empty() {
            return Ok(CheckOutcome::First(found.version));
        }
        if tell {
            let what = format!(
                "Build {} of {} is available for your servers.",
                found.version, game.name
            );
            self.notify_owners(game, what, owners).await;
        }
        Ok(CheckOutcome::Updated {
            from: game.latest_version.clone(),
            to: found.version,
        })
    }

    async fn notify_owners(&self, game: &GameRow, what: String, sources: &[Arc<dyn ServerOwners>]) {
        let mut owners = BTreeSet::new();
        for source in sources {
            match source.owners_of_game(&game.id).await {
                Ok(ids) => owners.extend(ids),
                Err(error) => tracing::warn!(%error, "cannot look up the owners of a game"),
            }
        }
        let notifier = Notifier::new(self.db.clone(), Arc::clone(&self.events));
        for owner in owners {
            let note = NewNotification::new(
                owner,
                NotificationLevel::Info,
                format!("Update available: {}", game.name),
            )
            .body(what.clone())
            .link("/games");
            if let Err(error) = notifier.notify(note).await {
                tracing::warn!(%error, "cannot notify a server owner");
            }
        }
    }

    /// Check every Steam game whose id is in `with_servers`; games from other sources are
    /// never looked at.
    pub async fn check_versions(
        &self,
        with_servers: &BTreeSet<String>,
        owners: &[Arc<dyn ServerOwners>],
        cancel: &tokio_util::sync::CancellationToken,
    ) -> anyhow::Result<CheckReport> {
        let repo = SqlGameRepo::new(self.db.clone());
        let mut report = CheckReport::default();
        let mut games = self.steam_games(&repo).await?;
        games.retain(|game| with_servers.contains(&game.id));
        if games.is_empty() {
            return Ok(report);
        }
        let progress = &self.progress;
        let this = Self {
            client: Arc::new(self.client.for_run(progress, cancel)),
            ..self.clone()
        };
        progress.stage("checking builds", Some(games.len()));
        for game in games {
            if cancel.is_cancelled() {
                break;
            }
            report.checked += 1;
            match this.check_game(&game, owners).await {
                Ok(outcome) => {
                    if let Some(news) = outcome.news() {
                        report.updated += 1;
                        progress.count("updated", 1);
                        progress.info(&format!("{}: {news}", game.name));
                    }
                }
                Err(error) => {
                    let steam = error.downcast_ref::<SteamError>();
                    if matches!(steam, Some(SteamError::Canceled)) {
                        report.checked -= 1;
                        break;
                    }
                    progress.count("failed", 1);
                    progress.warn(&format!("{}: {error:#}", game.name));
                    if matches!(steam, Some(SteamError::RateLimited)) {
                        return Err(error);
                    }
                    tracing::warn!(game = %game.id, %error, "Steam version check failed");
                    report.failed += 1;
                }
            }
            progress.advance(1);
        }
        Ok(report)
    }
}

/// Checks the build of Steam games that have servers every 15 minutes.
pub struct SteamVersionCheck {
    db: gw_db::Db,
    settings: Option<Arc<crate::settings::Settings>>,
    events: Arc<crate::events::EventBus>,
}

impl SteamVersionCheck {
    /// The job over the database, settings and event bus of `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            events: deps.events.clone().unwrap_or_default(),
        }
    }
}

impl Job for SteamVersionCheck {
    fn name(&self) -> &'static str {
        "steam.version_check"
    }

    fn description(&self) -> &'static str {
        "Check the newest Steam build of games that have servers and tell their owners about updates"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(CHECK_INTERVAL)
    }

    fn audience(&self) -> Audience {
        Audience::GameManagers
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let with_servers = GameUsages::with_servers().await?;
            if with_servers.is_empty() {
                return Ok(JobReport::new("no game has servers"));
            }
            let catalog = SteamCatalog::new(
                self.db.clone(),
                self.settings.clone(),
                Arc::clone(&self.events),
                super::shared_client()?,
            )
            .with_progress(&ctx.progress);
            let report = catalog
                .check_versions(&with_servers, &ServerOwnerSources::all(), &ctx.cancel)
                .await?;
            Ok(JobReport::new(format!(
                "{} games checked, {} updated, {} failed",
                report.checked, report.updated, report.failed
            )))
        })
    }
}
