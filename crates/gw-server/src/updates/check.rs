//! The update check: every 12 hours (job `updates.check`) the server fetches the signed
//! release manifest and its `.minisig2` through the SSRF-guarded client and verifies them
//! against the trust state in the helper's published status. Nothing else is sent: no
//! telemetry, no install id, just the GETs of those two files.
//!
//! Release builds ask a default address and, only when that gives no answer at all, a fallback
//! address. An answer that is refused is final. An address set in `updates.manifest_url` is the
//! only one asked. The reasoning per case is in docs/dev/security.md.
//!
//! The verified manifest and signature are cached in `update-check.json` in the data dir,
//! so the apply path re-verifies the exact bytes the admin saw and the `release` Woven update
//! source can read the latest Woven release from them. With `updates.check_enabled` off no
//! request is made at all.
//!
//! A newer version notifies the holders of `system.update` once per version (event type
//! `update_available`, so channel and email preferences apply). A manifest that fails
//! verification offers nothing and alerts the same accounts in-app.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gw_common::net::{HostAllowlist, NetClientBuilder, NetError, SharedAllowlist, Url};
use gw_protocol::browser::NotificationLevel;
use gw_update::verify::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, SignatureError};
use gw_update::{KeyId, Manifest, Purpose, TrustState, Verified, VerifyError, Version};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::jobs::{Job, JobContext, JobDeps, JobFuture, JobReport, Schedule};
use crate::settings::{Settings, Source};

/// File name of the cache in the data dir.
pub const CACHE_FILE: &str = "update-check.json";
/// How often the check runs.
pub const INTERVAL: Duration = Duration::from_hours(12);
/// Time limit of one fetch.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// Time limit of one fetch from the default address while a fallback can answer instead; short
/// enough that "Check now" gets the fallback's answer within the request timeout.
const DEFAULT_ADDRESS_TIMEOUT: Duration = Duration::from_secs(10);
/// Re-send the same verification alert at most this often.
const ALERT_EVERY_SECS: i64 = 24 * 3600;

/// The latest release a verified manifest describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LatestRelease {
    /// Version.
    pub version: String,
    /// Release time, RFC 3339; informational only.
    pub released_at: String,
    /// Release notes.
    #[schema(required = true)]
    pub notes_url: Option<String>,
}

impl LatestRelease {
    fn of(manifest: &Manifest) -> Self {
        Self {
            version: manifest.version().to_string(),
            released_at: manifest.released_at().to_string(),
            notes_url: manifest.notes_url().map(str::to_owned),
        }
    }
}

/// Which of the addresses of the update check this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSourceKind {
    /// The address built into this release.
    Default,
    /// The second built-in address, asked only when the default one gave no answer.
    Fallback,
    /// The address in `updates.manifest_url`.
    Setting,
}

/// An address of the update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UpdateSource {
    /// Which address it is.
    pub kind: UpdateSourceKind,
    /// The URL of the manifest.
    pub url: String,
}

impl UpdateSource {
    fn new(kind: UpdateSourceKind, url: String) -> Self {
        Self { kind, url }
    }
}

/// What the last check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCheckResult {
    /// `updates.check_enabled` is off.
    Disabled,
    /// No manifest URL is set.
    NotConfigured,
    /// The latest release is not newer than this one.
    UpToDate,
    /// A newer release is available.
    Available,
    /// The answer was refused: the manifest or its signature failed verification, a file was
    /// too large or the address led to a forbidden destination.
    Refused,
    /// No address gave an answer.
    Failed,
}

/// `update-check.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckCache {
    /// When the last check finished.
    #[serde(default)]
    pub checked_at: Option<String>,
    /// What it found.
    #[serde(default)]
    pub result: Option<UpdateCheckResult>,
    /// Why it failed or was refused.
    #[serde(default)]
    pub error: Option<String>,
    /// The address whose answer decided the result; `None` when there was no answer.
    #[serde(default)]
    pub source: Option<UpdateSource>,
    /// Why the default address gave no answer, when the fallback decided the result.
    #[serde(default)]
    pub fallback_reason: Option<String>,
    /// The latest release seen in a manifest whose signature verified.
    #[serde(default)]
    pub latest: Option<LatestRelease>,
    /// The key that signed the manifest of `latest`.
    #[serde(default)]
    pub latest_signer: Option<KeyId>,
    /// The verified manifest bytes, as text.
    #[serde(default)]
    pub manifest: Option<String>,
    /// Its signature, as text.
    #[serde(default)]
    pub signature: Option<String>,
    /// The version admins were last told about.
    #[serde(default)]
    pub notified_version: Option<String>,
    /// The last verification alert and when it was sent.
    #[serde(default)]
    pub alerted: Option<(String, i64)>,
}

impl CheckCache {
    /// Reads the cache; an unreadable file is an empty cache.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn store(&self, path: &Path) {
        let Some(dir) = path.parent() else {
            return;
        };
        let result = serde_json::to_vec_pretty(self)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                let confined =
                    gw_common::paths::Confined::open_root(dir).map_err(|e| e.to_string())?;
                gw_common::atomic::write(&confined, CACHE_FILE, &bytes).map_err(|e| e.to_string())
            });
        if let Err(error) = result {
            tracing::warn!(%error, "cannot save the update check cache");
        }
    }

    /// The cached manifest verified again against `trust` for installing over `installed`.
    pub fn verified(
        &self,
        installed: &Version,
        trust: &TrustState,
    ) -> Option<Result<Verified<Manifest>, VerifyError>> {
        let manifest = self.manifest.as_ref()?;
        let signature = self.signature.as_ref()?;
        Some(gw_update::verify(
            manifest.as_bytes(),
            signature.as_bytes(),
            installed,
            trust,
            Purpose::ServerSelfUpdate,
        ))
    }
}

/// What one check found, for the caller to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// Nothing was fetched.
    Skipped(UpdateCheckResult),
    /// The latest release is not newer.
    UpToDate,
    /// A newer release is available; `new` when admins were not told about it yet.
    Available {
        /// The release.
        release: LatestRelease,
        /// First time this version was seen.
        new: bool,
    },
    /// The answer was refused; `alert` when admins should be told.
    Refused {
        /// Why.
        error: String,
        /// Whether to alert now.
        alert: bool,
    },
    /// No address gave an answer.
    Failed(String),
}

/// What one check did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    /// What it found.
    pub checked: Checked,
    /// The address whose answer decided the result; `None` when there was no answer.
    pub source: Option<UpdateSource>,
    /// Why the default address gave no answer, when the fallback decided the result.
    pub fallback_reason: Option<String>,
}

impl CheckRun {
    fn unanswered(checked: Checked) -> Self {
        Self {
            checked,
            source: None,
            fallback_reason: None,
        }
    }
}

/// Why an address supplied no verified manifest. Only [`Miss::NoAnswer`] may lead to the
/// fallback; everything new belongs in [`Miss::Refused`] until it is shown to be no more than
/// an attacker gets by blocking the connection.
#[derive(Debug)]
enum Miss {
    /// No connection, a transfer that broke off, a timeout or an HTTP error status.
    NoAnswer(String),
    /// An answer that a security rule turned down.
    Refused(String),
}

impl Miss {
    fn of(url: &str, error: &NetError) -> Self {
        let text = format!("{url}: {error}");
        match error {
            NetError::Timeout | NetError::Transport(_) | NetError::Setup(_) => Self::NoAnswer(text),
            NetError::Blocked(_) => Self::Refused(format!(
                "{text}. If the host is public, a DNS filter is the usual cause: allow it there, \
                 or set updates.manifest_url to an address that works"
            )),
            NetError::TooLarge(_) | NetError::InvalidUrl => Self::Refused(text),
        }
    }
}

/// A manifest whose signature, schema and scope passed, with the bytes they passed for.
struct Signed {
    manifest: Vec<u8>,
    signature: Vec<u8>,
    release: LatestRelease,
    version: Version,
    signer: KeyId,
}

/// Fetches and verifies the manifest.
#[derive(Debug, Clone)]
pub struct UpdateChecker {
    builder: NetClientBuilder,
    allow: SharedAllowlist,
    settings: Option<Arc<Settings>>,
    cache_path: PathBuf,
    default_url: String,
    fallback_url: String,
    default_timeout: Duration,
    follow_settings: bool,
}

impl UpdateChecker {
    /// A checker on the SSRF-guarded system client.
    pub fn new(settings: Option<Arc<Settings>>, cache_path: PathBuf) -> Self {
        let allow = SharedAllowlist::default();
        let mut checker = Self::with_builder(
            NetClientBuilder::new(allow.clone()),
            allow,
            settings,
            cache_path,
        );
        checker.follow_settings = true;
        checker
    }

    /// A checker on `builder`, which must vet against `allow` and keeps it as given (no
    /// `net.allowed_private_hosts` sync); tests use it to reach a local server.
    pub fn with_builder(
        builder: NetClientBuilder,
        allow: SharedAllowlist,
        settings: Option<Arc<Settings>>,
        cache_path: PathBuf,
    ) -> Self {
        Self {
            builder,
            allow,
            settings,
            cache_path,
            default_url: super::default_manifest_url().to_owned(),
            fallback_url: super::fallback_manifest_url().to_owned(),
            default_timeout: DEFAULT_ADDRESS_TIMEOUT,
            follow_settings: false,
        }
    }

    /// Use these addresses instead of the ones built in; an empty `fallback` is none. Tests use
    /// it for plain-HTTP local servers.
    #[must_use]
    pub fn with_addresses(
        mut self,
        default: impl Into<String>,
        fallback: impl Into<String>,
    ) -> Self {
        self.default_url = default.into();
        self.fallback_url = fallback.into();
        self
    }

    /// Give the default address `limit` per file before the fallback is asked.
    #[must_use]
    pub fn with_default_timeout(mut self, limit: Duration) -> Self {
        self.default_timeout = limit;
        self
    }

    /// Whether the check is on.
    pub fn enabled(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<bool>(super::CHECK_ENABLED).ok())
            .unwrap_or(true)
    }

    /// The address to ask and the fallback for it. A value an administrator set, an empty one
    /// included, is the only address, even when it equals the default.
    pub fn sources(&self) -> (UpdateSource, Option<UpdateSource>) {
        // One view holds the value and where it comes from, so a change in between cannot pair
        // a value from the settings with the fallback of the default.
        let set = self.settings.as_ref().and_then(|settings| {
            settings
                .views()
                .into_iter()
                .find(|view| view.key == super::MANIFEST_URL && view.source != Source::Default)
        });
        if let Some(view) = set {
            let url = view.value.as_str().unwrap_or_default().to_owned();
            return (UpdateSource::new(UpdateSourceKind::Setting, url), None);
        }
        let fallback = Some(&self.fallback_url)
            .filter(|url| !url.is_empty() && **url != self.default_url)
            .map(|url| UpdateSource::new(UpdateSourceKind::Fallback, url.clone()));
        let default = UpdateSource::new(UpdateSourceKind::Default, self.default_url.clone());
        (default, fallback)
    }

    /// What an administrator can do when a release file at `url` cannot be downloaded. The files
    /// of one update always come from the addresses in its own manifest.
    pub fn download_advice(&self, url: &str) -> String {
        let host = host_of(url);
        match self.sources() {
            (default, Some(fallback)) if host_of(&fallback.url) == host => format!(
                "Try again later, or run the update check again: it asks {} first, and an update found there downloads from there",
                host_of(&default.url)
            ),
            (_, Some(fallback)) => format!(
                "Try again later. If {host} stays out of reach, set updates.manifest_url to {}, run the update check again and update from there, then reset the setting",
                fallback.url
            ),
            (_, None) => "Try again later, or set updates.manifest_url to a release manifest on a host this server can reach and run the update check again".into(),
        }
    }

    /// The cache.
    pub fn cached(&self) -> CheckCache {
        CheckCache::load(&self.cache_path)
    }

    fn sync_allowlist(&self) {
        let Some(settings) = self.settings.as_ref().filter(|_| self.follow_settings) else {
            return;
        };
        let entries: Vec<String> = settings
            .get::<Vec<String>>(crate::auth::oidc::ALLOWED_PRIVATE_HOSTS)
            .unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allow.get() != list {
            self.allow.set(list);
        }
    }

    async fn fetch(&self, url: &str, cap: usize, limit: Duration) -> Result<Vec<u8>, Miss> {
        let miss = |error: NetError| Miss::of(url, &error);
        let client = self.builder.clone().timeout(limit).build().map_err(miss)?;
        let mut response = client
            .get(url)
            .map_err(miss)?
            .stream()
            .await
            .map_err(miss)?;
        // Before the size limit: the length of an error page says nothing about the file.
        if !response.status.is_success() {
            let status = response.status.as_u16();
            return Err(Miss::NoAnswer(format!("{url} answered {status}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(miss)? {
            if body.len() + chunk.len() > cap {
                return Err(miss(NetError::TooLarge(cap)));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// The manifest at `url` and its signature. Neither counts without the other.
    async fn fetch_pair(&self, url: &str, limit: Duration) -> Result<(Vec<u8>, Vec<u8>), Miss> {
        let manifest = self.fetch(url, MAX_MANIFEST_BYTES, limit).await?;
        let signature = self
            .fetch(&format!("{url}.minisig2"), MAX_SIGNATURE_BYTES, limit)
            .await?;
        Ok((manifest, signature))
    }

    /// The signed manifest at `url`. A signature that does not match the manifest is fetched
    /// again once, both files together, before the manifest is refused.
    async fn fetch_signed(
        &self,
        url: &str,
        limit: Duration,
        trust: &TrustState,
    ) -> Result<Signed, Miss> {
        let display = |manifest: &[u8], signature: &[u8]| {
            gw_update::verify_for_display(manifest, signature, trust, Purpose::ServerSelfUpdate)
        };
        let (mut manifest, mut signature) = self.fetch_pair(url, limit).await?;
        let mut shown = display(&manifest, &signature);
        // A release published between the two requests pairs one release's manifest with the
        // next one's signature. A second fetch that brings nothing leaves the mismatch standing,
        // so cutting the connection cannot turn a refusal into "no answer".
        if matches!(shown, Err(VerifyError::Signature(SignatureError::Invalid)))
            && let Ok(pair) = self.fetch_pair(url, limit).await
        {
            (manifest, signature) = pair;
            shown = display(&manifest, &signature);
        }
        let shown = shown.map_err(|error| Miss::Refused(error.to_string()))?;
        Ok(Signed {
            release: LatestRelease::of(shown.get()),
            version: shown.get().version().clone(),
            signer: shown.signer(),
            manifest,
            signature,
        })
    }

    /// One check against `trust` for this server's `installed` version. Makes no request when
    /// the check is off or no URL is set. The fallback is asked only when the default address
    /// gave no answer; a refusal is final.
    pub async fn check(&self, installed: &Version, trust: &TrustState) -> CheckRun {
        if !self.enabled() {
            return CheckRun::unanswered(Checked::Skipped(UpdateCheckResult::Disabled));
        }
        let (first, fallback) = self.sources();
        if first.url.is_empty() {
            let run = CheckRun::unanswered(Checked::Skipped(UpdateCheckResult::NotConfigured));
            self.record(&run, |c| {
                c.result = Some(UpdateCheckResult::NotConfigured);
                c.error = None;
            });
            return run;
        }
        self.sync_allowlist();
        let limit = if fallback.is_some() {
            self.default_timeout
        } else {
            FETCH_TIMEOUT
        };
        let reason = match self.fetch_signed(&first.url, limit, trust).await {
            Err(Miss::NoAnswer(reason)) => reason,
            Err(Miss::Refused(error)) => {
                return self.decide(&first, None, Err(error), installed, trust);
            }
            Ok(signed) => return self.decide(&first, None, Ok(signed), installed, trust),
        };
        let Some(fallback) = fallback else {
            return self.failed(reason);
        };
        tracing::warn!(
            %reason,
            fallback = %fallback.url,
            "the default update address gave no answer; asking the fallback"
        );
        match self.fetch_signed(&fallback.url, FETCH_TIMEOUT, trust).await {
            Err(Miss::NoAnswer(second)) => self.failed(format!(
                "{reason}; the fallback gave no answer either: {second}"
            )),
            Err(Miss::Refused(error)) => {
                self.decide(&fallback, Some(&reason), Err(error), installed, trust)
            }
            Ok(signed) => self.decide(&fallback, Some(&reason), Ok(signed), installed, trust),
        }
    }

    /// Applies the version policy to the answer of `source` and records the result.
    fn decide(
        &self,
        source: &UpdateSource,
        fallback_reason: Option<&str>,
        answer: Result<Signed, String>,
        installed: &Version,
        trust: &TrustState,
    ) -> CheckRun {
        let run = |checked| CheckRun {
            checked,
            source: Some(source.clone()),
            fallback_reason: fallback_reason.map(str::to_owned),
        };
        let signed = match answer {
            Ok(signed) => signed,
            Err(error) => return self.refused(&error, run),
        };
        // First, so a fallback that is behind cannot pass for "up to date".
        let verdict = self
            .not_behind_the_default(source, &signed.version, trust)
            .and_then(|()| {
                gw_update::verify(
                    &signed.manifest,
                    &signed.signature,
                    installed,
                    trust,
                    Purpose::ServerSelfUpdate,
                )
            });
        match verdict {
            Ok(_) => self.available(signed, run),
            Err(VerifyError::NotNewer { .. }) => {
                let run = run(Checked::UpToDate);
                self.record(&run, |c| {
                    c.result = Some(UpdateCheckResult::UpToDate);
                    c.error = None;
                    c.latest = Some(signed.release);
                    c.latest_signer = Some(signed.signer);
                    c.manifest = None;
                    c.signature = None;
                });
                run
            }
            Err(error) => self.refused(&error.to_string(), run),
        }
    }

    /// Releases reach the fallback before the default address, so a fallback that offers less
    /// than a check has already verified is stale or replayed. Without this, blocking the
    /// default address could swap a known release for an older one. A release signed by a key
    /// that has been revoked since does not count, so a stolen key cannot lock the fallback out.
    fn not_behind_the_default(
        &self,
        source: &UpdateSource,
        version: &Version,
        trust: &TrustState,
    ) -> Result<(), VerifyError> {
        if source.kind != UpdateSourceKind::Fallback {
            return Ok(());
        }
        let cache = self.cached();
        let known = cache
            .latest
            .filter(|_| cache.latest_signer.is_none_or(|key| !trust.is_revoked(key)))
            .and_then(|latest| Version::parse(&latest.version).ok());
        match known {
            Some(known) if version.cmp_precedence(&known).is_lt() => Err(VerifyError::Replay {
                version: version.clone(),
                highest_seen: known,
            }),
            _ => Ok(()),
        }
    }

    fn available(&self, signed: Signed, run: impl Fn(Checked) -> CheckRun) -> CheckRun {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let release = signed.release;
        let new = self.cached().notified_version.as_deref() != Some(release.version.as_str());
        let run = run(Checked::Available {
            release: release.clone(),
            new,
        });
        self.record(&run, |c| {
            c.result = Some(UpdateCheckResult::Available);
            c.error = None;
            c.notified_version = Some(release.version.clone());
            c.latest = Some(release);
            c.latest_signer = Some(signed.signer);
            c.manifest = Some(text(&signed.manifest));
            c.signature = Some(text(&signed.signature));
        });
        run
    }

    fn failed(&self, error: String) -> CheckRun {
        tracing::warn!(%error, "the update check got no answer");
        let run = CheckRun::unanswered(Checked::Failed(error.clone()));
        self.record(&run, |c| {
            c.result = Some(UpdateCheckResult::Failed);
            c.error = Some(error);
        });
        run
    }

    fn refused(&self, error: &str, run: impl Fn(Checked) -> CheckRun) -> CheckRun {
        let now = Timestamp::now().as_second();
        let alert = self
            .cached()
            .alerted
            .is_none_or(|(last, at)| last != error || now - at >= ALERT_EVERY_SECS);
        let run = run(Checked::Refused {
            error: error.to_owned(),
            alert,
        });
        self.record(&run, |c| {
            c.result = Some(UpdateCheckResult::Refused);
            c.error = Some(error.to_owned());
            c.manifest = None;
            c.signature = None;
            if alert {
                c.alerted = Some((error.to_owned(), now));
            }
        });
        let source = run.source.as_ref().map(|s| s.url.as_str());
        tracing::warn!(%error, source, "the update manifest was refused");
        run
    }

    fn record(&self, run: &CheckRun, f: impl FnOnce(&mut CheckCache)) {
        let mut cache = self.cached();
        f(&mut cache);
        if let Some(source) = &run.source {
            tracing::info!(source = %source.url, result = ?cache.result, "the update check was answered");
        }
        cache.source.clone_from(&run.source);
        cache.fallback_reason.clone_from(&run.fallback_reason);
        cache.checked_at = Some(Timestamp::now().to_string());
        cache.store(&self.cache_path);
    }
}

/// The host of `url`, for messages.
pub(crate) fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

/// The `updates.check` job.
pub struct UpdateCheckJob {
    updates: Option<Arc<super::UpdateService>>,
}

impl UpdateCheckJob {
    /// The job over the update service in `deps`, if the server runs one.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            updates: deps.updates.clone(),
        }
    }
}

impl Job for UpdateCheckJob {
    fn name(&self) -> &'static str {
        "updates.check"
    }

    fn description(&self) -> &'static str {
        "Look for a new Gameweaver release (signed manifest only); off with updates.check_enabled"
    }

    fn schedule(&self) -> Schedule {
        Schedule::Interval(INTERVAL)
    }

    fn run<'a>(&'a self, _ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            let Some(updates) = &self.updates else {
                return Ok(JobReport::new("self-update is not running"));
            };
            Ok(JobReport::new(updates.run_check().await))
        })
    }
}

/// The level of the alert for a refused manifest.
pub const REFUSED_LEVEL: NotificationLevel = NotificationLevel::Error;
