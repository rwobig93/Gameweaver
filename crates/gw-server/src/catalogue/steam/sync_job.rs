//! The `steam.sync` job: list the Steam apps, run the filter stages and import the games
//! that have a dedicated server.
//!
//! The stages run in order. The first one builds the candidate pairs, the later ones narrow
//! them down and fill in what the import needs; each stage may turn pairs down, which the
//! failure table records so later runs skip those apps before any detail fetch.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use gw_db::DbError;
use gw_db::repo::games::{GameQuery, GameRepo, GameRow, GameSort, GameVersionRow, SqlGameRepo};
use gw_db::repo::profiles::{KIND_DEFAULT, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_gamedef::{Definition, SCHEMA_VERSION};
use tokio_util::sync::CancellationToken;

use super::SteamCatalogue;
use super::client::{SteamApp, SteamClient, SteamError, StoreListScope, StoreLookup, clean_text};
use super::failures::{FailureLog, FailureReason};
use super::matcher::{Matcher, Pairing, Rejection};
use super::settings::{FilterMode, SteamFilters};
use crate::auth::{now, timestamp};
use crate::catalogue::IMAGE_HOSTS_SETTING;
use crate::catalogue::games::{ImagePolicy, MAX_NAME, MAX_SLUG, Slug, list_json};
use crate::catalogue::source::GameSource;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};

/// Time the daily sync may take; the first run fetches details of every candidate.
const SYNC_TIMEOUT: Duration = Duration::from_hours(3);

/// Everything a stage may look at.
pub struct StageContext<'a> {
    /// The Steam client.
    pub client: &'a SteamClient,
    /// Every app Steam lists.
    pub apps: &'a [SteamApp],
    /// Apps the failure table excludes right now.
    pub skip: &'a HashSet<i64>,
    /// Server app ids already in the catalogue; stages leave those pairs alone.
    pub imported: &'a HashSet<i64>,
    /// Pairs server apps with base games by name.
    pub matcher: &'a Matcher,
    /// How hard server apps are checked.
    pub mode: FilterMode,
    /// Ids of the apps Steam's games-only list holds; `None` without a Web API key, when the
    /// store type of every candidate decides instead.
    pub games: Option<&'a HashSet<i64>>,
    /// Fires when the run is stopped.
    pub cancel: &'a CancellationToken,
}

impl StageContext<'_> {
    /// The app `id` when it may be a base game: listed, not excluded, not itself a server app
    /// and, with a games list, part of it.
    pub fn base_game(&self, id: i64) -> Option<&SteamApp> {
        self.apps.iter().find(|app| {
            app.app_id == id
                && !self.skip.contains(&id)
                && self.games.is_none_or(|games| games.contains(&id))
                && !self.matcher.is_server(&app.name)
                && !self.matcher.is_excluded(&app.name)
        })
    }
}

/// What a stage hands on.
#[derive(Debug, Default)]
pub struct StageOutput {
    /// Pairs that go to the next stage.
    pub kept: Vec<Pairing>,
    /// Apps the stage turned down.
    pub rejected: Vec<Rejection>,
}

/// Boxed future of a [`SyncStage`].
pub type StageFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<StageOutput>> + Send + 'a>>;

/// One step of the sync's filter pipeline. The first stage ignores `pairs` and builds them;
/// later stages receive what the stage before kept.
pub trait SyncStage: Send + Sync {
    /// Short name for reports.
    fn name(&self) -> &'static str;
    /// Run the stage.
    fn run<'a>(&'a self, cx: &'a StageContext<'a>, pairs: Vec<Pairing>) -> StageFuture<'a>;
}

/// The stages the sync runs unless a feature replaces them.
pub fn default_stages() -> Vec<Arc<dyn SyncStage>> {
    vec![
        Arc::new(NameMatchStage),
        Arc::new(ServerInfoStage),
        Arc::new(StoreTypeStage),
    ]
}

/// Whether a failed request ends the run rather than only the app: the same failure would
/// hit every later request.
fn aborts(error: &SteamError) -> bool {
    matches!(error, SteamError::RateLimited | SteamError::Net(_))
}

/// Pairs server apps with their base game by name; apps already imported pass through.
#[derive(Debug, Clone, Copy)]
pub struct NameMatchStage;

impl SyncStage for NameMatchStage {
    fn name(&self) -> &'static str {
        "name match"
    }

    fn run<'a>(&'a self, cx: &'a StageContext<'a>, _pairs: Vec<Pairing>) -> StageFuture<'a> {
        Box::pin(async move {
            let found = cx.matcher.pair(cx.apps, cx.skip, cx.games);
            Ok(StageOutput {
                kept: found.pairs,
                rejected: found.rejected,
            })
        })
    }
}

/// Keeps the pairs whose base game the store lists as a game, and keeps its details.
#[derive(Debug, Clone, Copy)]
pub struct StoreTypeStage;

impl SyncStage for StoreTypeStage {
    fn name(&self) -> &'static str {
        "store type"
    }

    fn run<'a>(&'a self, cx: &'a StageContext<'a>, pairs: Vec<Pairing>) -> StageFuture<'a> {
        Box::pin(async move {
            let mut out = StageOutput::default();
            for mut pair in pairs {
                if cx.cancel.is_cancelled() {
                    anyhow::bail!("the sync was stopped");
                }
                if cx.imported.contains(&pair.server.app_id) {
                    out.kept.push(pair);
                    continue;
                }
                let reject = |reason| Rejection {
                    app_id: pair.game.app_id,
                    name: pair.game.name.clone(),
                    reason,
                };
                match cx.client.store_details(pair.game.app_id).await {
                    Ok(StoreLookup::Found(details)) if details.kind == "game" => {
                        pair.details = Some(*details);
                        out.kept.push(pair);
                    }
                    Ok(StoreLookup::Found(_)) => out.rejected.push(reject(FailureReason::NotGame)),
                    Ok(StoreLookup::Missing) => out.rejected.push(reject(FailureReason::Error)),
                    Err(error) if aborts(&error) => return Err(error.into()),
                    Err(error) => {
                        tracing::warn!(app_id = pair.game.app_id, %error, "store details failed");
                        out.rejected.push(reject(FailureReason::Error));
                    }
                }
            }
            Ok(out)
        })
    }
}

/// Reads the server app's platforms and build from the app info mirror, turns down apps that
/// are no tool app in strict mode, and lets an explicit base game reference in the app info
/// win over the name match.
#[derive(Debug, Clone, Copy)]
pub struct ServerInfoStage;

impl SyncStage for ServerInfoStage {
    fn name(&self) -> &'static str {
        "server info"
    }

    fn run<'a>(&'a self, cx: &'a StageContext<'a>, pairs: Vec<Pairing>) -> StageFuture<'a> {
        Box::pin(async move {
            let mut out = StageOutput::default();
            for mut pair in pairs {
                if cx.cancel.is_cancelled() {
                    anyhow::bail!("the sync was stopped");
                }
                if cx.imported.contains(&pair.server.app_id) {
                    out.kept.push(pair);
                    continue;
                }
                let reject = |reason| Rejection {
                    app_id: pair.server.app_id,
                    name: pair.server.name.clone(),
                    reason,
                };
                match cx.client.app_info(pair.server.app_id).await {
                    Ok(Some(info)) => {
                        if cx.mode == FilterMode::Strict && !info.kind.eq_ignore_ascii_case("tool")
                        {
                            out.rejected.push(reject(FailureReason::NoServer));
                            continue;
                        }
                        if let Some(game) = info.parent.and_then(|id| cx.base_game(id))
                            && game.app_id != pair.game.app_id
                        {
                            pair.game = game.clone();
                            pair.details = None;
                        }
                        pair.info = Some(info);
                        out.kept.push(pair);
                    }
                    Ok(None) => out.rejected.push(reject(FailureReason::Error)),
                    Err(error) if aborts(&error) => return Err(error.into()),
                    Err(error) => {
                        tracing::warn!(app_id = pair.server.app_id, %error, "app info failed");
                        out.rejected.push(reject(FailureReason::Error));
                    }
                }
            }
            Ok(out)
        })
    }
}

/// Counts of one sync run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Apps Steam lists.
    pub listed: usize,
    /// Games the games-only store list holds; zero without a Web API key.
    pub games_listed: usize,
    /// Apps skipped because the failure table excludes them.
    pub skipped: usize,
    /// Server apps found by name.
    pub servers: usize,
    /// Games added to the catalogue.
    pub imported: usize,
    /// Pairs already in the catalogue.
    pub existing: usize,
    /// Apps turned down as non-games.
    pub not_game: usize,
    /// Server apps that are no dedicated server.
    pub no_server: usize,
    /// Server apps without a base game.
    pub no_match: usize,
    /// Server apps with several candidate games.
    pub ambiguous: usize,
    /// Apps that could not be read.
    pub errors: usize,
    /// What each stage kept and turned down.
    pub stages: Vec<StageCount>,
}

/// What one stage of a run kept and turned down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageCount {
    /// Stage name.
    pub name: &'static str,
    /// Pairs handed on.
    pub kept: usize,
    /// Apps turned down.
    pub rejected: usize,
}

impl fmt::Display for SyncReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} apps listed ({} games), {} excluded, {} server apps, {} imported, {} already imported, {} not games, {} no server, {} unmatched, {} ambiguous, {} errors",
            self.listed,
            self.games_listed,
            self.skipped,
            self.servers,
            self.imported,
            self.existing,
            self.not_game,
            self.no_server,
            self.no_match,
            self.ambiguous,
            self.errors,
        )?;
        for stage in &self.stages {
            write!(
                f,
                "; {}: {} kept, {} turned down",
                stage.name, stage.kept, stage.rejected
            )?;
        }
        Ok(())
    }
}

/// Why a sync could not run.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// A sync is running already.
    #[error("a Steam sync is already running")]
    AlreadyRunning,
    /// The run failed.
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

/// Held by the running sync, so a manual trigger and the job never overlap.
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl SteamCatalogue {
    /// Whether a sync is running right now.
    pub fn sync_running() -> bool {
        RUNNING.try_lock().is_err()
    }

    /// Run the sync once, whether or not the operator enabled the daily run.
    pub async fn sync(&self, cancel: &CancellationToken) -> Result<SyncReport, SyncError> {
        let _guard = RUNNING.try_lock().map_err(|_| SyncError::AlreadyRunning)?;
        let started = jiff::Timestamp::now();
        let log = FailureLog::new(self.db.clone());
        let skip = log.skipped(started).await.map_err(anyhow::Error::from)?;
        let filters = self.filters();
        let apps = self
            .client
            .full_app_list(filters.api_key.as_ref())
            .await
            .map_err(anyhow::Error::from)?;
        let games = self.games_list(&filters).await?;
        let repo = SqlGameRepo::new(self.db.clone());
        let known = self.steam_games(&repo).await?;
        let imported: HashSet<i64> = known.iter().filter_map(|g| g.steam_server_app_id).collect();
        let matcher = Matcher::new(filters.rules.clone());
        let mut report = SyncReport {
            listed: apps.len(),
            games_listed: games.as_ref().map_or(0, HashSet::len),
            skipped: apps.iter().filter(|a| skip.contains(&a.app_id)).count(),
            ..SyncReport::default()
        };
        let cx = StageContext {
            client: &self.client,
            apps: &apps,
            skip: &skip,
            imported: &imported,
            matcher: &matcher,
            mode: filters.mode,
            games: games.as_ref(),
            cancel,
        };
        let mut pairs = Vec::new();
        for (position, stage) in self.stages.iter().enumerate() {
            let out = stage.run(&cx, pairs).await?;
            if position == 0 {
                report.servers = out.kept.len()
                    + out
                        .rejected
                        .iter()
                        .filter(|r| matcher.is_server(&r.name))
                        .count();
            }
            report.stages.push(StageCount {
                name: stage.name(),
                kept: out.kept.len(),
                rejected: out.rejected.len(),
            });
            for rejection in &out.rejected {
                match rejection.reason {
                    FailureReason::NotGame => report.not_game += 1,
                    FailureReason::NoServer => report.no_server += 1,
                    FailureReason::NoMatch => report.no_match += 1,
                    FailureReason::Ambiguous => report.ambiguous += 1,
                    FailureReason::Error => report.errors += 1,
                }
                log.record(rejection.app_id, &rejection.name, rejection.reason, started)
                    .await
                    .map_err(anyhow::Error::from)?;
            }
            pairs = out.kept;
        }
        let policy = self.image_policy();
        let mut seen = BTreeSet::new();
        for pair in pairs {
            if imported.contains(&pair.server.app_id) {
                report.existing += 1;
                continue;
            }
            if !seen.insert(pair.game.app_id)
                || known
                    .iter()
                    .any(|g| g.steam_app_id == Some(pair.game.app_id))
            {
                continue;
            }
            match self.import(&repo, &policy, &pair).await {
                Ok(()) => {
                    report.imported += 1;
                    for id in [pair.game.app_id, pair.server.app_id] {
                        log.forget(id).await.map_err(anyhow::Error::from)?;
                    }
                }
                Err(error) => {
                    tracing::warn!(app_id = pair.game.app_id, %error, "cannot import a Steam game");
                    report.errors += 1;
                }
            }
        }
        Ok(report)
    }

    /// The ids of Steam's games-only list. `None` without a Web API key, or when the list
    /// cannot be read, which leaves the store type of each candidate to decide.
    async fn games_list(&self, filters: &SteamFilters) -> anyhow::Result<Option<HashSet<i64>>> {
        let Some(key) = &filters.api_key else {
            return Ok(None);
        };
        match self.client.store_app_list(key, StoreListScope::Games).await {
            Ok(games) => Ok(Some(games.into_iter().map(|g| g.app_id).collect())),
            Err(error) if aborts(&error) => Err(error.into()),
            Err(error) => {
                tracing::warn!(%error, "the Steam games list is not available; testing every candidate instead");
                Ok(None)
            }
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

    fn image_policy(&self) -> ImagePolicy {
        let hosts = self
            .settings
            .as_ref()
            .and_then(|s| s.get::<Vec<String>>(IMAGE_HOSTS_SETTING).ok())
            .unwrap_or_else(|| {
                crate::catalogue::DEFAULT_IMAGE_HOSTS
                    .iter()
                    .map(|h| (*h).to_owned())
                    .collect()
            });
        ImagePolicy::new(hosts)
    }

    /// Add the game of `pair`; a slug clash is resolved with the Steam app id.
    async fn import(
        &self,
        repo: &SqlGameRepo,
        policy: &ImagePolicy,
        pair: &Pairing,
    ) -> Result<(), DbError> {
        let at = timestamp(now());
        let details = pair.details.clone().unwrap_or_default();
        let info = pair.info.clone().unwrap_or_default();
        let name = [details.name.as_str(), pair.game.name.as_str()]
            .into_iter()
            .map(|n| clean_text(n, MAX_NAME, false))
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Steam app {}", pair.game.app_id));
        let base_slug = Slug::from_name(&name).unwrap_or_else(|| "steam".to_owned());
        let list = |what: &str, items: &[String]| {
            list_json(what, items).unwrap_or_else(|_| "[]".to_owned())
        };
        let (windows, linux) = if info.windows || info.linux {
            (info.windows, info.linux)
        } else {
            (details.windows, details.linux)
        };
        let mut row = GameRow {
            id: gw_db::new_id(),
            name,
            slug: base_slug.clone(),
            description: details.description.clone(),
            source_kind: GameSource::Steam.as_str().to_owned(),
            steam_app_id: Some(pair.game.app_id),
            steam_server_app_id: Some(pair.server.app_id),
            supports_windows: windows,
            supports_linux: linux,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            cover_image_url: policy
                .image("cover", &details.capsule_image)
                .unwrap_or_default(),
            header_image_url: policy
                .image("header", &details.header_image)
                .unwrap_or_default(),
            store_url: format!("https://store.steampowered.com/app/{}", pair.game.app_id),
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
            detected_at: at,
            source: "steam".to_owned(),
            notes: String::new(),
            is_current: true,
        });
        let profile = default_profile(&row.id, &row.created_at);
        for attempt in 0..2 {
            let (repo, game, version, profile, profiles) = (
                repo.clone(),
                row.clone(),
                version.clone(),
                profile.clone(),
                SqlProfileRepo::new(self.db.clone()),
            );
            let result = self
                .db
                .tx(move |tx| {
                    Box::pin(async move {
                        repo.create_in(tx, &game).await?;
                        if let Some(version) = &version {
                            repo.record_version_in(tx, version).await?;
                        }
                        // Creating the default profile also sets the game's default_profile_id.
                        profiles.create_in(tx, &profile).await?;
                        Ok(())
                    })
                })
                .await;
            match result {
                Err(DbError::Conflict) if attempt == 0 => {
                    let suffix = format!("-{}", pair.game.app_id);
                    let keep = MAX_SLUG.saturating_sub(suffix.len());
                    let stem: String = base_slug.chars().take(keep).collect();
                    row.slug = format!("{}{suffix}", stem.trim_end_matches('-'));
                }
                other => return other,
            }
        }
        Err(DbError::Conflict)
    }
}

/// Imports games that have a dedicated server from Steam once a day, when the operator
/// turned `steam.sync_enabled` on.
pub struct SteamSync {
    db: gw_db::Db,
    settings: Option<Arc<crate::settings::Settings>>,
    events: Arc<crate::events::EventBus>,
    schedule: Schedule,
}

impl SteamSync {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            events: deps.events.clone().unwrap_or_default(),
            schedule: deps.daily.clone(),
        }
    }
}

impl Job for SteamSync {
    fn name(&self) -> &'static str {
        "steam.sync"
    }

    fn description(&self) -> &'static str {
        "Import games that have a dedicated server from Steam; runs only when steam.sync_enabled is on"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn timeout(&self) -> Duration {
        SYNC_TIMEOUT
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let catalogue = SteamCatalogue::new(
                self.db.clone(),
                self.settings.clone(),
                Arc::clone(&self.events),
                super::shared_client()?,
            );
            if !catalogue.sync_enabled() {
                return Ok(JobReport::new("steam.sync_enabled is off"));
            }
            match catalogue.sync(&ctx.cancel).await {
                Ok(report) => Ok(JobReport::new(report.to_string())),
                Err(SyncError::AlreadyRunning) => Ok(JobReport::new("a sync is running already")),
                Err(SyncError::Failed(error)) => Err(error),
            }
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
