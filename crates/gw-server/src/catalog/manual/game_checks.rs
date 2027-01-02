//! The version check of one game with the download of its files, for the hourly job and for
//! installs that wait for a file.
//!
//! - Only a game that has a server is checked. When its last server goes, or somebody changes the
//!   check, a check or download that runs is stopped and what arrived is deleted.
//! - One check per game runs at a time in every server process together ([`Exclusive`]), and it
//!   gets the files of one system after the other. Whoever asks meanwhile is told
//!   [`Checked::Busy`], so the number of servers does not change what is asked of the vendor.
//! - Every install that waits for the game gets the outcome (`install_waits`), whoever began the
//!   check. A system for which an install waits comes first.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, SqlGameRepo};
use gw_db::repo::install_waits::{
    DONE, FAILED, InstallWaitRepo, InstallWaitRow, PHASE_DOWNLOADING, SqlInstallWaitRepo,
};
use gw_db::{Db, DbError, new_id};
use gw_gamedef::Os;
use gw_protocol::browser::NotificationLevel;
use tokio_util::sync::CancellationToken;

use super::files::{FileFormat, FileStore, clean_filename, current_for};
use super::version_check::{CheckError, CheckSetup, Download, Fetcher, Found, Meter};
use crate::auth::{now, timestamp};
use crate::catalog::discovery::os_name;
use crate::catalog::source::GameSource;
use crate::catalog::systems::Systems;
use crate::events::EventBus;
use crate::jobs::{Exclusive, Progress};
use crate::notifications::{NewNotification, Notifier};
use crate::settings::Settings;

/// Longest stored error text.
const MAX_ERROR_LEN: usize = 500;
/// How often a running check looks whether it is still needed and shows how far it is.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// How a check ended.
#[derive(Debug)]
pub enum Checked {
    /// The newest version is recorded, and its files are there when the check downloads them.
    Done {
        /// Somebody still had to get this version.
        is_new: bool,
    },
    /// It failed; the reason is recorded with the check.
    Failed(CheckError),
    /// The game is being checked already. Nothing was asked.
    Busy,
    /// The game needs no check, or the check was stopped. Nothing is recorded.
    Stopped,
}

/// A check that runs.
struct Run {
    row: VersionCheckRow,
    game: GameRow,
    cancel: CancellationToken,
    progress: Progress,
    meter: Meter,
    /// The system whose file is being downloaded; empty for all.
    loading: Mutex<Option<String>>,
}

impl Run {
    fn set_loading(&self, os: Option<&str>) {
        *self.loading.lock().unwrap_or_else(PoisonError::into_inner) = os.map(str::to_owned);
    }
}

/// `os` of a file or download as a filter: none for every system.
fn system(os: &str) -> Option<&str> {
    Some(os).filter(|os| !os.is_empty())
}

/// Whether two rows make the same requests and download the same.
fn same_setup(a: &VersionCheckRow, b: &VersionCheckRow) -> bool {
    (
        a.auto_fetch,
        &a.config_json,
        &a.allowed_download_hosts,
        a.enabled,
    ) == (
        b.auto_fetch,
        &b.config_json,
        &b.allowed_download_hosts,
        b.enabled,
    )
}

fn stored(error: impl std::fmt::Display) -> CheckError {
    CheckError::Setup(error.to_string())
}

/// Checks games and downloads their files.
#[derive(Debug)]
pub struct GameChecks {
    db: Db,
    settings: Option<Arc<Settings>>,
    events: Option<Arc<EventBus>>,
    store: FileStore,
    fetcher: Fetcher,
    exclusive: Exclusive,
}

impl GameChecks {
    /// Checks over `db` that store files below `data_dir`.
    pub fn new(
        db: Db,
        settings: Option<Arc<Settings>>,
        events: Option<Arc<EventBus>>,
        data_dir: &Path,
    ) -> Self {
        Self {
            exclusive: Exclusive::new(db.clone()),
            db,
            settings,
            events,
            store: FileStore::new(data_dir),
            fetcher: Fetcher::new(),
        }
    }

    /// Ask through `fetcher` from now on.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ask_through(&mut self, fetcher: Fetcher) {
        self.fetcher = fetcher;
    }

    fn files(&self) -> SqlGameFileRepo {
        SqlGameFileRepo::new(self.db.clone())
    }

    fn waits(&self) -> SqlInstallWaitRepo {
        SqlInstallWaitRepo::new(self.db.clone())
    }

    /// Check `game_id` now and download what its check finds, until `cancel` fires.
    pub async fn run(
        self: &Arc<Self>,
        game_id: &str,
        cancel: &CancellationToken,
        progress: &Progress,
    ) -> Result<Checked, DbError> {
        let (checks, id) = (Arc::clone(self), game_id.to_owned());
        let (cancel, progress) = (cancel.clone(), progress.clone());
        let work = async move { checks.check(&id, cancel, progress).await };
        self.alone(game_id, Box::pin(work)).await
    }

    /// [`Self::run`] when an install waits for the outcome. One that read its wait just before a
    /// check ended finds the outcome here instead of asking again.
    pub async fn run_for_waiting(
        self: &Arc<Self>,
        game_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Checked, DbError> {
        let (checks, id, cancel) = (Arc::clone(self), game_id.to_owned(), cancel.clone());
        let work = async move {
            let waits = checks.waits().list().await?;
            let open = |wait: &InstallWaitRow| wait.game_id == id && wait.outcome.is_none();
            if !waits.iter().any(open) {
                return Ok(Checked::Stopped);
            }
            checks.check(&id, cancel, Progress::detached()).await
        };
        self.alone(game_id, Box::pin(work)).await
    }

    async fn alone(
        &self,
        game_id: &str,
        work: impl Future<Output = Result<Checked, DbError>> + Send + 'static,
    ) -> Result<Checked, DbError> {
        let key = format!("manual.version_check:{game_id}");
        let done = self.exclusive.run(&key, work).await?;
        done.unwrap_or(Ok(Checked::Busy))
    }

    async fn check(
        &self,
        game_id: &str,
        cancel: CancellationToken,
        progress: Progress,
    ) -> Result<Checked, DbError> {
        let Some(row) = self.files().wanted_check(game_id).await? else {
            return Ok(Checked::Stopped);
        };
        let game = SqlGameRepo::new(self.db.clone()).get(game_id).await?;
        if GameSource::parse(&game.source_kind) != Some(GameSource::Manual) {
            return Ok(Checked::Stopped);
        }
        progress.message(&game.name);
        let run = Run {
            row,
            game,
            cancel,
            progress,
            meter: Meter::default(),
            loading: Mutex::default(),
        };
        let (outcome, error) = match self.check_game(&run).await {
            Ok(is_new) => (Checked::Done { is_new }, String::new()),
            Err(CheckError::Stopped) => return Ok(Checked::Stopped),
            Err(error) => {
                run.progress.warn(&format!("{}: {error}", run.game.name));
                run.progress.count("failed", 1);
                tracing::info!(game = %game_id, %error, "version check failed");
                let text = error.to_string().chars().take(MAX_ERROR_LEN).collect();
                (Checked::Failed(error), text)
            }
        };
        self.record(game_id, error).await?;
        Ok(outcome)
    }

    /// Store how the check ended and tell the installs that wait for it.
    async fn record(&self, game_id: &str, error: String) -> Result<(), DbError> {
        let (files, waits) = (self.files(), self.waits());
        let (id, at) = (game_id.to_owned(), timestamp(now()));
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    files.record_check_in(tx, &id, &at, &error).await?;
                    let outcome = if error.is_empty() { DONE } else { FAILED };
                    waits.settle_in(tx, &id, None, outcome).await
                })
            })
            .await?;
        Ok(())
    }

    /// Tell the installs on `os` (on every system when empty) that wait for `game_id` how the
    /// download for them ended.
    async fn settle(&self, game_id: &str, os: &str, outcome: &'static str) {
        let (waits, id, os) = (self.waits(), game_id.to_owned(), os.to_owned());
        let result = self
            .db
            .tx(move |tx| {
                Box::pin(async move { waits.settle_in(tx, &id, system(&os), outcome).await })
            })
            .await;
        if let Err(error) = result {
            tracing::warn!(%error, game = game_id, "cannot tell waiting installs about a download");
        }
    }

    /// `work`, unless the run is stopped or not needed any more before it ends.
    async fn while_needed<T>(
        &self,
        run: &Run,
        work: impl Future<Output = T> + Send,
    ) -> Result<T, CheckError> {
        tokio::select! {
            biased;
            () = run.cancel.cancelled() => Err(CheckError::Stopped),
            done = work => Ok(done),
            () = self.not_needed(run) => Err(CheckError::Stopped),
        }
    }

    /// Ends when the game has no server any more or its check was changed or switched off.
    async fn not_needed(&self, run: &Run) {
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            self.show(run).await;
            match self.files().wanted_check(&run.game.id).await {
                Ok(Some(row)) if same_setup(&row, &run.row) => {}
                Ok(_) => return,
                Err(error) => tracing::debug!(%error, "cannot read a version check"),
            }
        }
    }

    /// Show on the waiting installs how much of their file arrived.
    async fn show(&self, run: &Run) {
        let loading = run
            .loading
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(os) = loading else { return };
        let shown = self
            .waits()
            .show(
                &run.game.id,
                system(&os),
                PHASE_DOWNLOADING,
                run.meter.percent(),
                &timestamp(now()),
            )
            .await;
        if let Err(error) = shown {
            tracing::debug!(%error, "cannot show the progress of a download");
        }
    }

    fn max_upload(&self) -> u64 {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<i64>(super::MAX_UPLOAD_SETTING).ok())
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(super::files::DEFAULT_MAX_UPLOAD_BYTES.unsigned_abs())
    }

    async fn notify(&self, run: &Run, found: &Found) {
        let (row, game) = (&run.row, &run.game);
        let (Some(user), Some(events)) = (&row.configured_by, &self.events) else {
            return;
        };
        let mut note = NewNotification::new(
            user.clone(),
            NotificationLevel::Info,
            format!("{} {} is available", game.name, found.version),
        )
        .link(format!("/games/{}", game.id));
        let urls: Vec<&str> = (found.downloads.iter())
            .filter_map(|d| d.url.as_deref())
            .collect();
        if !row.auto_fetch && !urls.is_empty() {
            note = note.body(match urls.as_slice() {
                [url] => format!("Get it from {url} and upload it as a version file."),
                several => format!(
                    "Get the file for each system and upload it as a version file: {}",
                    several.join(" , ")
                ),
            });
        }
        if let Err(error) = Notifier::new(self.db.clone(), Arc::clone(events))
            .notify(note)
            .await
        {
            tracing::warn!(%error, game = %game.id, "cannot notify about a new game version");
        }
    }

    /// Whether the current file for each system of `game` has `version`.
    async fn is_current(&self, game: &GameRow, version: &str) -> Result<bool, CheckError> {
        let files = self.files().list(&game.id).await.map_err(stored)?;
        let has = |os| current_for(&files, os).is_some_and(|file| file.version == version);
        let systems = Systems::of(game);
        Ok(systems.any()
            && (!systems.windows || has(Os::Windows))
            && (!systems.linux || has(Os::Linux)))
    }

    /// Ask for the newest version, record it and download its files; returns whether somebody
    /// still had to get it.
    async fn check_game(&self, run: &Run) -> Result<bool, CheckError> {
        let game = &run.game;
        let setup = CheckSetup::from_row(&run.row).map_err(CheckError::Setup)?;
        self.fetcher.sync(self.settings.as_deref());
        let found = self
            .while_needed(run, self.fetcher.evaluate(&setup))
            .await?
            .into_found()?;
        let mut is_new = found.version != game.latest_version;
        if is_new {
            // The last upload may have been an older file for one of several systems.
            is_new = !self.is_current(game, &found.version).await?;
            let version = GameVersionRow {
                id: new_id(),
                game_id: game.id.clone(),
                version: found.version.clone(),
                build_id: String::new(),
                detected_at: timestamp(now()),
                source: "manual_url".into(),
                notes: String::new(),
                is_current: true,
            };
            let games = SqlGameRepo::new(self.db.clone());
            self.db
                .tx(move |tx| Box::pin(async move { games.record_version_in(tx, &version).await }))
                .await
                .map_err(stored)?;
        }
        if is_new {
            run.progress.count("new versions", 1);
            run.progress
                .info(&format!("{}: version {} is out", game.name, found.version));
            self.notify(run, &found).await;
        }
        if setup.auto_fetch {
            self.auto_fetch(run, &setup, found).await?;
        }
        Ok(is_new)
    }

    /// Download each artifact of `found`, which becomes the current file. A stored file of that
    /// version is used instead, see [`Self::use_stored`]. One system's failure does not keep the
    /// others back.
    async fn auto_fetch(
        &self,
        run: &Run,
        setup: &CheckSetup,
        mut found: Found,
    ) -> Result<(), CheckError> {
        if found.downloads.is_empty() {
            return Err(CheckError::Value(
                "the check selected no download URL or hash".into(),
            ));
        }
        let waits = self.waits().list().await.map_err(stored)?;
        let waiting: BTreeSet<String> = waits
            .into_iter()
            .filter(|wait| wait.game_id == run.game.id)
            .map(|wait| wait.os)
            .collect();
        found
            .downloads
            .sort_by_key(|d| !d.os.is_empty() && !waiting.contains(&d.os));
        let mut outcome = Ok(());
        for download in &found.downloads {
            let fetched = self.fetch_one(run, setup, &found.version, download).await;
            run.set_loading(None);
            match fetched {
                Ok(()) => self.settle(&run.game.id, &download.os, DONE).await,
                Err(CheckError::Stopped) => return Err(CheckError::Stopped),
                Err(error) => {
                    self.settle(&run.game.id, &download.os, FAILED).await;
                    outcome = Err(error);
                }
            }
        }
        outcome
    }

    /// Make `file`, which has the version the check found, the current one of each system of `os`
    /// that has none: somebody uploaded it without choosing it, and an install would find no file.
    /// An older file that somebody chose stays.
    async fn use_stored(
        &self,
        run: &Run,
        existing: &[GameFileRow],
        file: &GameFileRow,
        os: &str,
    ) -> Result<(), CheckError> {
        let has = Systems::of(&run.game);
        let without: Vec<&str> = [(Os::Windows, has.windows), (Os::Linux, has.linux)]
            .into_iter()
            .filter(|(system, supported)| *supported && ["", os_name(*system)].contains(&os))
            .filter(|(system, _)| current_for(existing, *system).is_none())
            .map(|(system, _)| os_name(system))
            .collect();
        if without.is_empty() {
            return Ok(());
        }
        let (files, asked) = (self.files(), run.row.clone());
        let (game_id, id) = (run.game.id.clone(), file.id.clone());
        let filled = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let wanted = files.wanted_check_in(tx, &game_id).await?;
                    if !wanted.is_some_and(|now| same_setup(&now, &asked)) {
                        return Ok(None);
                    }
                    let mut filled = false;
                    for os in without {
                        filled |= files.fill_current_in(tx, &game_id, &id, os).await?;
                    }
                    Ok(Some(filled))
                })
            })
            .await
            .map_err(stored)?;
        match filled {
            None => return Err(CheckError::Stopped),
            Some(true) => run.progress.info(&format!(
                "{}: the stored file of version {} is the current one now",
                run.game.name, file.version
            )),
            Some(false) => {}
        }
        Ok(())
    }

    async fn fetch_one(
        &self,
        run: &Run,
        setup: &CheckSetup,
        version: &str,
        download: &Download,
    ) -> Result<(), CheckError> {
        let game = &run.game;
        let existing = self.files().list(&game.id).await.map_err(stored)?;
        let covering = |os: &str| {
            existing
                .iter()
                .find(|file| file.version == version && file.os == os)
        };
        if let Some(file) = covering(&download.os).or_else(|| covering("")) {
            return self.use_stored(run, &existing, file, &download.os).await;
        }
        run.set_loading(Some(&download.os));
        let file_id = new_id();
        let fetch = self.fetcher.fetch_metered(
            setup,
            download,
            &self.store,
            self.max_upload(),
            (&game.id, &file_id),
            &run.meter,
        );
        let stored_file = self.while_needed(run, fetch).await??;
        let filename = clean_filename(download.file_name.as_deref().unwrap_or_default());
        let row = GameFileRow {
            id: file_id.clone(),
            game_id: game.id.clone(),
            version: version.to_owned(),
            os: download.os.clone(),
            format: FileFormat::from_filename(&filename).as_str().to_owned(),
            filename,
            size: i64::try_from(stored_file.size).unwrap_or(i64::MAX),
            sha256: stored_file.sha256,
            storage_path: stored_file.storage_path,
            uploaded_by: None,
            created_at: timestamp(now()),
            is_current: false,
            notes: "Fetched by the version check".into(),
        };
        let (files, game_id, asked) = (self.files(), game.id.clone(), run.row.clone());
        let result = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let wanted = files.wanted_check_in(tx, &game_id).await?;
                    if !wanted.is_some_and(|now| same_setup(&now, &asked)) {
                        return Ok(false);
                    }
                    files.create_in(tx, &row).await?;
                    files.set_current_in(tx, &game_id, &row.id).await?;
                    Ok(true)
                })
            })
            .await;
        let refused = match result {
            Ok(true) => return Ok(()),
            Ok(false) => CheckError::Stopped,
            Err(error) => stored(error),
        };
        let _ = self.store.remove(&game.id, &file_id).await;
        Err(refused)
    }
}
