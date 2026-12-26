//! The `steam.sync` job: take the shipped list of games with a dedicated server, look the new
//! ones up and import those that pass.
//!
//! The configured name patterns narrow the list first. The stages then run in order; each one
//! fills in what the import needs and may turn candidates down, which the failure table records
//! so later runs skip those apps before any request.

use std::collections::HashSet;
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
use super::client::{AppInfo, SteamClient, SteamError, StoreDetails, StoreLookup, clean_text};
use super::failures::{FailureLog, FailureReason};
use super::matcher::Matcher;
use super::servers::{KnownServer, ServerList};
use super::settings::FilterMode;
use crate::auth::{now, timestamp};
use crate::catalogue::games::{MAX_NAME, MAX_SLUG, Slug, list_json};
use crate::catalogue::images::GameImages;
use crate::catalogue::source::GameSource;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};

/// Name of the job.
pub const JOB_NAME: &str = "steam.sync";
/// Time the daily sync may take; the first run fetches details of every candidate.
const SYNC_TIMEOUT: Duration = Duration::from_hours(3);
/// Failed requests in a row after which a run gives up on a source instead of recording a
/// failure for every remaining app.
pub const MAX_FAILED_IN_A_ROW: usize = 5;
/// App types that are never a dedicated server, as the app info names them.
const OTHER_TYPES: &[&str] = &[
    "demo", "dlc", "music", "video", "series", "episode", "hardware",
];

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

/// An app a stage turned down and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// The app the failure is recorded for.
    pub app_id: i64,
    /// Its name.
    pub name: String,
    /// Why it was turned down.
    pub reason: FailureReason,
}

/// Everything a stage may look at.
pub struct StageContext<'a> {
    /// The Steam client.
    pub client: &'a SteamClient,
    /// How hard server apps are checked.
    pub mode: FilterMode,
    /// Fires when the run is stopped.
    pub cancel: &'a CancellationToken,
}

/// What a stage hands on.
#[derive(Debug, Default)]
pub struct StageOutput {
    /// Candidates that go to the next stage.
    pub kept: Vec<Candidate>,
    /// Apps the stage turned down.
    pub rejected: Vec<Rejection>,
    /// Why the stage could not finish. The run still adds what was kept and records what was
    /// turned down, so it makes progress and apps that always fail are excluded in time, and
    /// then fails with this error.
    pub stopped: Option<anyhow::Error>,
}

/// Boxed future of a [`SyncStage`].
pub type StageFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<StageOutput>> + Send + 'a>>;

/// One step of the sync's filter pipeline; it receives what the stage before kept.
pub trait SyncStage: Send + Sync {
    /// Short name for reports.
    fn name(&self) -> &'static str;
    /// Run the stage.
    fn run<'a>(&'a self, cx: &'a StageContext<'a>, candidates: Vec<Candidate>) -> StageFuture<'a>;
}

/// The stages the sync runs unless a feature replaces them.
pub fn default_stages() -> Vec<Arc<dyn SyncStage>> {
    vec![Arc::new(ServerInfoStage), Arc::new(StoreTypeStage)]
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

/// Reads the server app's platforms and build from the app info mirror and, in strict mode,
/// turns down apps whose type cannot be a server. A listed server needs no `Tool` type: some,
/// such as the one of Rust, are plain games to Steam.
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
            for mut candidate in candidates {
                if cx.cancel.is_cancelled() {
                    anyhow::bail!("the sync was stopped");
                }
                let app_id = candidate.known.server_app_id;
                let reject = |reason| Rejection {
                    app_id,
                    name: candidate.known.server_name.clone(),
                    reason,
                };
                match cx.client.app_info(app_id).await {
                    Ok(info) => {
                        health.answered();
                        let Some(info) = info else {
                            out.rejected.push(reject(FailureReason::Error));
                            continue;
                        };
                        let other = OTHER_TYPES
                            .iter()
                            .any(|kind| info.kind.eq_ignore_ascii_case(kind));
                        if cx.mode == FilterMode::Strict && other {
                            out.rejected.push(reject(FailureReason::NoServer));
                            continue;
                        }
                        candidate.info = Some(info);
                        out.kept.push(candidate);
                    }
                    Err(error) => {
                        out.rejected.push(reject(FailureReason::Error));
                        out.stopped = health.failed(app_id, &error);
                        if out.stopped.is_some() {
                            break;
                        }
                    }
                }
            }
            Ok(out)
        })
    }
}

/// Keeps the candidates whose game the store lists as a game, and keeps its details.
#[derive(Debug, Clone, Copy)]
pub struct StoreTypeStage;

impl SyncStage for StoreTypeStage {
    fn name(&self) -> &'static str {
        "store type"
    }

    fn run<'a>(&'a self, cx: &'a StageContext<'a>, candidates: Vec<Candidate>) -> StageFuture<'a> {
        Box::pin(async move {
            let mut out = StageOutput::default();
            let mut health = SourceHealth::new("store.steampowered.com");
            for mut candidate in candidates {
                if cx.cancel.is_cancelled() {
                    anyhow::bail!("the sync was stopped");
                }
                let app_id = candidate.known.game_app_id;
                let reject = |reason| Rejection {
                    app_id,
                    name: candidate.known.game_name.clone(),
                    reason,
                };
                match cx.client.store_details(app_id).await {
                    Ok(lookup) => {
                        health.answered();
                        match lookup {
                            StoreLookup::Found(details) if details.kind == "game" => {
                                candidate.details = Some(*details);
                                out.kept.push(candidate);
                            }
                            StoreLookup::Found(_) => {
                                out.rejected.push(reject(FailureReason::NotGame));
                            }
                            StoreLookup::Missing => {
                                out.rejected.push(reject(FailureReason::Error));
                            }
                        }
                    }
                    Err(error) => {
                        out.rejected.push(reject(FailureReason::Error));
                        out.stopped = health.failed(app_id, &error);
                        if out.stopped.is_some() {
                            break;
                        }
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
    /// Entries of the shipped list.
    pub listed: usize,
    /// Entries whose game or server app is in the catalogue already.
    pub existing: usize,
    /// Entries the configured name patterns leave out.
    pub filtered: usize,
    /// Entries skipped because the failure table excludes one of their apps.
    pub skipped: usize,
    /// Games added to the catalogue.
    pub imported: usize,
    /// Games the store does not list as a game.
    pub not_game: usize,
    /// Server apps of a type that is no dedicated server.
    pub no_server: usize,
    /// Apps that could not be read or added.
    pub errors: usize,
    /// What each stage kept and turned down.
    pub stages: Vec<StageCount>,
}

/// What one stage of a run kept and turned down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageCount {
    /// Stage name.
    pub name: &'static str,
    /// Candidates handed on.
    pub kept: usize,
    /// Apps turned down.
    pub rejected: usize,
}

impl fmt::Display for SyncReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} imported; {} games on the list, {} already in the catalogue, {} left out by name, {} skipped after earlier failures, {} not games, {} no server, {} errors",
            self.imported,
            self.listed,
            self.existing,
            self.filtered,
            self.skipped,
            self.not_game,
            self.no_server,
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

impl SteamCatalogue {
    /// Run the sync once, whether or not the operator enabled the daily run. The job scheduler
    /// keeps two runs from overlapping.
    pub async fn sync(&self, cancel: &CancellationToken) -> anyhow::Result<SyncReport> {
        let started = jiff::Timestamp::now();
        let log = FailureLog::new(self.db.clone());
        let skip = log.skipped(started).await?;
        let filters = self.filters();
        let list = match &self.servers {
            Some(list) => list.clone(),
            None => ServerList::shipped()?,
        };
        let repo = SqlGameRepo::new(self.db.clone());
        let known = self.steam_games(&repo).await?;
        let known: HashSet<i64> = known
            .iter()
            .flat_map(|g| [g.steam_app_id, g.steam_server_app_id])
            .flatten()
            .collect();
        let matcher = Matcher::new(filters.rules);
        let mut report = SyncReport {
            listed: list.entries().len(),
            ..SyncReport::default()
        };
        let mut candidates = Vec::new();
        for entry in list.entries() {
            let either = |ids: &HashSet<i64>| {
                ids.contains(&entry.server_app_id) || ids.contains(&entry.game_app_id)
            };
            if either(&known) {
                report.existing += 1;
            } else if !matcher.accepts(entry) {
                report.filtered += 1;
            } else if either(&skip) {
                report.skipped += 1;
            } else {
                candidates.push(Candidate {
                    known: entry.clone(),
                    info: None,
                    details: None,
                });
            }
        }
        let cx = StageContext {
            client: &self.client,
            mode: filters.mode,
            cancel,
        };
        let mut stopped = None;
        for stage in &self.stages {
            let out = stage.run(&cx, candidates).await?;
            report.stages.push(StageCount {
                name: stage.name(),
                kept: out.kept.len(),
                rejected: out.rejected.len(),
            });
            for rejection in &out.rejected {
                match rejection.reason {
                    FailureReason::NotGame => report.not_game += 1,
                    FailureReason::NoServer => report.no_server += 1,
                    FailureReason::Error => report.errors += 1,
                }
                log.record(rejection.app_id, &rejection.name, rejection.reason, started)
                    .await?;
            }
            stopped = stopped.or(out.stopped);
            candidates = out.kept;
        }
        for candidate in candidates {
            match self.import(&repo, &candidate).await {
                Ok(()) => {
                    report.imported += 1;
                    for id in [candidate.known.game_app_id, candidate.known.server_app_id] {
                        log.forget(id).await?;
                    }
                }
                Err(error) => {
                    tracing::warn!(app_id = candidate.known.game_app_id, %error, "cannot import a Steam game");
                    report.errors += 1;
                }
            }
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

    /// Add the game of `candidate`; a slug clash is resolved with the Steam app id.
    async fn import(&self, repo: &SqlGameRepo, candidate: &Candidate) -> Result<(), DbError> {
        let at = timestamp(now());
        let known = &candidate.known;
        let details = candidate.details.clone().unwrap_or_default();
        let info = candidate.info.clone().unwrap_or_default();
        let name = [details.name.as_str(), known.game_name.as_str()]
            .into_iter()
            .map(|n| clean_text(n, MAX_NAME, false))
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Steam app {}", known.game_app_id));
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
            steam_app_id: Some(known.game_app_id),
            steam_server_app_id: Some(known.server_app_id),
            supports_windows: windows,
            supports_linux: linux,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            // Links are for an admin's own images; the Steam ones are the default.
            cover_image_url: String::new(),
            header_image_url: String::new(),
            store_url: format!("https://store.steampowered.com/app/{}", known.game_app_id),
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
                    let suffix = format!("-{}", known.game_app_id);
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
    images: Option<Arc<GameImages>>,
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
                match &self.client {
                    Some(client) => Arc::clone(client),
                    None => super::shared_client()?,
                },
            );
            if !catalogue.sync_enabled() {
                return Ok(JobReport::new("steam.sync_enabled is off"));
            }
            let report = catalogue.sync(&ctx.cancel).await?;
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
