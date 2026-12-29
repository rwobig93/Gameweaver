//! Upstream version checks of manual games.
//!
//! A game's check names a URL and selectors for the version, and optionally for a download URL
//! and its hash. Every request goes through the SSRF-guarded client of `gw_common::net`: https
//! only (plain http only for hosts on `net.allowed_private_hosts`), at most 3 redirects, a 5 MiB
//! cap per response, and every request and redirect hop must stay on the game's
//! `allowed_download_hosts`. A hash published as SHA-1 only detects corruption; it does not
//! protect against a malicious mirror.

use std::sync::Arc;
use std::time::Duration;

use gw_common::net::{
    CallerHosts, HostAllowlist, NetClient, NetClientBuilder, NetError, SharedAllowlist, Url,
};
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::games::{GameRepo, GameRow, GameVersionRow, SqlGameRepo};
use gw_db::{Db, new_id};
use gw_protocol::browser::NotificationLevel;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::files::{FileFormat, FileStore, HashAlgo, StoreError, clean_filename, clean_version};
use super::selectors::{Body, Selector};
use crate::auth::oidc::ALLOWED_PRIVATE_HOSTS;
use crate::auth::{now, timestamp};
use crate::catalog::source::{CheckFuture, SourceError, VersionInfo, VersionSource};
use crate::events::EventBus;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule};
use crate::notifications::{NewNotification, Notifier};
use crate::settings::Settings;

/// Largest response of a check request.
pub const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
/// Most redirects followed per request.
pub const MAX_REDIRECTS: usize = 3;
/// Most allowed download hosts per game.
pub const MAX_HOSTS: usize = 16;
/// Time a check request may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// Time an artifact download may take.
const FETCH_TIMEOUT: Duration = Duration::from_mins(45);
/// How often enabled checks run.
const INTERVAL: Duration = Duration::from_hours(1);
/// Placeholder of a follow selector replaced by the version the first response named.
pub const VERSION_TOKEN: &str = "{version}";
/// Longest stored error text.
const MAX_ERROR_LEN: usize = 500;

/// A second request to make after the first, such as Minecraft's version manifest pointing at
/// one JSON document per version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Follow {
    /// Selector on the first response giving the URL of the second. `{version}` stands for
    /// the selected version, for example `$.versions[?@.id=='{version}'].url`.
    pub url_selector: String,
}

/// What to fetch and which parts of the answer to use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VersionCheckConfig {
    /// URL to fetch; https unless the host is on `net.allowed_private_hosts`.
    pub url: String,
    /// Selector of the version in the first response: `.` for the whole body or a `JSONPath`.
    pub version_selector: String,
    /// Selector of the download URL, in the second response when `follow` is set.
    #[serde(default)]
    pub download_url_selector: Option<String>,
    /// Selector of the published hash of the download, in the same response.
    #[serde(default)]
    pub hash_selector: Option<String>,
    /// Algorithm of the published hash.
    #[serde(default = "default_algo")]
    pub hash_algo: HashAlgo,
    /// One further request whose response the download selectors read.
    #[serde(default)]
    pub follow: Option<Follow>,
}

const fn default_algo() -> HashAlgo {
    HashAlgo::Sha256
}

/// The complete check setup of a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckSetup {
    /// The hourly job runs the check.
    pub enabled: bool,
    /// A new version's file is downloaded and stored; needs both download selectors.
    #[serde(default)]
    pub auto_fetch: bool,
    /// Host names (or `*.suffix`) every request and redirect hop must stay within.
    pub allowed_download_hosts: Vec<String>,
    /// What to fetch.
    pub config: VersionCheckConfig,
}

/// Multi-label public suffixes (and shared hosting domains) that a wildcard entry must not
/// cover: `*.co.uk` would allow every site below it. Single-label suffixes (`com`, `io`,
/// `local`) are refused by the two-label rule.
const PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "ac.uk",
    "gov.uk",
    "me.uk",
    "ltd.uk",
    "plc.uk",
    "net.uk",
    "sch.uk",
    "com.au",
    "net.au",
    "org.au",
    "edu.au",
    "gov.au",
    "co.nz",
    "net.nz",
    "org.nz",
    "co.jp",
    "ne.jp",
    "or.jp",
    "co.kr",
    "or.kr",
    "com.br",
    "net.br",
    "org.br",
    "com.cn",
    "net.cn",
    "org.cn",
    "co.in",
    "net.in",
    "org.in",
    "co.za",
    "org.za",
    "com.mx",
    "com.ar",
    "com.tr",
    "com.tw",
    "com.hk",
    "com.sg",
    "com.my",
    "co.id",
    "co.il",
    "github.io",
    "gitlab.io",
    "pages.dev",
    "workers.dev",
    "netlify.app",
    "vercel.app",
    "web.app",
    "firebaseapp.com",
    "herokuapp.com",
    "appspot.com",
    "blogspot.com",
    "cloudfront.net",
    "azurewebsites.net",
    "amazonaws.com",
    "s3.amazonaws.com",
    "fly.dev",
    "onrender.com",
];

fn host_entry(text: &str) -> Result<String, String> {
    let host = text.trim().to_ascii_lowercase();
    let wildcard = host.strip_prefix("*.");
    let name = wildcard.unwrap_or(&host);
    let covers_a_suffix =
        wildcard.is_some_and(|rest| !rest.contains('.') || PUBLIC_SUFFIXES.contains(&rest));
    let valid = !covers_a_suffix
        && !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        });
    if valid {
        Ok(host)
    } else {
        Err(format!(
            "allowed_download_hosts: {text:?} is not a host name or a *.domain below a public suffix"
        ))
    }
}

impl CheckSetup {
    /// Validate and normalize: lower-case hosts, parsable selectors, an acceptable URL on an
    /// allowed host, and what `auto_fetch` needs.
    pub fn validated(mut self) -> Result<Self, String> {
        if self.allowed_download_hosts.is_empty() || self.allowed_download_hosts.len() > MAX_HOSTS {
            return Err(format!(
                "allowed_download_hosts: between 1 and {MAX_HOSTS} hosts"
            ));
        }
        self.allowed_download_hosts = self
            .allowed_download_hosts
            .iter()
            .map(|h| host_entry(h))
            .collect::<Result<_, _>>()?;
        let url = self.config.url.trim().to_owned();
        let parsed = Url::parse(&url).map_err(|_| "config.url: not a valid URL".to_owned())?;
        if url.len() > 2048
            || !matches!(parsed.scheme(), "https" | "http")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("config.url: needs an http(s) URL without credentials".into());
        }
        let host = parsed.host_str().unwrap_or_default();
        if !CallerHosts::new(&self.allowed_download_hosts).contains(host) {
            return Err("config.url: its host is not in allowed_download_hosts".into());
        }
        self.config.url = url;
        let selector = |name: &str, text: &str| {
            Selector::parse(&text.replace(VERSION_TOKEN, "x"))
                .map(|_| ())
                .map_err(|e| format!("config.{name}: {e}"))
        };
        selector("version_selector", &self.config.version_selector)?;
        for (name, value) in [
            ("download_url_selector", &self.config.download_url_selector),
            ("hash_selector", &self.config.hash_selector),
        ] {
            if let Some(text) = value {
                selector(name, text)?;
            }
        }
        if let Some(follow) = &self.config.follow {
            selector("follow.url_selector", &follow.url_selector)?;
        }
        if self.auto_fetch
            && (self.config.download_url_selector.is_none() || self.config.hash_selector.is_none())
        {
            return Err(
                "auto_fetch: needs download_url_selector and hash_selector so the file can be verified"
                    .into(),
            );
        }
        Ok(self)
    }

    /// The setup stored in `row`.
    pub fn from_row(row: &VersionCheckRow) -> Result<Self, String> {
        Ok(Self {
            enabled: row.enabled,
            auto_fetch: row.auto_fetch,
            allowed_download_hosts: serde_json::from_str(&row.allowed_download_hosts)
                .map_err(|e| e.to_string())?,
            config: serde_json::from_str(&row.config_json).map_err(|e| e.to_string())?,
        })
    }

    /// The row to store for `game_id`.
    pub fn to_row(&self, game_id: &str, by: Option<&str>, at: &str) -> VersionCheckRow {
        VersionCheckRow {
            game_id: game_id.to_owned(),
            enabled: self.enabled,
            auto_fetch: self.auto_fetch,
            config_json: serde_json::to_string(&self.config).unwrap_or_default(),
            allowed_download_hosts: serde_json::to_string(&self.allowed_download_hosts)
                .unwrap_or_default(),
            configured_by: by.map(str::to_owned),
            updated_at: at.to_owned(),
            last_checked_at: None,
            last_error: String::new(),
        }
    }
}

/// Why a check or fetch failed.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    /// The request was refused or failed.
    #[error("{0}")]
    Net(#[from] NetError),
    /// The server answered with a failure status.
    #[error("the server answered {0}")]
    Status(u16),
    /// A selector failed.
    #[error("{0}")]
    Selector(String),
    /// A selected value is unusable.
    #[error("{0}")]
    Value(String),
    /// The downloaded file does not match the published hash.
    #[error("the downloaded file does not match the published hash")]
    HashMismatch,
    /// Storing the file failed.
    #[error("{0}")]
    Store(#[from] StoreError),
    /// The stored setup cannot be read.
    #[error("the version check setup is invalid: {0}")]
    Setup(String),
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, ToSchema)]
pub struct CheckReport {
    /// The selected version.
    #[schema(required = true)]
    pub version: Option<String>,
    /// URL of the second request, when `follow` is set.
    #[schema(required = true)]
    pub follow_url: Option<String>,
    /// The selected download URL.
    #[schema(required = true)]
    pub download_url: Option<String>,
    /// The selected hash, lowercase hex.
    #[schema(required = true)]
    pub hash: Option<String>,
    /// What went wrong, one entry per failed step or selector.
    pub errors: Vec<String>,
}

/// A successful check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The newest version.
    pub version: String,
    /// Where to download it, when selected.
    pub download_url: Option<String>,
    /// The published hash of the download, when selected.
    pub hash: Option<String>,
}

impl CheckReport {
    /// The report as a result: the version, and the download when all its parts were
    /// selected; an error when anything failed.
    pub fn into_found(self) -> Result<Found, CheckError> {
        if let Some(first) = self.errors.first() {
            return Err(CheckError::Value(first.clone()));
        }
        let version = self
            .version
            .ok_or_else(|| CheckError::Value("no version was selected".into()))?;
        Ok(Found {
            version,
            download_url: self.download_url,
            hash: self.hash,
        })
    }
}

/// Runs checks and downloads through the guarded client.
#[derive(Debug, Clone)]
pub struct Fetcher {
    builder: NetClientBuilder,
    allow: SharedAllowlist,
}

impl Default for Fetcher {
    fn default() -> Self {
        let allow = SharedAllowlist::default();
        Self {
            builder: NetClientBuilder::new(allow.clone()),
            allow,
        }
    }
}

impl Fetcher {
    /// A fetcher on the system resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// A fetcher on `builder`, which must vet against `allow`; tests use it to resolve names
    /// through a stub.
    pub fn with_builder(builder: NetClientBuilder, allow: SharedAllowlist) -> Self {
        Self { builder, allow }
    }

    /// Bring the allowlist up to date from `net.allowed_private_hosts`.
    pub fn sync(&self, settings: Option<&Settings>) {
        let entries: Vec<String> = settings
            .and_then(|s| s.get::<Vec<String>>(ALLOWED_PRIVATE_HOSTS).ok())
            .unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allow.get() != list {
            self.allow.set(list);
        }
    }

    fn client(&self, hosts: &[String], timeout: Duration) -> Result<NetClient, NetError> {
        self.builder
            .clone()
            .caller_hosts(CallerHosts::new(hosts))
            .max_redirects(MAX_REDIRECTS)
            .timeout(timeout)
            .build()
    }

    async fn get(client: &NetClient, url: &str) -> Result<Body, CheckError> {
        let reply = client.get(url)?.send(MAX_RESPONSE_BYTES).await?;
        if !reply.status.is_success() {
            return Err(CheckError::Status(reply.status.as_u16()));
        }
        Ok(Body::new(&reply.body))
    }

    /// Run the check and report every selector's outcome; nothing is stored.
    pub async fn evaluate(&self, setup: &CheckSetup) -> CheckReport {
        let mut report = CheckReport::default();
        let config = &setup.config;
        let client = match self.client(&setup.allowed_download_hosts, CHECK_TIMEOUT) {
            Ok(client) => client,
            Err(error) => {
                report.errors.push(error.to_string());
                return report;
            }
        };
        let first = match Self::get(&client, &config.url).await {
            Ok(body) => body,
            Err(error) => {
                report.errors.push(format!("request: {error}"));
                return report;
            }
        };
        let pick =
            |name: &str, text: &str, body: &Body, errors: &mut Vec<String>| match Selector::parse(
                text,
            )
            .and_then(|s| s.select(body))
            {
                Ok(value) => Some(value),
                Err(error) => {
                    errors.push(format!("{name}: {error}"));
                    None
                }
            };
        report.version = pick(
            "version_selector",
            &config.version_selector,
            &first,
            &mut report.errors,
        )
        .and_then(|raw| match clean_version(&raw) {
            Ok(version) => Some(version),
            Err(error) => {
                report.errors.push(format!("version_selector: {error}"));
                None
            }
        });
        let second = match (&config.follow, &report.version) {
            (Some(follow), Some(version)) => {
                let selector = follow.url_selector.replace(VERSION_TOKEN, version);
                let Some(url) = pick("follow.url_selector", &selector, &first, &mut report.errors)
                else {
                    return report;
                };
                report.follow_url = Some(url.clone());
                match Self::get(&client, &url).await {
                    Ok(body) => body,
                    Err(error) => {
                        report.errors.push(format!("follow request: {error}"));
                        return report;
                    }
                }
            }
            (Some(_), None) => return report,
            (None, _) => first,
        };
        if let Some(text) = &config.download_url_selector {
            report.download_url = pick("download_url_selector", text, &second, &mut report.errors);
        }
        if let Some(text) = &config.hash_selector {
            let hash = pick("hash_selector", text, &second, &mut report.errors)
                .map(|h| h.to_ascii_lowercase());
            report.hash = match hash {
                Some(h)
                    if h.len() == config.hash_algo.hex_len()
                        && h.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    Some(h)
                }
                Some(_) => {
                    report.errors.push(format!(
                        "hash_selector: not a {} digest",
                        match config.hash_algo {
                            HashAlgo::Sha1 => "SHA-1",
                            HashAlgo::Sha256 => "SHA-256",
                        }
                    ));
                    None
                }
                None => None,
            };
        }
        report
    }

    /// Download `found.download_url` into `store`, verify the published hash and return the
    /// stored file's properties. The file is placed under `game_id`/`file_id`.
    pub async fn fetch(
        &self,
        setup: &CheckSetup,
        found: &Found,
        store: &FileStore,
        cap: u64,
        ids: (&str, &str),
    ) -> Result<super::files::Stored, CheckError> {
        let (Some(url), Some(hash)) = (&found.download_url, &found.hash) else {
            return Err(CheckError::Value(
                "the check selected no download URL or hash".into(),
            ));
        };
        let client = self.client(&setup.allowed_download_hosts, FETCH_TIMEOUT)?;
        let mut stream = client.get(url)?.stream().await?;
        if !stream.status.is_success() {
            return Err(CheckError::Status(stream.status.as_u16()));
        }
        let mut incoming = store.begin(cap).await?.track_sha1();
        while let Some(chunk) = stream.chunk().await? {
            incoming.write(&chunk).await?;
        }
        if incoming.digest(setup.config.hash_algo).as_deref() != Some(hash.as_str()) {
            return Err(CheckError::HashMismatch);
        }
        Ok(incoming.finish(ids.0, ids.1).await?)
    }
}

/// The version source of manual games with a URL check.
#[derive(Debug, Clone)]
pub struct ManualUrlSource {
    db: Db,
    fetcher: Fetcher,
    settings: Option<Arc<Settings>>,
}

impl ManualUrlSource {
    /// The source over `db`.
    pub fn new(db: Db, fetcher: Fetcher, settings: Option<Arc<Settings>>) -> Self {
        Self {
            db,
            fetcher,
            settings,
        }
    }

    /// Run the stored check of `game_id`; `None` when it has none or it is disabled.
    pub async fn lookup(&self, game_id: &str) -> Result<Option<(CheckSetup, Found)>, CheckError> {
        let row = SqlGameFileRepo::new(self.db.clone())
            .check(game_id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        let Some(row) = row.filter(|r| r.enabled) else {
            return Ok(None);
        };
        let setup = CheckSetup::from_row(&row).map_err(CheckError::Setup)?;
        self.fetcher.sync(self.settings.as_deref());
        let found = self.fetcher.evaluate(&setup).await.into_found()?;
        Ok(Some((setup, found)))
    }
}

impl VersionSource for ManualUrlSource {
    fn check<'a>(&'a self, game: &'a GameRow) -> CheckFuture<'a> {
        Box::pin(async move {
            match self.lookup(&game.id).await {
                Ok(found) => Ok(found.map(|(_, found)| VersionInfo {
                    version: found.version,
                    build_id: String::new(),
                    notes: String::new(),
                })),
                Err(error) => Err(SourceError::Check(error.to_string())),
            }
        })
    }
}

fn short(text: &str) -> String {
    text.chars().take(MAX_ERROR_LEN).collect()
}

/// Hourly check of every game that opted in.
pub struct VersionCheckJob {
    db: Db,
    settings: Option<Arc<Settings>>,
    events: Option<Arc<EventBus>>,
    store: FileStore,
    fetcher: Fetcher,
}

impl VersionCheckJob {
    /// The job over the dependencies of the scheduler.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            events: deps.events.clone(),
            store: FileStore::new(&deps.config.paths.data_dir),
            fetcher: Fetcher::new(),
        }
    }

    fn max_upload(&self) -> u64 {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<i64>(super::MAX_UPLOAD_SETTING).ok())
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(super::files::DEFAULT_MAX_UPLOAD_BYTES.unsigned_abs())
    }

    async fn record(&self, game_id: &str, error: &str) {
        let repo = SqlGameFileRepo::new(self.db.clone());
        let (id, at, error) = (game_id.to_owned(), timestamp(now()), short(error));
        let result = self
            .db
            .tx(move |tx| Box::pin(async move { repo.record_check_in(tx, &id, &at, &error).await }))
            .await;
        if let Err(error) = result {
            tracing::warn!(%error, game = game_id, "cannot record a version check outcome");
        }
    }

    async fn notify(&self, row: &VersionCheckRow, game: &GameRow, version: &str) {
        let (Some(user), Some(events)) = (&row.configured_by, &self.events) else {
            return;
        };
        let note = NewNotification::new(
            user.clone(),
            NotificationLevel::Info,
            format!("{} {version} is available", game.name),
        )
        .link(format!("/games/{}", game.id));
        if let Err(error) = Notifier::new(self.db.clone(), Arc::clone(events))
            .notify(note)
            .await
        {
            tracing::warn!(%error, game = %game.id, "cannot notify about a new game version");
        }
    }

    /// Download the artifact of `found` unless a file of that version exists; it becomes the
    /// current file.
    async fn auto_fetch(
        &self,
        setup: &CheckSetup,
        found: &Found,
        game: &GameRow,
    ) -> Result<bool, CheckError> {
        let files = SqlGameFileRepo::new(self.db.clone());
        let existing = files
            .list(&game.id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        if existing.iter().any(|f| f.version == found.version) {
            return Ok(false);
        }
        let file_id = new_id();
        let stored = self
            .fetcher
            .fetch(
                setup,
                found,
                &self.store,
                self.max_upload(),
                (&game.id, &file_id),
            )
            .await?;
        let name = found
            .download_url
            .as_deref()
            .and_then(|u| Url::parse(u).ok())
            .and_then(|u| {
                u.path_segments()
                    .and_then(|mut s| s.next_back().map(str::to_owned))
            })
            .unwrap_or_default();
        let filename = clean_filename(&name);
        let row = GameFileRow {
            id: file_id.clone(),
            game_id: game.id.clone(),
            version: found.version.clone(),
            format: FileFormat::from_filename(&filename).as_str().to_owned(),
            filename,
            size: i64::try_from(stored.size).unwrap_or(i64::MAX),
            sha256: stored.sha256,
            storage_path: stored.storage_path,
            uploaded_by: None,
            created_at: timestamp(now()),
            is_current: false,
            notes: "Fetched by the version check".into(),
        };
        let (repo, game_id) = (files, game.id.clone());
        let write = row.clone();
        let result = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.create_in(tx, &write).await?;
                    repo.set_current_in(tx, &game_id, &write.id).await
                })
            })
            .await;
        if let Err(error) = result {
            let _ = self.store.remove(&game.id, &file_id).await;
            return Err(CheckError::Setup(error.to_string()));
        }
        Ok(true)
    }

    /// Check one game; returns whether a new version was recorded.
    async fn check_one(&self, row: &VersionCheckRow) -> Result<bool, CheckError> {
        let games = SqlGameRepo::new(self.db.clone());
        let game = games
            .get(&row.game_id)
            .await
            .map_err(|e| CheckError::Setup(e.to_string()))?;
        if game.source_kind != "manual" {
            return Ok(false);
        }
        let setup = CheckSetup::from_row(row).map_err(CheckError::Setup)?;
        self.fetcher.sync(self.settings.as_deref());
        let found = self.fetcher.evaluate(&setup).await.into_found()?;
        let is_new = found.version != game.latest_version;
        if is_new {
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
            self.db
                .tx(move |tx| Box::pin(async move { games.record_version_in(tx, &version).await }))
                .await
                .map_err(|e| CheckError::Setup(e.to_string()))?;
            self.notify(row, &game, &found.version).await;
        }
        if setup.auto_fetch {
            self.auto_fetch(&setup, &found, &game).await?;
        }
        Ok(is_new)
    }
}

impl Job for VersionCheckJob {
    fn name(&self) -> &'static str {
        "manual.version_check"
    }

    fn description(&self) -> &'static str {
        "Check the upstream version of manual games that have a version check enabled"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(INTERVAL)
    }

    fn timeout(&self) -> Duration {
        Duration::from_hours(2)
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let rows = SqlGameFileRepo::new(self.db.clone())
                .enabled_checks()
                .await?;
            let (mut checked, mut new, mut failed) = (0_u32, 0_u32, 0_u32);
            for row in &rows {
                if ctx.cancel.is_cancelled() {
                    break;
                }
                checked += 1;
                match self.check_one(row).await {
                    Ok(is_new) => {
                        new += u32::from(is_new);
                        self.record(&row.game_id, "").await;
                    }
                    Err(error) => {
                        failed += 1;
                        tracing::info!(game = %row.game_id, %error, "version check failed");
                        self.record(&row.game_id, &error.to_string()).await;
                    }
                }
            }
            Ok(JobReport::new(format!(
                "{checked} checked, {new} new versions, {failed} failed"
            )))
        })
    }
}
