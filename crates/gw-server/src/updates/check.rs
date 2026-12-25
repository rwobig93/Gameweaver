//! The update check: every 12 hours (job `updates.check`) the server fetches the signed
//! release manifest and its `.minisig2` from `updates.manifest_url` through the SSRF-guarded
//! client and verifies them against the trust state in the helper's published status.
//! Nothing else is sent: no telemetry, no install id, just the two GETs.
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

use gw_common::net::{HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_protocol::browser::NotificationLevel;
use gw_update::verify::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, SignatureError};
use gw_update::{Manifest, Purpose, TrustState, Verified, VerifyError, Version};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::jobs::{Job, JobContext, JobDeps, JobFuture, JobReport, Schedule};
use crate::settings::Settings;

/// File name of the cache in the data dir.
pub const CACHE_FILE: &str = "update-check.json";
/// How often the check runs.
pub const INTERVAL: Duration = Duration::from_hours(12);
/// Time limit of one fetch.
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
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
    /// The manifest or its signature failed verification.
    Refused,
    /// The manifest could not be fetched.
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
    /// The latest release seen in a manifest whose signature verified.
    #[serde(default)]
    pub latest: Option<LatestRelease>,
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

/// What one check did, for the caller to act on.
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
    /// Verification failed; `alert` when admins should be told.
    Refused {
        /// Why.
        error: String,
        /// Whether to alert now.
        alert: bool,
    },
    /// The fetch failed.
    Failed(String),
}

/// Fetches and verifies the manifest.
#[derive(Debug, Clone)]
pub struct UpdateChecker {
    builder: NetClientBuilder,
    allow: SharedAllowlist,
    settings: Option<Arc<Settings>>,
    cache_path: PathBuf,
    url: Option<String>,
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
            url: None,
            follow_settings: false,
        }
    }

    /// Use `url` instead of `updates.manifest_url`; tests use it for a plain-HTTP local server.
    #[must_use]
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Whether the check is on.
    pub fn enabled(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<bool>(super::CHECK_ENABLED).ok())
            .unwrap_or(true)
    }

    /// The configured manifest URL.
    pub fn url(&self) -> String {
        if let Some(url) = &self.url {
            return url.clone();
        }
        self.settings
            .as_ref()
            .and_then(|s| s.get::<String>(super::MANIFEST_URL).ok())
            .unwrap_or_else(|| super::default_manifest_url().to_owned())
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

    async fn fetch(&self, url: &str, cap: usize) -> Result<Vec<u8>, String> {
        let client = self
            .builder
            .clone()
            .timeout(FETCH_TIMEOUT)
            .build()
            .map_err(|e| e.to_string())?;
        let response = client
            .get(url)
            .map_err(|e| e.to_string())?
            .send(cap)
            .await
            .map_err(|e| e.to_string())?;
        if !response.status.is_success() {
            return Err(format!("{url} answered {}", response.status.as_u16()));
        }
        Ok(response.body)
    }

    /// The manifest at `url` and its signature.
    async fn fetch_signed(&self, url: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
        let manifest = self.fetch(url, MAX_MANIFEST_BYTES).await?;
        let signature = self
            .fetch(&format!("{url}.minisig2"), MAX_SIGNATURE_BYTES)
            .await?;
        Ok((manifest, signature))
    }

    /// One check against `trust` for this server's `installed` version. Makes no request when
    /// the check is off or no URL is set.
    pub async fn check(&self, installed: &Version, trust: &TrustState) -> Checked {
        if !self.enabled() {
            return Checked::Skipped(UpdateCheckResult::Disabled);
        }
        let url = self.url();
        if url.is_empty() {
            self.record(|c| {
                c.result = Some(UpdateCheckResult::NotConfigured);
                c.error = None;
            });
            return Checked::Skipped(UpdateCheckResult::NotConfigured);
        }
        self.check_url(&url, installed, trust).await
    }

    /// One check of the manifest at `url`. A signature that does not match the manifest is
    /// fetched again once, both files together, before the manifest is refused.
    pub async fn check_url(&self, url: &str, installed: &Version, trust: &TrustState) -> Checked {
        self.sync_allowlist();
        let (mut manifest, mut signature) = match self.fetch_signed(url).await {
            Ok(pair) => pair,
            Err(error) => {
                self.record(|c| {
                    c.result = Some(UpdateCheckResult::Failed);
                    c.error = Some(error.clone());
                });
                return Checked::Failed(error);
            }
        };
        let mut shown =
            gw_update::verify_for_display(&manifest, &signature, trust, Purpose::ServerSelfUpdate);
        // A release published between the two requests pairs one release's manifest with the
        // next one's signature. A failed second fetch leaves the mismatch standing, so cutting
        // the connection cannot turn a refusal into a mere fetch failure.
        if matches!(shown, Err(VerifyError::Signature(SignatureError::Invalid)))
            && let Ok(pair) = self.fetch_signed(url).await
        {
            (manifest, signature) = pair;
            shown = gw_update::verify_for_display(
                &manifest,
                &signature,
                trust,
                Purpose::ServerSelfUpdate,
            );
        }
        let shown = match shown {
            Ok(verified) => verified,
            Err(error) => return self.refused(&error.to_string()),
        };
        let release = LatestRelease::of(shown.get());
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        match gw_update::verify(
            &manifest,
            &signature,
            installed,
            trust,
            Purpose::ServerSelfUpdate,
        ) {
            Ok(_) => {
                let mut new = false;
                self.record(|c| {
                    c.result = Some(UpdateCheckResult::Available);
                    c.error = None;
                    c.latest = Some(release.clone());
                    c.manifest = Some(text(&manifest));
                    c.signature = Some(text(&signature));
                    if c.notified_version.as_deref() != Some(release.version.as_str()) {
                        c.notified_version = Some(release.version.clone());
                        new = true;
                    }
                });
                Checked::Available { release, new }
            }
            Err(VerifyError::NotNewer { .. }) => {
                self.record(|c| {
                    c.result = Some(UpdateCheckResult::UpToDate);
                    c.error = None;
                    c.latest = Some(release.clone());
                    c.manifest = None;
                    c.signature = None;
                });
                Checked::UpToDate
            }
            Err(error) => self.refused(&error.to_string()),
        }
    }

    fn refused(&self, error: &str) -> Checked {
        let now = Timestamp::now().as_second();
        let mut alert = false;
        self.record(|c| {
            c.result = Some(UpdateCheckResult::Refused);
            c.error = Some(error.to_owned());
            c.manifest = None;
            c.signature = None;
            let due = c
                .alerted
                .as_ref()
                .is_none_or(|(last, at)| last != error || now - at >= ALERT_EVERY_SECS);
            if due {
                c.alerted = Some((error.to_owned(), now));
                alert = true;
            }
        });
        tracing::warn!(%error, "the update manifest was refused");
        Checked::Refused {
            error: error.to_owned(),
            alert,
        }
    }

    fn record(&self, f: impl FnOnce(&mut CheckCache)) {
        let mut cache = self.cached();
        f(&mut cache);
        cache.checked_at = Some(Timestamp::now().to_string());
        cache.store(&self.cache_path);
    }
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
