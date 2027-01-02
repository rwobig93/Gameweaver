//! Game art: the server's own copies of the images of games.
//!
//! Every game with a Steam app id has the images of its store page by default; an image an admin
//! set wins, which is a link or an uploaded file. Steam's images and links are downloaded once,
//! re-encoded and served by this server, so a browser never contacts another host.
//! [`GameImages`] holds the store and the downloader, [`refresh`] brings the copies up to date
//! and [`job`] runs that every day. The same run asks Steam for the texts of the games that follow
//! a catalog, see [`super::details`].
//!
//! An uploaded file goes through the same encoding, but it is data and not a copy: it is kept in
//! the database, so backups include it, and neither the refresh nor the size limit of the store
//! touches it. Its own bound is one image of at most [`MAX_UPLOAD_BYTES`] per game and kind.
//!
//! A copy belongs to an origin: the Steam app id or the link it was made for. When the game
//! changes, the old copy no longer matches and is not shown, even before it is removed.

mod details;
pub mod fetch;
pub mod job;
pub mod refresh;
pub mod store;

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use gw_db::repo::game_images::{
    GameImageRepo, GameImageRow, GameImageUpload, KIND_COVER, KIND_HEADER, MAX_UPLOAD_BYTES,
    SOURCE_CUSTOM, SOURCE_STEAM, SqlGameImageRepo,
};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbError};
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Semaphore};

use crate::auth::hex;
use crate::catalog::steam;
use crate::catalog::steam::client::{SteamClient, SteamError};
use crate::jobs::JobScheduler;
use crate::jobs::clock::stamp;
use crate::settings::Settings;

use fetch::{ImageError, ImageFetcher};
use store::ImageStore;

/// Content type of every stored image.
pub const CONTENT_TYPE: &str = "image/jpeg";
/// Most bytes all copies may take together. Uploads do not count, so copies never keep an admin
/// from uploading.
pub const MAX_STORE_BYTES: u64 = 512 * 1024 * 1024;
/// Time an admin waits for the images of the links they save.
const SAVE_TIMEOUT: Duration = Duration::from_secs(15);
/// Downloads at once; the refresh uses fewer, so saving a link never waits for it.
const MAX_DOWNLOADS: usize = 4;
/// Time until a stored copy is checked again.
pub(crate) const REFRESH_AFTER: Duration = Duration::from_hours(30 * 24);
/// First pause after a failure; shorter than a day, so the next daily run tries again.
const RETRY_AFTER: Duration = Duration::from_hours(20);
/// Time until an image is due again that Steam did not answer about; less than [`RETRY_PAUSE`].
const RETRY_SOON: Duration = Duration::from_mins(45);
/// Pause before another run when Steam did not answer.
const RETRY_PAUSE: Duration = Duration::from_hours(1);
/// Such runs in a row; after them only the daily run tries again.
const MAX_RETRIES: u32 = 6;

/// Which image of a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageKind {
    /// The tall image of tiles.
    Cover,
    /// The wide image of page headers.
    Header,
}

impl ImageKind {
    /// Both kinds.
    pub const ALL: [Self; 2] = [Self::Cover, Self::Header];

    /// The name in addresses and in the database.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cover => KIND_COVER,
            Self::Header => KIND_HEADER,
        }
    }

    /// The kind called `name`.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    /// Largest stored width and height.
    const fn largest(self) -> (u32, u32) {
        match self {
            Self::Cover => (600, 1200),
            Self::Header => (920, 920),
        }
    }

    /// The link an admin set on `game`; empty when there is none.
    pub fn link(self, game: &GameRow) -> &str {
        match self {
            Self::Cover => &game.cover_image_url,
            Self::Header => &game.header_image_url,
        }
    }
}

/// Where the image shown for a game comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageSource {
    /// The image an admin set, by link or as a file.
    Custom,
    /// The default from Steam.
    Steam,
}

impl ImageSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Custom => SOURCE_CUSTOM,
            Self::Steam => SOURCE_STEAM,
        }
    }

    /// What a copy from this source is made for on `game`; `None` when the game has no such
    /// image.
    fn origin(self, game: &GameRow, kind: ImageKind) -> Option<String> {
        match self {
            Self::Custom => {
                let link = kind.link(game);
                (!link.is_empty()).then(|| link.to_owned())
            }
            Self::Steam => match (game.steam_app_id, game.steam_server_app_id) {
                (Some(id), _) => Some(format!("app:{id}")),
                (None, Some(id)) => Some(format!("server:{id}")),
                (None, None) => None,
            },
        }
    }
}

/// How an admin set an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CustomType {
    /// By a link; the server serves its copy.
    Link,
    /// By uploading a file.
    File,
}

/// The image shown for a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown<'a> {
    /// Where it comes from.
    pub source: ImageSource,
    /// How it was set when `source` is [`ImageSource::Custom`].
    pub custom_type: Option<CustomType>,
    /// Hash of its content.
    pub sha256: &'a str,
}

/// What the server has stored for some games.
#[derive(Debug, Default)]
pub struct StoredImages {
    copies: Vec<GameImageRow>,
    uploads: Vec<GameImageUpload>,
}

impl StoredImages {
    /// The images of the games with one of `ids`.
    pub async fn load(db: &Db, ids: &[String]) -> Result<Self, DbError> {
        let repo = SqlGameImageRepo::new(db.clone());
        Ok(Self {
            copies: repo.for_games(ids).await?,
            uploads: repo.uploads_for(ids).await?,
        })
    }

    /// The image to show for `kind` of `game`: the admin's file or link, else Steam's.
    pub fn effective(&self, game: &GameRow, kind: ImageKind) -> Option<Shown<'_>> {
        let upload = self
            .uploads
            .iter()
            .find(|upload| upload.game_id == game.id && upload.kind == kind.as_str());
        if let Some(upload) = upload {
            return Some(Shown {
                source: ImageSource::Custom,
                custom_type: Some(CustomType::File),
                sha256: &upload.sha256,
            });
        }
        [
            (ImageSource::Custom, Some(CustomType::Link)),
            (ImageSource::Steam, None),
        ]
        .into_iter()
        .find_map(|(source, custom_type)| {
            let origin = source.origin(game, kind)?;
            self.copies
                .iter()
                .find(|row| {
                    row.game_id == game.id
                        && row.kind == kind.as_str()
                        && row.source == source.as_str()
                        && row.origin == origin
                        && !row.sha256.is_empty()
                })
                .map(|row| Shown {
                    source,
                    custom_type,
                    sha256: &row.sha256,
                })
        })
    }
}

/// One image to fetch and what is already known about it.
#[derive(Debug, Clone)]
struct Target {
    game_id: String,
    kind: ImageKind,
    source: ImageSource,
    origin: String,
    /// The row made for the same origin.
    known: Option<GameImageRow>,
}

impl Target {
    fn has_copy(&self) -> bool {
        self.known
            .as_ref()
            .is_some_and(|row| !row.sha256.is_empty())
    }

    /// The row this target has now, or an empty one.
    fn row(&self) -> GameImageRow {
        self.known.clone().unwrap_or_else(|| GameImageRow {
            game_id: self.game_id.clone(),
            kind: self.kind.as_str().to_owned(),
            source: self.source.as_str().to_owned(),
            origin: self.origin.clone(),
            remote_url: String::new(),
            sha256: String::new(),
            size_bytes: 0,
            fetched_at: None,
            failures: 0,
            next_attempt_at: String::new(),
        })
    }
}

/// Time until the next attempt after `failures` definite failures in a row.
fn retry_after(failures: i32) -> Duration {
    let doublings = u32::try_from(failures.saturating_sub(1))
        .unwrap_or(0)
        .min(8);
    RETRY_AFTER
        .saturating_mul(1 << doublings)
        .min(REFRESH_AFTER)
}

pub(crate) fn later(now: Timestamp, after: Duration) -> String {
    stamp(now.checked_add(after).unwrap_or(now))
}

/// A link that was saved although no copy of its image could be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkProblem {
    /// Which image.
    pub kind: ImageKind,
    /// What went wrong.
    pub error: ImageError,
}

/// The game art of this server.
#[derive(Debug)]
pub struct GameImages {
    store: ImageStore,
    fetcher: ImageFetcher,
    steam: Option<Arc<SteamClient>>,
    max_bytes: u64,
    downloads: Semaphore,
    /// Decoding holds a whole picture in memory: one at a time.
    rendering: Semaphore,
    /// Held while a copy is counted, written and recorded, so the limit holds.
    recording: Mutex<()>,
    jobs: OnceLock<Weak<JobScheduler>>,
    /// Runs in a row that Steam did not answer.
    unanswered: AtomicU32,
    retry_pause: Duration,
}

impl GameImages {
    /// The images below `data_dir`.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            store: ImageStore::new(data_dir),
            fetcher: ImageFetcher::default(),
            steam: None,
            max_bytes: MAX_STORE_BYTES,
            downloads: Semaphore::new(MAX_DOWNLOADS),
            rendering: Semaphore::new(1),
            recording: Mutex::new(()),
            jobs: OnceLock::new(),
            unanswered: AtomicU32::new(0),
            retry_pause: RETRY_PAUSE,
        }
    }

    /// Download through `fetcher` and look games up through `steam`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_network(mut self, fetcher: ImageFetcher, steam: Arc<SteamClient>) -> Self {
        self.fetcher = fetcher;
        self.steam = Some(steam);
        self
    }

    /// Store at most `bytes`.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_max_bytes(mut self, bytes: u64) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// Wait `pause` before another run when Steam did not answer.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn with_retry_pause(mut self, pause: Duration) -> Self {
        self.retry_pause = pause;
        self
    }

    /// The files.
    pub fn store(&self) -> &ImageStore {
        &self.store
    }

    fn steam_client(&self) -> Result<Arc<SteamClient>, SteamError> {
        self.steam
            .as_ref()
            .map_or_else(steam::shared_client, |client| Ok(Arc::clone(client)))
    }

    /// Run the refresh through `scheduler` when [`GameImages::request_run`] asks for one.
    pub fn attach_jobs(&self, scheduler: &Arc<JobScheduler>) {
        let _ = self.jobs.set(Arc::downgrade(scheduler));
    }

    /// Ask for a refresh soon because games changed. Requests during a run lead to one more
    /// run after it. Does nothing without a scheduler or when an operator disabled the job.
    pub fn request_run(self: &Arc<Self>) {
        if let Some(jobs) = self.jobs.get().and_then(Weak::upgrade) {
            jobs.request(job::NAME, None);
        }
    }

    /// Note whether Steam answered a run. When it did not, ask for another run after a pause, a
    /// limited number of times in a row.
    fn note_answer(self: &Arc<Self>, answered: bool) {
        if answered {
            self.unanswered.store(0, Ordering::SeqCst);
            return;
        }
        if self.unanswered.fetch_add(1, Ordering::SeqCst) >= MAX_RETRIES {
            return;
        }
        let (images, pause) = (Arc::downgrade(self), self.retry_pause);
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            if let Some(images) = images.upgrade() {
                images.request_run();
            }
        });
    }

    /// Fetch the images behind the links just saved on `game`, for each of `kinds` that has a
    /// link. The links stay saved whatever happens; the answer names the ones without a copy.
    pub async fn adopt_links(
        &self,
        db: &Db,
        settings: Option<&Settings>,
        game: &GameRow,
        kinds: &[ImageKind],
    ) -> Result<Vec<LinkProblem>, DbError> {
        let rows = SqlGameImageRepo::new(db.clone())
            .for_games(std::slice::from_ref(&game.id))
            .await?;
        let work = kinds.iter().filter_map(|kind| {
            let source = ImageSource::Custom;
            let origin = source.origin(game, *kind)?;
            let target = Target {
                known: rows
                    .iter()
                    .find(|row| {
                        row.kind == kind.as_str()
                            && row.source == source.as_str()
                            && row.origin == origin
                    })
                    .cloned(),
                game_id: game.id.clone(),
                kind: *kind,
                source,
                origin,
            };
            Some(async move {
                let url = target.origin.clone();
                let fetched =
                    tokio::time::timeout(SAVE_TIMEOUT, self.fetch(settings, &target, &url, false))
                        .await
                        .unwrap_or(Err(ImageError::Unreachable));
                let outcome = self
                    .record(db, &target, &url, fetched, Timestamp::now())
                    .await?;
                Ok::<_, DbError>(outcome.err().map(|error| LinkProblem {
                    kind: target.kind,
                    error,
                }))
            })
        });
        let done = futures_util::future::try_join_all(work).await?;
        Ok(done.into_iter().flatten().collect())
    }

    /// Download `url` and turn it into the stored form.
    async fn fetch(
        &self,
        settings: Option<&Settings>,
        target: &Target,
        url: &str,
        crop: bool,
    ) -> Result<Vec<u8>, ImageError> {
        let bytes = {
            let _permit = self
                .downloads
                .acquire()
                .await
                .map_err(|_| ImageError::Unreachable)?;
            match target.source {
                ImageSource::Custom => self.fetcher.custom(settings, url).await?,
                ImageSource::Steam => self.fetcher.steam(url).await?,
            }
        };
        self.render(bytes, target.kind, crop).await
    }

    async fn render(
        &self,
        bytes: Vec<u8>,
        kind: ImageKind,
        crop: bool,
    ) -> Result<Vec<u8>, ImageError> {
        let _permit = self
            .rendering
            .acquire()
            .await
            .map_err(|_| ImageError::Storage)?;
        tokio::task::spawn_blocking(move || fetch::render(&bytes, kind, crop))
            .await
            .map_err(|_| ImageError::NotAnImage)?
    }

    /// Make the uploaded `bytes` the image of `kind` for a game, in place of an earlier upload or
    /// a link. Only the re-encoded picture is stored. [`DbError::NotFound`] when the game is
    /// unknown.
    pub async fn upload(
        &self,
        db: &Db,
        game_id: &str,
        kind: ImageKind,
        bytes: Vec<u8>,
    ) -> Result<Result<(), ImageError>, DbError> {
        let picture = match self.render(bytes, kind, false).await {
            Ok(picture) if picture.len() <= MAX_UPLOAD_BYTES => picture,
            Ok(_) => return Ok(Err(ImageError::TooLarge)),
            Err(error) => return Ok(Err(error)),
        };
        let upload = GameImageUpload {
            game_id: game_id.to_owned(),
            kind: kind.as_str().to_owned(),
            sha256: hex(&Sha256::digest(&picture)),
            uploaded_at: stamp(Timestamp::now()),
        };
        let repo = SqlGameImageRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { repo.put_upload_in(tx, &upload, &picture).await }))
            .await?;
        Ok(Ok(()))
    }

    /// The bytes of `shown`, the image of `kind` for a game; `None` when they are gone.
    pub async fn read(
        &self,
        db: &Db,
        game_id: &str,
        kind: ImageKind,
        shown: Shown<'_>,
    ) -> Result<Option<Vec<u8>>, DbError> {
        if shown.custom_type == Some(CustomType::File) {
            return SqlGameImageRepo::new(db.clone())
                .upload_bytes(game_id, kind.as_str(), shown.sha256)
                .await;
        }
        let (store, sha256) = (self.store.clone(), shown.sha256.to_owned());
        Ok(tokio::task::spawn_blocking(move || store.read(&sha256))
            .await
            .unwrap_or_default())
    }

    /// Store what `fetched` holds and note the result in the database. A failure keeps the copy
    /// the target already has. Nothing is recorded when the game changed in the meantime.
    async fn record(
        &self,
        db: &Db,
        target: &Target,
        url: &str,
        fetched: Result<Vec<u8>, ImageError>,
        now: Timestamp,
    ) -> Result<Result<(), ImageError>, DbError> {
        let repo = SqlGameImageRepo::new(db.clone());
        let _guard = self.recording.lock().await;
        if !Self::is_wanted(db, target).await? {
            return Ok(Ok(()));
        }
        let mut row = target.row();
        let stored = match fetched {
            Ok(bytes) => {
                let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                let before = u64::try_from(row.size_bytes).unwrap_or(0);
                let used = repo.stored_bytes().await?;
                if used.saturating_sub(before).saturating_add(size) > self.max_bytes {
                    Err(ImageError::StoreFull)
                } else {
                    self.write(bytes).await.map(|sha256| (sha256, size))
                }
            }
            Err(error) => Err(error),
        };
        let outcome = match stored {
            Ok((sha256, size)) => {
                row.sha256 = sha256;
                row.size_bytes = i64::try_from(size).unwrap_or(i64::MAX);
                url.clone_into(&mut row.remote_url);
                row.fetched_at = Some(stamp(now));
                row.failures = 0;
                row.next_attempt_at = later(now, REFRESH_AFTER);
                Ok(())
            }
            Err(error) => {
                if error.is_silence() && target.source == ImageSource::Steam {
                    row.next_attempt_at = later(now, RETRY_SOON);
                } else if error.is_transient() {
                    row.next_attempt_at = later(now, RETRY_AFTER);
                } else {
                    row.failures = row.failures.saturating_add(1);
                    row.next_attempt_at = later(now, retry_after(row.failures));
                }
                Err(error)
            }
        };
        repo.upsert(&row).await?;
        Ok(outcome)
    }

    /// Write `row`, whose copy is still current, unless the game changed in the meantime.
    async fn confirm(&self, db: &Db, target: &Target, row: &GameImageRow) -> Result<(), DbError> {
        let _guard = self.recording.lock().await;
        if Self::is_wanted(db, target).await? {
            SqlGameImageRepo::new(db.clone()).upsert(row).await?;
        }
        Ok(())
    }

    /// Whether the game still exists and still has the origin `target` was made for.
    async fn is_wanted(db: &Db, target: &Target) -> Result<bool, DbError> {
        match SqlGameRepo::new(db.clone()).get(&target.game_id).await {
            Ok(game) => {
                Ok(target.source.origin(&game, target.kind).as_ref() == Some(&target.origin))
            }
            Err(DbError::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn write(&self, bytes: Vec<u8>) -> Result<String, ImageError> {
        let store = self.store.clone();
        match tokio::task::spawn_blocking(move || store.put(&bytes)).await {
            Ok(Ok(sha256)) => Ok(sha256),
            Ok(Err(error)) => {
                tracing::error!(%error, "cannot write a game image");
                Err(ImageError::Storage)
            }
            Err(_) => Err(ImageError::Storage),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_back_off_up_to_the_refresh_interval() {
        assert_eq!(retry_after(1), RETRY_AFTER);
        assert_eq!(retry_after(2), RETRY_AFTER * 2);
        assert_eq!(retry_after(50), REFRESH_AFTER);
        assert_eq!(retry_after(i32::MAX), REFRESH_AFTER);
    }

    #[test]
    fn kinds_have_one_name() {
        for kind in ImageKind::ALL {
            assert_eq!(ImageKind::parse(kind.as_str()), Some(kind));
        }
        for other in ["", "Cover", "hero", "../cover"] {
            assert_eq!(ImageKind::parse(other), None);
        }
    }
}
