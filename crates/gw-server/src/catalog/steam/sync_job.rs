//! The `steam.sync` job: add the entries of the list of Steam servers that are missing.
//!
//! The list is the authority: it says which servers exist, what the entries are called and which
//! systems they support. The stages only look up details of new entries, so an app without a store
//! page is added with less to show. An entry is known by its server app id; an existing one is
//! left alone, except that one without any system gets those of the list.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::catalog_dismissed::{DismissedRepo, EntryKeys, SqlDismissedRepo};
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo, SteamDetailsRow};
use gw_db::repo::games::{
    GameQuery, GameRepo, GameRow, GameSort, GameVersionRow, MANAGED_CATALOG, SqlGameRepo,
};
use gw_db::repo::profiles::{KIND_DEFAULT, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_gamedef::{Definition, SCHEMA_VERSION};
use tokio_util::sync::CancellationToken;

use super::SteamCatalog;
use super::client::{AppInfo, SteamClient, SteamError, StoreDetails, StoreLookup, clean_text};
use super::failures::FailureLog;
use super::servers::{KnownServer, ServerList};
use crate::auth::{now, timestamp};
use crate::catalog::collection::CatalogGame;
use crate::catalog::games::{MAX_NAME, Slug, list_json};
use crate::catalog::images::{self, GameImages};
use crate::catalog::link::{LinkTarget, Links};
use crate::catalog::profiles::{DEFAULT_MAX_FILE_BYTES, ProfileRules};
use crate::catalog::repo_sync::store::{CatalogStore, Selection};
use crate::catalog::source::GameSource;
use crate::catalog::systems::Systems;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Audience, Job, JobContext, JobFuture, JobReport, Progress, Schedule};

/// Name of the job.
pub const JOB_NAME: &str = "steam.sync";
/// Time the daily sync may take; the first run fetches details of every candidate.
const SYNC_TIMEOUT: Duration = Duration::from_hours(3);
/// Failed requests in a row after which a run gives up on a source instead of recording a
/// failure for every remaining app.
pub const MAX_FAILED_IN_A_ROW: usize = 5;
/// An entry of the shipped list on its way through the stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The server app and its game.
    pub known: KnownServer,
    /// App info of the server app, once fetched.
    pub info: Option<AppInfo>,
    /// Store details of the game, once fetched.
    pub details: Option<StoreDetails>,
}

/// An app whose details could not be read; the entry waits for a later run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// The app the failure is recorded for.
    pub app_id: i64,
    /// Its name.
    pub name: String,
}

/// Everything a stage may look at.
pub struct StageContext<'a> {
    /// The Steam client.
    pub client: &'a SteamClient,
    /// Fires when the run is stopped.
    pub cancel: &'a CancellationToken,
    /// Where the stage counts what it looked up.
    pub progress: &'a Progress,
}

/// What a stage hands on.
#[derive(Debug, Default)]
pub struct StageOutput {
    /// Candidates that go to the next stage.
    pub kept: Vec<Candidate>,
    /// Apps the stage could not read.
    pub rejected: Vec<Rejection>,
    /// Something the operator should know although the run goes on.
    pub note: Option<String>,
    /// Why the stage could not finish. The run still adds what was kept and records what was
    /// turned down, so it makes progress and apps that always fail are excluded in time, and
    /// then fails with this error.
    pub stopped: Option<anyhow::Error>,
}

/// Boxed future of a [`SyncStage`].
pub type StageFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<StageOutput>> + Send + 'a>>;

/// One step of the sync's lookups; it receives what the stage before kept.
pub trait SyncStage: Send + Sync {
    /// Short name for reports.
    fn name(&self) -> &'static str;
    /// Run the stage.
    fn run<'a>(&'a self, cx: &'a StageContext<'a>, candidates: Vec<Candidate>) -> StageFuture<'a>;
}

/// The stages the sync runs unless a feature replaces them.
pub fn default_stages() -> Vec<Arc<dyn SyncStage>> {
    vec![Arc::new(ServerInfoStage), Arc::new(StoreDetailsStage)]
}

/// Decides when failed requests to one source end the run rather than only skip an app.
struct SourceHealth {
    source: &'static str,
    failed_in_a_row: usize,
}

impl SourceHealth {
    fn new(source: &'static str) -> Self {
        Self {
            source,
            failed_in_a_row: 0,
        }
    }

    fn answered(&mut self) {
        self.failed_in_a_row = 0;
    }

    /// Note the failed request for `app_id`; an error in return means the source is not usable
    /// now.
    fn failed(&mut self, app_id: i64, error: &SteamError) -> Option<anyhow::Error> {
        tracing::warn!(app_id, %error, source = self.source, "a Steam lookup failed");
        self.failed_in_a_row += 1;
        let unusable =
            matches!(error, SteamError::RateLimited) || self.failed_in_a_row >= MAX_FAILED_IN_A_ROW;
        unusable.then(|| {
            anyhow::anyhow!(
                "cannot read from {}: {error}. Check that this server can reach it, or run the sync again later",
                self.source
            )
        })
    }
}

/// Reads the public build of the server app from the app info mirror. The version check reads it
/// again for every game with servers, so a mirror that does not answer holds nothing up.
#[derive(Debug, Clone, Copy)]
pub struct ServerInfoStage;

impl SyncStage for ServerInfoStage {
    fn name(&self) -> &'static str {
        "server info"
    }

    fn run<'a>(&'a self, cx: &'a StageContext<'a>, candidates: Vec<Candidate>) -> StageFuture<'a> {
        Box::pin(async move {
            let mut out = StageOutput::default();
            let mut health = SourceHealth::new("api.steamcmd.net");
            cx.progress.stage(self.name(), Some(candidates.len()));
            for mut candidate in candidates {
                if cx.cancel.is_cancelled() {
                    anyhow::bail!("the sync was stopped");
                }
                if out.note.is_none() {
                    let app_id = candidate.known.server_app_id;
                    match cx.client.app_info(app_id).await {
                        Ok(info) => {
                            health.answered();
                            candidate.info = info;
                        }
                        Err(SteamError::Canceled) => anyhow::bail!("the sync was stopped"),
                        Err(error) => {
                            cx.progress
                                .warn(&format!("{}: {error}", candidate.known.title()));
                            out.note = health.failed(app_id, &error).map(|error| {
                                format!(
                                    "the newest version of some games is unknown for now: {error}"
                                )
                            });
                        }
                    }
                }
                out.kept.push(candidate);
                cx.progress.advance(1);
            }
            Ok(out)
        })
    }
}

/// Reads the description, genres and makers of the game from its store page. Servers of one game
/// share the answer.
#[derive(Debug, Clone, Copy)]
pub struct StoreDetailsStage;

impl SyncStage for StoreDetailsStage {
    fn name(&self) -> &'static str {
        "store details"
    }

    fn run<'a>(&'a self, cx: &'a StageContext<'a>, candidates: Vec<Candidate>) -> StageFuture<'a> {
        Box::pin(async move {
            let mut out = StageOutput::default();
            let mut health = SourceHealth::new("store.steampowered.com");
            cx.progress.stage(self.name(), Some(candidates.len()));
            // `None` for a game whose lookup failed.
            let mut asked: HashMap<i64, Option<Option<StoreDetails>>> = HashMap::new();
            for mut candidate in candidates {
                if cx.cancel.is_cancelled() {
                    anyhow::bail!("the sync was stopped");
                }
                let app_id = candidate.known.game_app_id;
                if let Entry::Vacant(slot) = asked.entry(app_id) {
                    match cx.client.store_details(app_id).await {
                        Ok(answer) => {
                            health.answered();
                            slot.insert(Some(match answer {
                                StoreLookup::Found(details) => Some(*details),
                                StoreLookup::Missing => None,
                            }));
                        }
                        Err(SteamError::Canceled) => anyhow::bail!("the sync was stopped"),
                        Err(error) => {
                            cx.progress
                                .warn(&format!("{}: {error}", candidate.known.game_name));
                            cx.progress.count("errors", 1);
                            slot.insert(None);
                            out.rejected.push(Rejection {
                                app_id,
                                name: candidate.known.game_name.clone(),
                            });
                            out.stopped = health.failed(app_id, &error);
                            if out.stopped.is_some() {
                                break;
                            }
                        }
                    }
                }
                if let Some(Some(details)) = asked.get(&app_id) {
                    candidate.details.clone_from(details);
                    out.kept.push(candidate);
                }
                cx.progress.advance(1);
            }
            Ok(out)
        })
    }
}

/// Counts of one sync run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Entries of the shipped list.
    pub listed: usize,
    /// Entries whose server app is in the catalog already.
    pub existing: usize,
    /// Existing games without any system that got those of the list.
    pub completed: usize,
    /// Existing games whose systems are not those of the list; they stay as they are.
    pub differing: usize,
    /// Entries the configured name patterns leave out.
    pub filtered: usize,
    /// Entries skipped because one of their apps failed earlier.
    pub skipped: usize,
    /// Entries whose game somebody removed here.
    pub removed: usize,
    /// Games added to the catalog.
    pub imported: usize,
    /// Apps that could not be read or added.
    pub errors: usize,
    /// What the operator should know although the run went through.
    pub notes: Vec<String>,
}

impl fmt::Display for SyncReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} added; {} servers on the list, {} already in the catalog, {} left out by name, {} skipped after earlier failures, {} errors",
            self.imported, self.listed, self.existing, self.filtered, self.skipped, self.errors,
        )?;
        if self.completed > 0 {
            write!(f, "; {} got their operating systems", self.completed)?;
        }
        if self.differing > 0 {
            write!(
                f,
                "; {} name other operating systems than the list and stay as they are",
                self.differing
            )?;
        }
        if self.removed > 0 {
            write!(f, "; {} removed here stay away", self.removed)?;
        }
        for note in &self.notes {
            write!(f, "; {note}")?;
        }
        Ok(())
    }
}

/// How an attempt to add a game ended.
enum Import {
    Added,
    /// A game for it is here by now.
    Here,
    /// Somebody removed it.
    Removed,
}

/// What names the dedicated server `app` among the games and the removed ones, with the entry the
/// catalog has for it.
fn keys_of(app: i64, entry: Option<&CatalogGame>) -> EntryKeys {
    EntryKeys {
        steam_server_app_id: Some(app),
        ..entry.map_or_else(EntryKeys::default, |entry| entry.link_target().keys())
    }
}

impl SteamCatalog {
    /// Run the sync once, whether or not the operator enabled the daily run. The job scheduler
    /// keeps two runs from overlapping.
    pub async fn sync(&self, cancel: &CancellationToken) -> anyhow::Result<SyncReport> {
        let started = jiff::Timestamp::now();
        let log = FailureLog::new(self.db.clone());
        let skip = log.skipped(started).await?;
        let matcher = self.matcher();
        let catalog = self.games_catalog().await;
        let of_catalog = catalog.as_ref().and_then(|c| c.servers());
        let list = match self.servers.as_ref().or(of_catalog) {
            Some(list) => list.clone(),
            None => ServerList::shipped()?,
        };
        let repo = SqlGameRepo::new(self.db.clone());
        let known = self.steam_games(&repo).await?;
        let mut by_server: HashMap<i64, Vec<&GameRow>> = HashMap::new();
        for game in &known {
            if let Some(id) = game.steam_server_app_id {
                by_server.entry(id).or_default().push(game);
            }
        }
        let mut report = SyncReport {
            listed: list.entries().len(),
            ..SyncReport::default()
        };
        let dismissed = SqlDismissedRepo::new(self.db.clone()).all().await?;
        let keys_of = |app: i64| keys_of(app, catalog.as_ref().and_then(|c| c.by_server_app(app)));
        let is_removed = |app: i64| {
            let keys = keys_of(app);
            dismissed.iter().any(|row| row.covers(&keys))
        };
        let mut candidates = Vec::new();
        for entry in list.entries() {
            if let Some(games) = by_server.get(&entry.server_app_id) {
                report.existing += 1;
                for game in games {
                    if !Systems::of(game).any() {
                        self.complete(&repo, game, entry.systems).await?;
                        report.completed += 1;
                    } else if Systems::of(game) != entry.systems {
                        tracing::info!(game = %game.slug, "the game names other systems than the list of Steam servers");
                        report.differing += 1;
                    }
                }
            } else if !matcher.accepts(entry) {
                report.filtered += 1;
            } else if is_removed(entry.server_app_id) {
                report.removed += 1;
            } else if skip.contains(&entry.server_app_id) || skip.contains(&entry.game_app_id) {
                report.skipped += 1;
            } else {
                candidates.push(Candidate {
                    known: entry.clone(),
                    info: None,
                    details: None,
                });
            }
        }
        self.progress.info(&format!(
            "{} servers on the list, {} already in the catalog, {} to look up",
            report.listed,
            report.existing,
            candidates.len()
        ));
        let client = self.client.for_run(&self.progress, cancel);
        let cx = StageContext {
            client: &client,
            cancel,
            progress: &self.progress,
        };
        let mut stopped = None;
        for stage in &self.stages {
            let out = stage.run(&cx, candidates).await?;
            for rejection in &out.rejected {
                report.errors += 1;
                log.record(rejection.app_id, &rejection.name, started)
                    .await?;
            }
            report.notes.extend(out.note);
            stopped = stopped.or(out.stopped);
            candidates = out.kept;
        }
        // With the catalog off only an admin links a game.
        let off = Selection::of(self.settings.as_deref()) == Selection::Off;
        self.progress.stage("adding games", Some(candidates.len()));
        for candidate in candidates {
            if cancel.is_cancelled() {
                stopped = stopped.or_else(|| Some(anyhow::anyhow!("the sync was stopped")));
                break;
            }
            let title = candidate.known.title();
            let entry = catalog
                .as_ref()
                .filter(|_| !off)
                .and_then(|c| c.by_server_app(candidate.known.server_app_id))
                .map(CatalogGame::link_target);
            let keys = keys_of(candidate.known.server_app_id);
            match Box::pin(self.import(&repo, &candidate, entry, keys)).await {
                Ok(Import::Here) => report.existing += 1,
                Ok(Import::Removed) => report.removed += 1,
                Ok(Import::Added) => {
                    report.imported += 1;
                    self.progress.count("added", 1);
                    self.progress.info(&format!(
                        "added {title} ({})",
                        candidate.known.server_app_id
                    ));
                    for id in [candidate.known.game_app_id, candidate.known.server_app_id] {
                        log.forget(id).await?;
                    }
                }
                Err(error) => {
                    tracing::warn!(app_id = candidate.known.server_app_id, %error, "cannot add a Steam game");
                    self.progress.error(&format!("cannot add {title}: {error}"));
                    self.progress.count("errors", 1);
                    report.errors += 1;
                }
            }
            self.progress.advance(1);
        }
        match stopped {
            Some(error) => Err(anyhow::anyhow!(
                "{error}. Games added before that: {}",
                report.imported
            )),
            None => Ok(report),
        }
    }

    pub(crate) async fn steam_games(
        &self,
        repo: &SqlGameRepo,
    ) -> Result<Vec<GameRow>, anyhow::Error> {
        let (rows, _) = repo
            .list(&GameQuery {
                q: None,
                source_kind: Some(GameSource::Steam.as_str().to_owned()),
                windows: false,
                linux: false,
                ids: None,
                sort: GameSort::CreatedAt,
                descending: false,
                offset: 0,
                limit: 100_000,
            })
            .await?;
        Ok(rows)
    }

    /// Give an entry that supports no system those of the list.
    async fn complete(
        &self,
        repo: &SqlGameRepo,
        game: &GameRow,
        systems: Systems,
    ) -> Result<(), DbError> {
        let (repo, id) = (repo.clone(), game.id.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    // As it is now: others write it too.
                    repo.manager_in(tx, &id).await?;
                    let mut row = repo.get_in(tx, &id).await?;
                    if Systems::of(&row).any() {
                        return Ok(());
                    }
                    row.supports_windows = systems.windows;
                    row.supports_linux = systems.linux;
                    row.updated_at = timestamp(now());
                    repo.update_in(tx, &row).await
                })
            })
            .await
    }

    /// Add the game of `candidate`; a slug clash is resolved with the server app id. It follows
    /// `entry` when there is one, else it gets an empty default profile. Nothing is written when a
    /// game with one of `keys` is here by now or was removed.
    async fn import(
        &self,
        repo: &SqlGameRepo,
        candidate: &Candidate,
        entry: Option<LinkTarget>,
        keys: EntryKeys,
    ) -> Result<Import, DbError> {
        let at = timestamp(now());
        let known = &candidate.known;
        let has_page = candidate.details.is_some();
        let details = candidate.details.clone().unwrap_or_default();
        let info = candidate.info.clone().unwrap_or_default();
        let name = clean_text(known.title(), MAX_NAME, false);
        let base_slug = Slug::from_name(&name).unwrap_or_else(|| "steam".to_owned());
        let list = |what: &str, items: &[String]| {
            list_json(what, items).unwrap_or_else(|_| "[]".to_owned())
        };
        let mut row = GameRow {
            id: gw_db::new_id(),
            name,
            slug: base_slug.clone(),
            description: details.description.clone(),
            source_kind: GameSource::Steam.as_str().to_owned(),
            steam_app_id: Some(known.game_app_id),
            steam_server_app_id: Some(known.server_app_id),
            supports_windows: known.systems.windows,
            supports_linux: known.systems.linux,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            // Links are for an admin's own images; the Steam ones are the default.
            cover_image_url: String::new(),
            header_image_url: String::new(),
            store_url: if has_page {
                format!("https://store.steampowered.com/app/{}", known.game_app_id)
            } else {
                String::new()
            },
            created_at: at.clone(),
            updated_at: at.clone(),
            developers: list("developers", &details.developers),
            publishers: list("publishers", &details.publishers),
            genres: list("genres", &details.genres),
        };
        let version = (!info.build_id.is_empty()).then(|| GameVersionRow {
            id: gw_db::new_id(),
            game_id: row.id.clone(),
            version: info.build_id.clone(),
            build_id: info.build_id.clone(),
            detected_at: at.clone(),
            source: "steam".to_owned(),
            notes: String::new(),
            is_current: true,
        });
        let profile = default_profile(&row.id, &row.created_at);
        let rules = self
            .settings
            .as_deref()
            .and_then(|s| ProfileRules::from_settings(s).ok())
            .unwrap_or_else(|| ProfileRules::with_limit(DEFAULT_MAX_FILE_BYTES));
        let links = Links::new(&self.db, rules).with_settings(self.settings.as_deref());
        // So a text of Steam is never taken for one that somebody wrote.
        let steam = has_page.then(|| SteamDetailsRow {
            game_id: row.id.clone(),
            steam_app_id: known.game_app_id,
            description: row.description.clone(),
            developers: row.developers.clone(),
            publishers: row.publishers.clone(),
            genres: row.genres.clone(),
            fetched_at: Some(at.clone()),
            failures: 0,
            next_attempt_at: images::later(jiff::Timestamp::now(), images::REFRESH_AFTER),
        });
        for attempt in 0..2 {
            let (
                repo,
                game,
                version,
                steam,
                details,
                profile,
                links,
                entry,
                profiles,
                dismissed,
                keys,
            ) = (
                repo.clone(),
                row.clone(),
                version.clone(),
                steam.clone(),
                SqlSteamDetailsRepo::new(self.db.clone()),
                profile.clone(),
                links.clone(),
                entry.clone(),
                SqlProfileRepo::new(self.db.clone()),
                SqlDismissedRepo::new(self.db.clone()),
                keys.clone(),
            );
            let result = self
                .db
                .tx(move |tx| {
                    Box::pin(async move {
                        dismissed.lock_in(tx).await?;
                        // Another game may have the slug; this one gets a numbered one then.
                        let here = EntryKeys {
                            slug: None,
                            ..keys.clone()
                        };
                        let here = dismissed.existing_in(tx, MANAGED_CATALOG, &here).await?;
                        if here.is_some() {
                            return Ok(Import::Here);
                        }
                        if dismissed.find_in(tx, &keys).await?.is_some() {
                            return Ok(Import::Removed);
                        }
                        repo.create_in(tx, &game).await?;
                        if let Some(version) = &version {
                            repo.record_version_in(tx, version).await?;
                        }
                        if let Some(steam) = &steam {
                            details.put_in(tx, steam).await?;
                        }
                        if let Some(entry) = &entry {
                            match links.link_in(tx, &game, entry).await? {
                                Ok(_) => return Ok(Import::Added),
                                Err(error) => {
                                    tracing::warn!(game = %game.slug, %error, "the game does not follow its catalog entry");
                                }
                            }
                        }
                        // Creating the default profile also sets the game's default_profile_id.
                        profiles.create_in(tx, &profile).await?;
                        Ok(Import::Added)
                    })
                })
                .await;
            match result {
                Err(DbError::Conflict) if attempt == 0 => {
                    row.slug = Slug::numbered(&base_slug, known.server_app_id);
                }
                other => return other,
            }
        }
        Err(DbError::Conflict)
    }
}

/// Adds the dedicated servers on Steam that this release knows once a day, when the operator
/// turned `steam.sync_enabled` on.
pub struct SteamSync {
    db: gw_db::Db,
    settings: Option<Arc<crate::settings::Settings>>,
    events: Arc<crate::events::EventBus>,
    images: Option<Arc<GameImages>>,
    store: Option<Arc<CatalogStore>>,
    schedule: Schedule,
    client: Option<Arc<SteamClient>>,
}

impl SteamSync {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            events: deps.events.clone().unwrap_or_default(),
            images: deps.images.clone(),
            store: deps.catalog.clone(),
            schedule: deps.daily.clone(),
            client: None,
        }
    }

    /// The same job talking to Steam through `client` instead of the shared one.
    #[must_use]
    pub fn with_client(mut self, client: Arc<SteamClient>) -> Self {
        self.client = Some(client);
        self
    }
}

impl Job for SteamSync {
    fn name(&self) -> &'static str {
        JOB_NAME
    }

    fn description(&self) -> &'static str {
        "Add the dedicated servers on Steam that this release knows to the catalog; runs only when steam.sync_enabled is on"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn timeout(&self) -> Duration {
        SYNC_TIMEOUT
    }

    fn audience(&self) -> Audience {
        Audience::GameManagers
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let catalog = SteamCatalog::new(
                self.db.clone(),
                self.settings.clone(),
                Arc::clone(&self.events),
                match &self.client {
                    Some(client) => Arc::clone(client),
                    None => super::shared_client()?,
                },
            )
            .with_catalog(self.store.clone())
            .with_progress(&ctx.progress);
            if !catalog.sync_enabled() {
                return Ok(JobReport::new("steam.sync_enabled is off"));
            }
            let report = catalog.sync(&ctx.cancel).await?;
            if let Some(images) = self.images.as_ref().filter(|_| report.imported > 0) {
                images.request_run();
            }
            Ok(JobReport::new(report.to_string()))
        })
    }
}

/// The empty `default` profile a new game starts with; an admin fills in the definition.
fn default_profile(game_id: &str, at: &str) -> ProfileRow {
    ProfileRow {
        id: gw_db::new_id(),
        game_id: game_id.to_owned(),
        kind: KIND_DEFAULT.to_owned(),
        name: "Default".to_owned(),
        owner_id: None,
        allow_auto_delete: false,
        origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
        review_required: false,
        definition_json: serde_json::to_string(&Definition::empty())
            .unwrap_or_else(|_| format!(r#"{{"schema_version":{SCHEMA_VERSION}}}"#)),
        schema_version: i64::from(SCHEMA_VERSION),
        version: 1,
        created_at: at.to_owned(),
        updated_at: at.to_owned(),
    }
}
