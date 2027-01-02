//! Adding the games of the catalog that this server does not have: after every sync when
//! `catalog.auto_add` is on, and the job `catalog.add_all` when somebody asks for all of them.
//!
//! Every game is one transaction that looks and adds, so a run may end between two games and the
//! next one carries on, and nothing that happens at the same time leads to a second game or brings
//! back a removed one. Adding contacts nobody, installs nothing and accepts no license.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use gw_db::repo::catalog_dismissed::{DismissedRepo, DismissedRow, SqlDismissedRepo};
use gw_db::repo::games::{GameManager, GameRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::job_runs::{JobRunRepo, SqlJobRunRepo};
use gw_db::{Db, DbError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::collection::{Catalog, CatalogGame};
use super::games::every_game;
use super::images::GameImages;
use super::link::{Addition, LinkTarget, Links};
use super::profiles::{DEFAULT_MAX_FILE_BYTES, ProfileRules};
use super::repo_sync::store::{CatalogStore, Selection};
use super::repo_sync::{JOB_NAME as SYNC_JOB, state::SyncState};
use crate::audit::summary::{label, list};
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{AuthState, now, timestamp};
use crate::error::ApiError;
use crate::jobs::registry::JobDeps;
use crate::jobs::{
    Audience, Job, JobContext, JobFuture, JobReport, JobScheduler, Progress, Schedule,
};
use crate::settings::{SettingDef, Settings, SettingsRegistry};

/// Name of the job that adds every game.
pub const JOB_NAME: &str = "catalog.add_all";
/// Setting that lets a sync of the catalog add the games this server does not have.
pub const AUTO_ADD_SETTING: &str = "catalog.auto_add";

const JOB_TIMEOUT: Duration = Duration::from_mins(30);
/// Pause before the job looks again whether the sync ended.
const WAIT_PAUSE: Duration = Duration::from_secs(1);
/// Most games a text names.
const MAX_NAMED: usize = 10;

/// Register the setting.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            AUTO_ADD_SETTING,
            true,
            "Add every game of the catalog that this server does not have, with each sync; games somebody removed stay away",
        )
        .admin_only(),
    );
}

/// Whether a sync adds the games this server does not have.
pub fn is_automatic(settings: Option<&Settings>) -> bool {
    settings.is_some_and(|s| s.get::<bool>(AUTO_ADD_SETTING).unwrap_or_default())
}

/// The game that stands for an entry.
#[derive(Debug, Clone, Copy)]
pub struct Standing<'a> {
    /// The game.
    pub game: &'a GameRow,
    /// It follows the entry.
    pub follows: bool,
    /// It followed the entry until somebody unlinked it.
    pub followed: bool,
}

/// The games here and the removed ones, looked up by what an entry says.
#[derive(Debug)]
pub struct Presence {
    games: Vec<GameRow>,
    by_entry: HashMap<String, usize>,
    by_former: HashMap<String, usize>,
    by_app: HashMap<i64, usize>,
    by_slug: HashMap<String, usize>,
    dismissed: Vec<DismissedRow>,
}

impl Presence {
    /// Read both.
    pub async fn load(db: &Db) -> Result<Self, DbError> {
        use gw_db::repo::games::GameRepo;
        let repo = SqlGameRepo::new(db.clone());
        let games = every_game(&repo).await?;
        let (mut by_id, mut by_app, mut by_slug) = (HashMap::new(), HashMap::new(), HashMap::new());
        for (at, game) in games.iter().enumerate() {
            by_id.insert(game.id.as_str(), at);
            by_slug.insert(game.slug.clone(), at);
            if let Some(app) = game.steam_server_app_id {
                by_app.entry(app).or_insert(at);
            }
        }
        let of_catalog = |managers: Vec<(String, GameManager)>| {
            (managers.into_iter().rev())
                .filter(|(_, manager)| manager.managed_by == MANAGED_CATALOG)
                .filter_map(|(id, manager)| {
                    Some((manager.catalog_entry_id?, *by_id.get(id.as_str())?))
                })
                .collect()
        };
        Ok(Self {
            by_entry: of_catalog(repo.linked().await?),
            by_former: of_catalog(repo.former().await?),
            by_app,
            by_slug,
            games,
            dismissed: SqlDismissedRepo::new(db.clone()).all().await?,
        })
    }

    /// The game that stands for `entry`: the one that follows it, else the one with its Steam
    /// server app, else the one that followed it until somebody unlinked it, else the one with its
    /// slug.
    pub fn game(&self, entry: &CatalogGame) -> Option<Standing<'_>> {
        let (follows, former) = (
            self.by_entry.get(entry.id()),
            self.by_former.get(entry.id()),
        );
        let app = entry.entry().steam_server_app_id;
        let at = follows
            .or_else(|| app.and_then(|app| self.by_app.get(&app)))
            .or(former)
            .or_else(|| self.by_slug.get(&entry.info().slug))?;
        Some(Standing {
            game: &self.games[*at],
            follows: follows.is_some(),
            followed: former == Some(at),
        })
    }

    /// When somebody removed the game of `target`, if nobody added it again.
    pub fn removed_at(&self, target: &LinkTarget) -> Option<&str> {
        let keys = target.keys();
        let row = self.dismissed.iter().find(|row| row.covers(&keys))?;
        Some(&row.dismissed_at)
    }
}

/// What a run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Added {
    /// Names of the new games.
    pub added: Vec<String>,
    /// Entries whose game is here.
    pub present: usize,
    /// Entries whose game somebody removed.
    pub removed: usize,
    /// Entries that another game keeps away, in words.
    pub clashes: Vec<String>,
    /// Entries that could not be added, in words.
    pub failed: Vec<String>,
    /// The run was canceled before it had looked at every entry.
    pub stopped: bool,
}

impl Added {
    /// The names of the new games, shortened.
    pub fn names(&self) -> String {
        let mut names: Vec<String> = self
            .added
            .iter()
            .take(MAX_NAMED)
            .map(|n| label(n))
            .collect();
        if self.added.len() > MAX_NAMED {
            names.push(format!("{} more", self.added.len() - MAX_NAMED));
        }
        list(&names)
    }
}

impl fmt::Display for Added {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "games added: {}, already here: {}, removed here: {}",
            self.added.len(),
            self.present,
            self.removed
        )?;
        for (what, texts) in [("not added", &self.clashes), ("failed", &self.failed)] {
            if !texts.is_empty() {
                write!(f, ", {what}: {}", texts.len())?;
            }
        }
        for text in self.failed.iter().chain(&self.clashes).take(MAX_NAMED) {
            write!(f, "; {text}")?;
        }
        Ok(())
    }
}

/// Adds the games of a catalog that are not here.
#[derive(Clone)]
pub struct Adder {
    db: Db,
    links: Links,
    auth: Arc<AuthState>,
    job: &'static str,
    progress: Progress,
    cancel: CancellationToken,
}

impl Adder {
    /// Adds to `db` with the limits in `settings` for a run of `job`, in whose name `auth` audits
    /// it. It reports to `progress` and ends between two games once `cancel` fires.
    pub fn new(
        db: &Db,
        settings: Option<&Settings>,
        auth: &Arc<AuthState>,
        job: &'static str,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> Result<Self, ApiError> {
        let rules = settings.map_or_else(
            || Ok(ProfileRules::with_limit(DEFAULT_MAX_FILE_BYTES)),
            ProfileRules::from_settings,
        )?;
        Ok(Self {
            db: db.clone(),
            links: Links::new(db, rules).with_settings(settings),
            auth: Arc::clone(auth),
            job,
            progress: progress.clone(),
            cancel: cancel.clone(),
        })
    }

    /// Add every game of `catalog` that is not here. Games somebody removed stay away, except for
    /// those removed up to the time `removed_before`. An error with one game does not hold the
    /// others back.
    pub async fn run(
        &self,
        catalog: &Catalog,
        removed_before: Option<&str>,
    ) -> anyhow::Result<Added> {
        let mut out = Added::default();
        let here = Presence::load(&self.db).await?;
        self.progress
            .stage("adding games", Some(catalog.list().len()));
        for entry in catalog.list() {
            if self.cancel.is_cancelled() {
                out.stopped = true;
                break;
            }
            let target = entry.link_target();
            if let Some(found) = here.game(entry) {
                let fits = found.follows || found.followed || target.fits(found.game);
                self.keep(&mut out, entry, &found.game.name, fits);
            } else if (here.removed_at(&target))
                .is_some_and(|at| removed_before.is_none_or(|time| at > time))
            {
                out.removed += 1;
            } else {
                self.add(&mut out, entry, &target, removed_before).await;
            }
            self.progress.advance(1);
        }
        if !out.added.is_empty() {
            self.auth.audit(
                AuditEvent::new("catalog.add_games", AuditActor::System { name: self.job })
                    .summary(format!(
                        "added {} games from the catalog: {}",
                        out.added.len(),
                        out.names()
                    ))
                    .changes(json!({ "games": { "after": out.added } })),
            );
        }
        Ok(out)
    }

    async fn add(
        &self,
        out: &mut Added,
        entry: &CatalogGame,
        target: &LinkTarget,
        removed_before: Option<&str>,
    ) {
        let name = label(&entry.info().name);
        match self.links.add_missing(target, removed_before).await {
            Ok(Addition::Added(game)) => {
                self.progress.count("added", 1);
                self.progress.info(&format!("added {name}"));
                out.added.push(game.name);
            }
            Ok(Addition::Here(game)) => {
                let fits = game.follows
                    || game.followed
                    || target.is_of(&game.source_kind, game.steam_server_app_id);
                self.keep(out, entry, &game.name, fits);
            }
            Ok(Addition::Removed(_)) => out.removed += 1,
            // Somebody changed a game at the same time; the next run looks again.
            Err(ApiError::Conflict(reason)) => {
                let text = format!("{name}: {reason}");
                self.progress.warn(&format!("not added: {text}"));
                out.clashes.push(text);
            }
            Err(error) => {
                let reason = match error {
                    ApiError::Internal(error) => format!("{error:#}"),
                    other => other.to_string(),
                };
                tracing::error!(
                    entry = entry.id(),
                    reason,
                    "cannot add a game of the catalog"
                );
                self.progress.count("failed", 1);
                self.progress.error(&format!("cannot add {name}: {reason}"));
                out.failed.push(format!("{name}: {reason}"));
            }
        }
    }

    /// Note that `game` stands for `entry`; when it does not fit, it is another game that only
    /// has the slug.
    fn keep(&self, out: &mut Added, entry: &CatalogGame, game: &str, fits: bool) {
        if fits {
            out.present += 1;
            return;
        }
        let text = format!(
            "{}: another game, {}, has the slug {}",
            label(&entry.info().name),
            label(game),
            entry.info().slug
        );
        self.progress.warn(&format!("not added: {text}"));
        out.clashes.push(text);
    }
}

/// What a run of [`AddAllJob`] is asked for.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct AddAllInput {
    /// Add the games too that somebody removed.
    pub include_removed: bool,
}

/// Adds every game of the catalog in use when somebody asks for it.
pub struct AddAllJob {
    db: Db,
    settings: Option<Arc<Settings>>,
    auth: Arc<AuthState>,
    store: Arc<CatalogStore>,
    images: Option<Arc<GameImages>>,
}

impl AddAllJob {
    /// The job of a server with the parts in `deps`.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            auth: Arc::clone(&deps.auth),
            store: deps
                .catalog
                .clone()
                .unwrap_or_else(|| Arc::new(CatalogStore::new(&deps.config.paths.data_dir))),
            images: deps.images.clone(),
        }
    }

    /// Wait until no sync runs, on this server process or another one: it may bring a newer
    /// catalog.
    async fn wait_for_sync(&self, ctx: &JobContext) -> anyhow::Result<()> {
        let runs = SqlJobRunRepo::new(self.db.clone());
        let mut told = false;
        while runs.leases().await?.iter().any(|l| l.job == SYNC_JOB) {
            if !told {
                ctx.progress.stage("waiting for the catalog sync", None);
                ctx.progress
                    .info("a catalog sync runs; waiting for its end");
                told = true;
            }
            (ctx.cancel)
                .run_until_cancelled(tokio::time::sleep(WAIT_PAUSE))
                .await
                .ok_or_else(|| anyhow::anyhow!("stopped while waiting for the catalog sync"))?;
        }
        Ok(())
    }

    async fn add_all(&self, ctx: &JobContext) -> anyhow::Result<Added> {
        // A run that was not started through the API has no choice and keeps removed games away.
        let input = AddAllInput::deserialize(&ctx.input).unwrap_or_default();
        // What somebody removes from here on stays away.
        let started = timestamp(now());
        if input.include_removed {
            ctx.progress.info("games that were removed are added too");
        }
        self.wait_for_sync(ctx).await?;
        let settings = self.settings.as_deref();
        let catalog = self.store.current(&Selection::of(settings)).await?;
        let runner = Adder::new(
            &self.db,
            settings,
            &self.auth,
            JOB_NAME,
            &ctx.progress,
            &ctx.cancel,
        )?;
        let removed_before = input.include_removed.then_some(started.as_str());
        let added = runner.run(&catalog, removed_before).await?;
        if !added.added.is_empty()
            && let Some(images) = &self.images
        {
            images.request_run();
        }
        Ok(added)
    }
}

impl Job for AddAllJob {
    fn name(&self) -> &'static str {
        JOB_NAME
    }

    fn description(&self) -> &'static str {
        "Add every game of the catalog that this server does not have; runs when somebody asks for it"
    }

    fn schedule(&self) -> Schedule {
        Schedule::OnDemand
    }

    fn timeout(&self) -> Duration {
        JOB_TIMEOUT
    }

    fn audience(&self) -> Audience {
        Audience::GameManagers
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let added = self.add_all(ctx).await?;
            if added.stopped {
                anyhow::bail!("stopped before every game was looked at; {added}");
            }
            if !added.failed.is_empty() {
                anyhow::bail!("{added}");
            }
            Ok(JobReport::new(added.to_string()))
        })
    }
}

/// Start the first sync of a new installation, so its games are there without a wait for the
/// daily time. Does nothing once a sync ran, with the catalog or adding turned off, or on a server
/// that only shows example data.
pub async fn start_first_sync(db: &Db, settings: &Settings, jobs: &JobScheduler) {
    #[cfg(feature = "demo")]
    if crate::demo::presented_release().is_some() {
        return;
    }
    let usable = matches!(
        Selection::of(Some(settings)),
        Selection::Official(_) | Selection::Custom(_)
    );
    if !usable || !is_automatic(Some(settings)) {
        return;
    }
    match SyncState::load(db).await {
        Ok(state) if state.last_run_at.is_none() => jobs.request(SYNC_JOB, None),
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "cannot tell whether the catalog was synced before"),
    }
}
