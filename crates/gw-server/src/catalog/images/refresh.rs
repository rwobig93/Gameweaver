//! Bringing the stored images up to date: find what is missing or old, look the addresses up
//! at Steam in batches and download them, the games that have servers first.
//!
//! Trouble with one image is noted with its row and tried again later. When Steam does not
//! answer at all the run leaves the rest for the next run, and every run writes at most one
//! line about trouble to the log.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use gw_db::repo::game_images::{GameImageRepo, GameImageRow, SqlGameImageRepo};
use gw_db::repo::games::{GameQuery, GameRepo, GameRow, GameSort, SqlGameRepo};
use gw_db::{Db, DbError};
use jiff::Timestamp;
use tokio::time::timeout_at;
use tokio_util::sync::CancellationToken;

use super::fetch::ImageError;
use super::{GameImages, ImageKind, ImageSource, REFRESH_AFTER, Target, later};
use crate::catalog::details::Details;
use crate::catalog::games::GameUsages;
use crate::catalog::steam::client::{IMAGE_BATCH, SteamError, StoreImages};
use crate::catalog::steam::settings::IMAGES_ENABLED_SETTING;
use crate::jobs::{self, clock::stamp};
use crate::settings::Settings;

/// Downloads at once.
const CONCURRENCY: usize = 3;
/// Downloads without an answer in a row after which Steam counts as unreachable.
pub(super) const GIVE_UP_AFTER: usize = 3;
/// Files without a row are kept this long, so a copy written during a run survives it.
const SWEEP_AGE: Duration = Duration::from_hours(1);

/// What a refresh works with.
#[derive(Debug)]
pub struct RefreshRun<'a> {
    /// The database.
    pub db: &'a Db,
    /// Runtime settings; defaults apply without them.
    pub settings: Option<&'a Settings>,
    /// Stops the run.
    pub cancel: &'a CancellationToken,
    /// Where the run counts the images.
    pub progress: &'a jobs::Progress,
    /// The current time.
    pub now: Timestamp,
    /// When the run stops by itself; the rest waits for the next run.
    pub deadline: Instant,
}

impl RefreshRun<'_> {
    pub(super) fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || Instant::now() >= self.deadline
    }

    /// The answer to `question`, or `None` when the run has to end first: Steam may want a pause
    /// that outlasts it.
    pub(super) async fn in_time<T>(&self, question: impl Future<Output = T> + Send) -> Option<T> {
        timeout_at(self.deadline.into(), question).await.ok()
    }

    pub(super) fn steam_enabled(&self) -> bool {
        self.settings
            .and_then(|s| s.get::<bool>(IMAGES_ENABLED_SETTING).ok())
            .unwrap_or(true)
    }
}

/// Counts of one refresh.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RefreshReport {
    /// Images downloaded and stored.
    pub stored: usize,
    /// Copies that are still current.
    pub unchanged: usize,
    /// Images Steam does not have.
    pub absent: usize,
    /// Images that could not be fetched.
    pub failed: usize,
    /// Files and rows removed because no game uses them.
    pub removed: usize,
    /// Why the run could not do everything, when it could not.
    pub trouble: Option<String>,
    /// Steam apps whose texts were read.
    pub details: usize,
    /// Games whose texts could not be stored.
    pub unsettled: usize,
    /// Steam gave no answer about some images or texts, so another run soon may get them.
    pub unanswered: bool,
}

impl fmt::Display for RefreshReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} images stored, {} unchanged, {} not available, {} failed, {} removed",
            self.stored, self.unchanged, self.absent, self.failed, self.removed
        )?;
        if self.details > 0 {
            write!(f, "; texts of {} games read", self.details)?;
        }
        if self.unsettled > 0 {
            write!(f, "; texts of {} games not stored", self.unsettled)?;
        }
        match &self.trouble {
            Some(trouble) => write!(f, "; {trouble}"),
            None => Ok(()),
        }
    }
}

/// How far a run got; shared by its steps.
#[derive(Debug, Default)]
pub(super) struct Progress {
    pub(super) report: RefreshReport,
    /// Steam's image hosts or store do not answer.
    pub(super) steam_down: bool,
    /// The app info mirror does not answer.
    mirror_down: bool,
    silent: usize,
    full: bool,
    /// Where the run reports, when it is the run of a job.
    log: Option<jobs::Progress>,
    /// The names of the games by id.
    names: HashMap<String, String>,
    /// Ids of the games whose texts could not be stored.
    unsettled: HashSet<String>,
}

impl Progress {
    pub(super) fn trouble(&mut self, text: String) {
        if let Some(log) = &self.log {
            log.warn(&text);
        }
        self.report.trouble.get_or_insert(text);
    }

    /// Note that the texts of a game could not be stored.
    pub(super) fn unsettled(&mut self, game_id: &str, error: &DbError) {
        tracing::debug!(game = game_id, %error, "cannot store the texts of a game");
        if let Some(log) = &self.log {
            let name = self.names.get(game_id).map_or(game_id, String::as_str);
            log.warn(&format!("cannot store the texts of {name}: {error}"));
        }
        self.unsettled.insert(game_id.to_owned());
        self.report.unsettled = self.unsettled.len();
    }

    /// Count `n` images or texts as done with the result `key`.
    pub(super) fn done(&self, key: &'static str, n: usize) {
        if let Some(log) = &self.log {
            log.count(key, n);
            log.advance(n);
        }
    }
}

/// An address to download for a target.
#[derive(Debug, Clone)]
struct Download {
    target: Target,
    url: String,
    crop: bool,
}

impl GameImages {
    /// Bring every copy up to date, and with them the texts from Steam.
    pub async fn refresh(&self, run: &RefreshRun<'_>) -> anyhow::Result<RefreshReport> {
        // The setting may have changed while the server was off.
        let settled = Details::new(run.db, run.settings)
            .settle_all(|| run.stopped())
            .await?;
        let games = all_games(run.db).await?;
        let first = GameUsages::with_servers().await?;
        let repo = SqlGameImageRepo::new(run.db.clone());
        let mut progress = Progress {
            log: Some(run.progress.clone()),
            names: games
                .iter()
                .map(|(id, game)| (id.clone(), game.name.clone()))
                .collect(),
            ..Progress::default()
        };
        for (game_id, error) in &settled.failed {
            progress.unsettled(game_id, error);
        }

        let mut rows = Vec::new();
        for row in repo.all().await? {
            if is_current(&games, &row) {
                rows.push(row);
            } else if repo
                .delete(&row.game_id, &row.kind, &row.source, &row.origin)
                .await?
            {
                progress.report.removed += 1;
            }
        }
        let store = self.store.clone();
        let files: HashSet<String> =
            tokio::task::spawn_blocking(move || store.list().into_keys().collect()).await?;

        let (served, others): (Vec<&GameRow>, Vec<&GameRow>) =
            games.values().partition(|game| first.contains(&game.id));
        let groups = [
            ("images of games with servers", served),
            ("images of other games", others),
        ];
        for (stage, group) in groups {
            let custom = due(&group, ImageSource::Custom, &rows, &files, run.now);
            let steam = if run.steam_enabled() {
                due(&group, ImageSource::Steam, &rows, &files, run.now)
            } else {
                Vec::new()
            };
            let total = custom.len() + steam.len();
            if total == 0 || run.stopped() {
                continue;
            }
            run.progress.stage(stage, Some(total));
            let custom = custom
                .into_iter()
                .map(|target| Download {
                    url: target.origin.clone(),
                    target,
                    crop: false,
                })
                .collect();
            self.download(run, custom, &mut progress).await?;
            if !steam.is_empty() {
                self.refresh_steam(run, &games, steam, &files, &mut progress)
                    .await?;
            }
        }

        self.refresh_details(run, &games, &first, &mut progress)
            .await?;

        // Read the rows before the files: a copy stored in between is recent and stays.
        let keep = repo
            .all()
            .await?
            .into_iter()
            .map(|row| row.sha256)
            .collect();
        let store = self.store.clone();
        progress.report.removed +=
            tokio::task::spawn_blocking(move || store.sweep(&keep, SWEEP_AGE)).await?;
        if progress.report.trouble.is_none() && run.stopped() {
            progress.trouble("stopped early; the rest follows with the next run".to_owned());
        }
        Ok(progress.report)
    }

    /// Fetch Steam images for `targets`.
    async fn refresh_steam(
        &self,
        run: &RefreshRun<'_>,
        games: &HashMap<String, GameRow>,
        targets: Vec<Target>,
        files: &HashSet<String>,
        progress: &mut Progress,
    ) -> anyhow::Result<()> {
        // One lookup answers both kinds of a game.
        let mut by_game: HashMap<String, Vec<Target>> = HashMap::new();
        for target in targets {
            by_game
                .entry(target.game_id.clone())
                .or_default()
                .push(target);
        }
        let mut known = Vec::new();
        let mut by_server = Vec::new();
        for (id, targets) in by_game {
            let Some(game) = games.get(&id) else { continue };
            match (game.steam_app_id, game.steam_server_app_id) {
                (Some(app), _) => known.push((app, targets)),
                (None, Some(server)) => by_server.push((server, targets)),
                (None, None) => {}
            }
        }
        for batch in batches(known) {
            self.refresh_batch(run, batch, files, progress).await?;
        }
        let mut parents = Vec::new();
        for (server, targets) in by_server {
            if run.stopped() || progress.steam_down || progress.mirror_down {
                break;
            }
            let answer = match self.steam_client() {
                Ok(client) => {
                    let client = client.for_run(run.progress, run.cancel);
                    run.in_time(client.app_info(server)).await
                }
                Err(error) => Some(Err(error)),
            };
            let Some(answer) = answer else {
                progress.report.unanswered = true;
                break;
            };
            match answer {
                Ok(info) => match info.and_then(|info| info.parent) {
                    Some(parent) => parents.push((parent, targets)),
                    None => self.absent(run, targets, progress).await?,
                },
                Err(SteamError::Canceled) => break,
                Err(error) => {
                    progress.mirror_down = true;
                    progress.report.unanswered = true;
                    progress.trouble(format!("cannot look up the game of a server app: {error}"));
                }
            }
        }
        for batch in batches(parents) {
            self.refresh_batch(run, batch, files, progress).await?;
        }
        Ok(())
    }

    /// Look up the images of one batch of apps and download the ones that changed.
    async fn refresh_batch(
        &self,
        run: &RefreshRun<'_>,
        batch: Vec<(i64, Vec<Target>)>,
        files: &HashSet<String>,
        progress: &mut Progress,
    ) -> anyhow::Result<()> {
        if run.stopped() || progress.steam_down {
            return Ok(());
        }
        let ids: BTreeSet<i64> = batch.iter().map(|(id, _)| *id).collect();
        let ids: Vec<i64> = ids.into_iter().collect();
        let answer = match self.steam_client() {
            Ok(client) => {
                let client = client.for_run(run.progress, run.cancel);
                run.in_time(client.store_images(&ids)).await
            }
            Err(error) => Some(Err(error)),
        };
        let Some(answer) = answer else {
            progress.report.unanswered = true;
            return Ok(());
        };
        let found = match answer {
            Ok(found) => found,
            Err(SteamError::Canceled) => return Ok(()),
            Err(error) => {
                progress.steam_down = true;
                progress.report.unanswered = true;
                progress.trouble(format!("cannot look up images at Steam: {error}"));
                return Ok(());
            }
        };
        let mut downloads = Vec::new();
        for (app_id, targets) in batch {
            for target in targets {
                let Some((url, crop)) = found.get(&app_id).and_then(|i| choose(i, target.kind))
                else {
                    self.absent(run, vec![target], progress).await?;
                    continue;
                };
                let current = target
                    .known
                    .as_ref()
                    .filter(|row| row.remote_url == url && files.contains(&row.sha256));
                if let Some(row) = current {
                    let mut row = row.clone();
                    row.fetched_at = Some(stamp(run.now));
                    row.failures = 0;
                    row.next_attempt_at = later(run.now, REFRESH_AFTER);
                    self.confirm(run.db, &target, &row).await?;
                    progress.report.unchanged += 1;
                    progress.done("unchanged", 1);
                } else {
                    downloads.push(Download { target, url, crop });
                }
            }
        }
        self.download(run, downloads, progress).await
    }

    /// Note that Steam has no image for `targets`; copies stored earlier stay.
    async fn absent(
        &self,
        run: &RefreshRun<'_>,
        targets: Vec<Target>,
        progress: &mut Progress,
    ) -> anyhow::Result<()> {
        for target in targets {
            let gone = Err(ImageError::Status(404));
            let _ = self.record(run.db, &target, "", gone, run.now).await?;
            progress.report.absent += 1;
            progress.done("not available", 1);
        }
        Ok(())
    }

    /// Download and store `downloads`, a few at once.
    async fn download(
        &self,
        run: &RefreshRun<'_>,
        downloads: Vec<Download>,
        progress: &mut Progress,
    ) -> anyhow::Result<()> {
        let mut queue = downloads.into_iter();
        let mut active = futures_util::stream::FuturesUnordered::new();
        loop {
            while active.len() < CONCURRENCY && !run.stopped() {
                let next = queue.find(|item| {
                    let skip = (progress.steam_down && item.target.source == ImageSource::Steam)
                        || (progress.full && !item.target.has_copy());
                    !skip
                });
                let Some(item) = next else { break };
                active.push(async move {
                    let fetched = self
                        .fetch(run.settings, &item.target, &item.url, item.crop)
                        .await;
                    let done = self
                        .record(run.db, &item.target, &item.url, fetched, run.now)
                        .await;
                    (item.target, done)
                });
            }
            let next = run.cancel.run_until_cancelled(active.next()).await;
            let Some((target, done)) = next.flatten() else {
                return Ok(());
            };
            let steam = target.source == ImageSource::Steam;
            match done? {
                Ok(()) => {
                    progress.report.stored += 1;
                    progress.done("stored", 1);
                    if steam {
                        progress.silent = 0;
                    }
                }
                Err(error) => {
                    progress.report.failed += 1;
                    progress.done("failed", 1);
                    run.progress.warn(&format!(
                        "the {} image of {}: {error}",
                        target.kind.as_str(),
                        progress
                            .names
                            .get(&target.game_id)
                            .unwrap_or(&target.game_id)
                    ));
                    tracing::debug!(
                        game = target.game_id,
                        kind = target.kind.as_str(),
                        source = target.source.as_str(),
                        %error,
                        "cannot store a game image"
                    );
                    progress.report.unanswered |= steam && error.is_silence();
                    match error {
                        ImageError::StoreFull if !progress.full => {
                            progress.full = true;
                            progress.trouble(format!(
                                "the image store reached its limit of {} MiB; no more images are added",
                                self.max_bytes / (1024 * 1024)
                            ));
                        }
                        ImageError::Status(429) if steam && !progress.steam_down => {
                            progress.steam_down = true;
                            progress.trouble(
                                "Steam's image hosts limit the requests; the rest waits".to_owned(),
                            );
                        }
                        ImageError::Unreachable if steam => {
                            progress.silent += 1;
                            if progress.silent >= GIVE_UP_AFTER {
                                progress.steam_down = true;
                                progress.trouble("Steam's image hosts do not answer".to_owned());
                            }
                        }
                        _ if steam => progress.silent = 0,
                        _ => {}
                    }
                }
            }
        }
    }
}

/// The image to use for `kind`; the wide hero is cut to the header shape when there is no
/// header.
fn choose(images: &StoreImages, kind: ImageKind) -> Option<(String, bool)> {
    let plain = |url: &Option<String>| url.clone().map(|url| (url, false));
    match kind {
        ImageKind::Cover => plain(&images.capsule),
        ImageKind::Header => {
            plain(&images.header).or_else(|| images.hero.clone().map(|url| (url, true)))
        }
    }
}

fn batches<T>(items: Vec<T>) -> Vec<Vec<T>> {
    let mut out = Vec::new();
    let mut items = items.into_iter();
    loop {
        let batch: Vec<T> = items.by_ref().take(IMAGE_BATCH).collect();
        if batch.is_empty() {
            return out;
        }
        out.push(batch);
    }
}

/// Whether `row` was made for what its game has now.
fn is_current(games: &HashMap<String, GameRow>, row: &GameImageRow) -> bool {
    let source = [ImageSource::Custom, ImageSource::Steam]
        .into_iter()
        .find(|source| source.as_str() == row.source);
    match (games.get(&row.game_id), ImageKind::parse(&row.kind), source) {
        (Some(game), Some(kind), Some(source)) => {
            source.origin(game, kind).as_ref() == Some(&row.origin)
        }
        _ => false,
    }
}

/// The images from `source` that are due: never tried, tried long enough ago, or recorded
/// with a file that is gone.
fn due(
    games: &[&GameRow],
    source: ImageSource,
    rows: &[GameImageRow],
    files: &HashSet<String>,
    now: Timestamp,
) -> Vec<Target> {
    let now = stamp(now);
    let rows: HashMap<(&str, &str), &GameImageRow> = rows
        .iter()
        .filter(|row| row.source == source.as_str())
        .map(|row| ((row.game_id.as_str(), row.kind.as_str()), row))
        .collect();
    let mut out = Vec::new();
    for game in games {
        for kind in ImageKind::ALL {
            let Some(origin) = source.origin(game, kind) else {
                continue;
            };
            let known = rows.get(&(game.id.as_str(), kind.as_str())).copied();
            let waits = known.is_some_and(|row| {
                row.next_attempt_at > now && (row.sha256.is_empty() || files.contains(&row.sha256))
            });
            if !waits {
                out.push(Target {
                    game_id: game.id.clone(),
                    kind,
                    source,
                    origin,
                    known: known.cloned(),
                });
            }
        }
    }
    out
}

async fn all_games(db: &Db) -> Result<HashMap<String, GameRow>, DbError> {
    let (games, _) = SqlGameRepo::new(db.clone())
        .list(&GameQuery {
            q: None,
            source_kind: None,
            windows: false,
            linux: false,
            ids: None,
            sort: GameSort::CreatedAt,
            descending: false,
            offset: 0,
            limit: 100_000,
        })
        .await?;
    Ok(games.into_iter().map(|g| (g.id.clone(), g)).collect())
}
