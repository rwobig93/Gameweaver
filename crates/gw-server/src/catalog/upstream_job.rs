//! The optional upstream catalog: a daily job fetches the games that changed on another
//! instance or in a catalog repository, checks the signature when a key is configured and
//! imports them.
//!
//! The upstream URL is the base of the `changes` route (`<url>/changes?since=<time>`). A
//! detached minisign signature of the exact response body is read from
//! `<url>/changes.minisig?since=<time>`; legacy Ed25519 and SLH-DSA keys and signatures are
//! accepted and the trusted comment is verified. Without `catalog.upstream_minisign_pubkey`
//! nothing is verified, so an unsigned upstream is only as trustworthy as its TLS connection.
//! Imported definitions never keep free-form extra arguments.

use std::sync::Arc;
use std::time::Duration;

use gw_common::net::{
    CallerHosts, HostAllowlist, NetClientBuilder, NetError, SharedAllowlist, Url, encode_component,
};
use gw_db::Db;
use gw_db::repo::job_runs::{JobRunRepo, JobRunRow, SqlJobRunRepo, outcome};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo};
use gw_protocol::browser::NotificationLevel;
use minisign_verify::{Error, PublicKey, Signature};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::export::{
    DEFAULT_MAX_IMPORT_BYTES, ImportReport, Importer, MAX_IMPORT_SETTING, RawBundle, clip,
};
use super::images::GameImages;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::oidc::ALLOWED_PRIVATE_HOSTS;
use crate::auth::{AuthState, hex, sha256};
use crate::events::EventBus;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Audience, Job, JobContext, JobFuture, JobReport, Progress, Schedule};
use crate::notifications::{NewNotification, Notifier};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting holding the base URL of the upstream catalog.
pub const UPSTREAM_URL_SETTING: &str = "catalog.upstream_url";
/// Setting holding the minisign public key upstream bundles must be signed with.
pub const UPSTREAM_KEY_SETTING: &str = "catalog.upstream_minisign_pubkey";
/// Start of the message of every run that reached the upstream; the next run's window
/// starts at the latest such run.
const REPORT_PREFIX: &str = "upstream: ";
/// Start of the message of a run that held a new default profile back. It starts no window, so
/// the next run gets the same games again and applies them once nothing is in the way.
const HELD_PREFIX: &str = "held back ";
/// Start of the report of a run that left games out because somebody changed them while it ran. It
/// starts no window either, so the next run gets these games again.
const SKIPPED_PREFIX: &str = "some games changed meanwhile, ";
const FIRST_SINCE: &str = "1970-01-01T00:00:00.000Z";
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const JOB_TIMEOUT: Duration = Duration::from_mins(10);
/// An SLH-DSA signature file is about 10.6 KB.
const SIGNATURE_CAP: usize = 16 * 1024;
const MAX_URL: usize = 512;
/// Longest list of held games in a notification, in characters.
const MAX_HELD_TEXT: usize = 1500;

/// Register the upstream settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            UPSTREAM_URL_SETTING,
            SettingKind::String {
                max_len: MAX_URL,
                check: Some(check_url),
            },
            json!(""),
            "Base URL (https) of an upstream catalog whose changes are imported once a day; empty turns it off",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            UPSTREAM_KEY_SETTING,
            SettingKind::Text {
                max_len: 256,
                check: Some(check_key),
            },
            json!(""),
            "Minisign public key (Ed25519 or SLH-DSA) that upstream catalog bundles must be signed with; empty accepts unsigned bundles",
        )
        .admin_only(),
    );
}

/// Accept an empty value or an `https` URL without credentials, query or fragment.
pub fn check_url(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    let url = Url::parse(value).map_err(|_| "must be a valid URL".to_owned())?;
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if url.scheme() != "https" || url.host_str().is_none() || !plain {
        return Err("must be an https URL without credentials, query or fragment".into());
    }
    Ok(())
}

/// Accept an empty value or a minisign public key.
pub fn check_key(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Ok(());
    }
    MinisignKey::parse(value).map(|_| ())
}

/// Why a signature was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SignatureError(&'static str);

impl SignatureError {
    /// The signature names a key that was not asked for.
    pub fn another_key() -> Self {
        Self("the signature is from another key")
    }
}

/// A minisign public key, either legacy Ed25519 or SLH-DSA (minisign 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinisignKey(PublicKey);

impl MinisignKey {
    /// Read the key from a `.pub` file or only its base64 line.
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad = || "must be a minisign public key".to_owned();
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .ok_or_else(bad)?;
        PublicKey::from_base64(line).map(Self).map_err(|_| bad())
    }

    /// Check a detached `.minisig` or `.minisig2` of `message`: the signature itself (legacy,
    /// prehashed or SLH-DSA) and the trusted comment it covers.
    pub fn verify(&self, message: &[u8], signature_file: &str) -> Result<(), SignatureError> {
        let malformed = SignatureError("the signature file is malformed");
        let signature = Signature::decode(signature_file.trim_start()).map_err(|_| malformed)?;
        self.0
            .verify(message, &signature, true)
            .map_err(|error| match error {
                Error::InvalidSignature => {
                    SignatureError("the signature does not match the bundle")
                }
                Error::UnexpectedKeyId => SignatureError::another_key(),
                Error::UnexpectedAlgorithm => {
                    SignatureError("the signature algorithm does not match the key")
                }
                Error::InvalidEncoding | Error::IoError(_) => {
                    SignatureError("the signature file is malformed")
                }
                Error::UnsupportedAlgorithm | Error::UnsupportedLegacyMode => {
                    SignatureError("unsupported signature algorithm")
                }
            })
    }
}

/// Why an upstream sync did not import.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    /// The signature did not verify; nothing was imported.
    #[error("the upstream bundle failed signature verification: {0}")]
    BadSignature(SignatureError),
    /// The upstream could not be reached or answered something unusable.
    #[error("the upstream request failed: {0}")]
    Fetch(String),
    /// The bundle or the import was refused.
    #[error("the upstream bundle was refused: {0}")]
    Refused(String),
    /// The run was canceled before anything was imported.
    #[error("the run was canceled before anything was imported")]
    Canceled,
    /// The settings hold an unusable value.
    #[error("{0}")]
    Config(String),
}

impl From<NetError> for UpstreamError {
    fn from(error: NetError) -> Self {
        Self::Fetch(error.to_string())
    }
}

/// Fetches and imports the upstream catalog.
#[derive(Debug, Clone)]
pub struct UpstreamSync {
    db: Db,
    settings: Option<Arc<Settings>>,
    events: Arc<EventBus>,
    builder: NetClientBuilder,
    allow: SharedAllowlist,
    progress: Progress,
    cancel: CancellationToken,
}

impl UpstreamSync {
    /// A sync on the system resolver with the SSRF guard.
    pub fn new(db: Db, settings: Option<Arc<Settings>>, events: Arc<EventBus>) -> Self {
        let allow = SharedAllowlist::default();
        Self::with_builder(
            db,
            settings,
            events,
            NetClientBuilder::new(allow.clone()),
            allow,
        )
    }

    /// A sync on `builder`, which must vet against `allow`; tests use it to reach a local
    /// server.
    pub fn with_builder(
        db: Db,
        settings: Option<Arc<Settings>>,
        events: Arc<EventBus>,
        builder: NetClientBuilder,
        allow: SharedAllowlist,
    ) -> Self {
        Self {
            db,
            settings,
            events,
            builder,
            allow,
            progress: Progress::detached(),
            cancel: CancellationToken::new(),
        }
    }

    /// The same sync for the run of a job: it reports to the run and ends with it.
    #[must_use]
    fn for_run(&self, ctx: &JobContext) -> Self {
        Self {
            progress: ctx.progress.clone(),
            cancel: ctx.cancel.clone(),
            ..self.clone()
        }
    }

    fn text(&self, key: &str) -> String {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<String>(key).ok())
            .unwrap_or_default()
    }

    fn cap(&self) -> usize {
        let bytes = self
            .settings
            .as_ref()
            .and_then(|s| s.get::<i64>(MAX_IMPORT_SETTING).ok())
            .unwrap_or(DEFAULT_MAX_IMPORT_BYTES);
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }

    /// Follow `net.allowed_private_hosts`; without settings the list stays as it was built.
    fn sync_allowlist(&self) {
        let Some(settings) = &self.settings else {
            return;
        };
        let entries: Vec<String> = settings
            .get::<Vec<String>>(ALLOWED_PRIVATE_HOSTS)
            .unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allow.get() != list {
            self.allow.set(list);
        }
    }

    /// Whether an upstream URL is configured.
    pub fn configured(&self) -> bool {
        !self.text(UPSTREAM_URL_SETTING).is_empty()
    }

    /// Fetch the changes since `since` from the configured upstream and import them.
    pub async fn sync(&self, since: &str) -> Result<ImportReport, UpstreamError> {
        let url = self.text(UPSTREAM_URL_SETTING);
        let key_text = self.text(UPSTREAM_KEY_SETTING);
        let key = if key_text.trim().is_empty() {
            None
        } else {
            Some(MinisignKey::parse(&key_text).map_err(UpstreamError::Config)?)
        };
        self.fetch_and_import(&url, key.as_ref(), since).await
    }

    /// Fetch `<base>/changes?since=...`, verify it against `key` when given and import it.
    /// A failed verification imports nothing and notifies the Admins.
    pub async fn fetch_and_import(
        &self,
        base: &str,
        key: Option<&MinisignKey>,
        since: &str,
    ) -> Result<ImportReport, UpstreamError> {
        // Only the requests can be canceled. The import is one transaction that takes a moment.
        let fetched = self
            .cancel
            .run_until_cancelled(self.fetch_verified(base, key, since))
            .await
            .unwrap_or(Err(UpstreamError::Canceled));
        let result = match fetched {
            Ok(bundle) => self.import(bundle).await,
            Err(error) => Err(error),
        };
        if matches!(result, Err(UpstreamError::BadSignature(_))) {
            self.alert_admins(
                "Catalog upstream refused",
                "The upstream catalog failed signature verification and nothing was imported. Check catalog.upstream_minisign_pubkey and the upstream.",
            )
            .await;
        }
        result
    }

    async fn fetch_verified(
        &self,
        base: &str,
        key: Option<&MinisignKey>,
        since: &str,
    ) -> Result<RawBundle, UpstreamError> {
        self.progress.stage("reading the shared catalog", None);
        let parsed = Url::parse(base).map_err(|_| UpstreamError::Config("invalid URL".into()))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| UpstreamError::Config("the URL has no host".into()))?
            .to_owned();
        self.sync_allowlist();
        let client = self
            .builder
            .clone()
            .caller_hosts(CallerHosts::new(&[host]))
            .timeout(FETCH_TIMEOUT)
            .build()?;
        let mut query = String::from("?since=");
        encode_component(&mut query, since);
        let base = base.trim_end_matches('/');
        let body = client
            .get(&format!("{base}/changes{query}"))?
            .send(self.cap())
            .await?;
        if !body.status.is_success() {
            return Err(UpstreamError::Fetch(format!(
                "status {}",
                body.status.as_u16()
            )));
        }
        if let Some(key) = key {
            let reply = client
                .get(&format!("{base}/changes.minisig{query}"))?
                .send(SIGNATURE_CAP)
                .await?;
            if !reply.status.is_success() {
                return Err(UpstreamError::BadSignature(SignatureError(
                    "the upstream serves no signature",
                )));
            }
            let text = String::from_utf8_lossy(&reply.body);
            key.verify(&body.body, &text)
                .map_err(UpstreamError::BadSignature)?;
        }
        RawBundle::parse(&body.body, self.cap() as u64)
            .map_err(|e| UpstreamError::Refused(e.to_string()))
    }

    async fn import(&self, bundle: RawBundle) -> Result<ImportReport, UpstreamError> {
        self.progress.stage("adding the games", None);
        let report = Importer::from_settings(self.db.clone(), self.settings.as_deref(), false)
            .upstream()
            .import(bundle, false)
            .await
            .map_err(|e| UpstreamError::Refused(e.to_string()))?;
        for (what, entries) in [("added", &report.new), ("updated", &report.updated)] {
            self.progress.count(what, entries.len());
            for entry in entries {
                self.progress.info(&format!("{what} {}", entry.name));
            }
        }
        for name in &report.dismissed {
            self.progress
                .info(&format!("{name} was removed here and stays away"));
        }
        for name in &report.skipped {
            self.progress.warn(&format!(
                "left out {name}: somebody changed it meanwhile; the next run tries again"
            ));
        }
        for entry in report.held() {
            self.progress.warn(&format!(
                "held back the default profile of {}: {}",
                entry.name,
                entry.held.join("; ")
            ));
        }
        Ok(report)
    }

    /// Tell every enabled Admin that the upstream could not be trusted.
    pub async fn alert_admins(&self, title: &str, body: &str) {
        let notifier = Notifier::new(self.db.clone(), Arc::clone(&self.events));
        let admins = match SqlRoleRepo::new(self.db.clone())
            .holders(ADMIN_ROLE_ID)
            .await
        {
            Ok(admins) => admins,
            Err(error) => {
                tracing::warn!(%error, "cannot list the Admins to notify");
                return;
            }
        };
        let users = SqlUserRepo::new(self.db.clone());
        for id in admins {
            match users.get(&id).await {
                Ok(user) if !user.disabled && user.kind == UserKind::User => {
                    let note =
                        NewNotification::new(user.id, NotificationLevel::Warning, title).body(body);
                    if let Err(error) = notifier.notify(note).await {
                        tracing::warn!(%error, "cannot notify an Admin about the catalog upstream");
                    }
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "cannot load an Admin to notify"),
            }
        }
    }
}

/// Imports the upstream catalog once a day when `catalog.upstream_url` is set.
pub struct UpstreamImport {
    sync: UpstreamSync,
    db: Db,
    auth: Arc<AuthState>,
    schedule: Schedule,
    images: Option<Arc<GameImages>>,
}

impl UpstreamImport {
    /// The job at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            sync: UpstreamSync::new(
                deps.db.clone(),
                deps.settings.clone(),
                deps.events.clone().unwrap_or_default(),
            ),
            db: deps.db.clone(),
            auth: Arc::clone(&deps.auth),
            schedule: deps.daily.clone(),
            images: deps.images.clone(),
        }
    }

    /// The successful runs, the latest one first.
    async fn runs(&self) -> Vec<JobRunRow> {
        let mut runs = SqlJobRunRepo::new(self.db.clone())
            .list_runs(self.name(), 30)
            .await
            .unwrap_or_default();
        runs.retain(|run| run.outcome == outcome::SUCCESS);
        runs
    }

    /// The start of the window: the latest run that took everything the upstream had, or the
    /// epoch.
    fn since(runs: &[JobRunRow]) -> String {
        runs.iter()
            .find(|run| run.message.starts_with(REPORT_PREFIX))
            .map_or_else(|| FIRST_SINCE.to_owned(), |run| run.started_at.clone())
    }

    /// The message of the run with `report`. Admins hear of what was held back when it differs
    /// from what the run before them held.
    async fn message(&self, report: &ImportReport, runs: &[JobRunRow]) -> String {
        let summary = summary(report);
        let Some((mark, held)) = held_back(report) else {
            return summary;
        };
        if !runs
            .first()
            .is_some_and(|run| run.message.starts_with(&mark))
        {
            let shown = clip(&held, MAX_HELD_TEXT);
            let body = format!(
                "The upstream catalog moves files that servers of these games have, so their default profile stays as it is until the games have no servers. To use the new one anyway, unlink the game and import it from a file.\n{shown}"
            );
            self.sync
                .alert_admins("Catalog update held back", &body)
                .await;
        }
        format!("{mark}{summary}")
    }
}

/// The message of a run with `report` that held nothing back.
fn summary(report: &ImportReport) -> String {
    let skipped = if report.skipped.is_empty() {
        ""
    } else {
        SKIPPED_PREFIX
    };
    format!("{skipped}{REPORT_PREFIX}{}", report.summary())
}

/// How a run with `report` starts its message and what it held back, one game per line; `None`
/// when it took everything.
fn held_back(report: &ImportReport) -> Option<(String, String)> {
    let mut held: Vec<String> = report
        .held()
        .map(|entry| format!("{}: {}", entry.name, entry.held.join("; ")))
        .collect();
    if held.is_empty() {
        return None;
    }
    held.sort();
    let held = held.join("\n");
    let digest = hex(&sha256(held.as_bytes())[..6]);
    Some((format!("{HELD_PREFIX}({digest}) "), held))
}

impl Job for UpstreamImport {
    fn name(&self) -> &'static str {
        "catalog.upstream"
    }

    fn description(&self) -> &'static str {
        "Import the games that changed on the upstream catalog; runs only when catalog.upstream_url is set"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn timeout(&self) -> Duration {
        JOB_TIMEOUT
    }

    fn audience(&self) -> Audience {
        Audience::GameManagers
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            if !self.sync.configured() {
                return Ok(JobReport::new("no upstream catalog configured"));
            }
            let runs = self.runs().await;
            let sync = self.sync.for_run(ctx);
            match sync.sync(&Self::since(&runs)).await {
                Ok(report) => {
                    if !report.new.is_empty() || !report.updated.is_empty() {
                        self.auth.audit(
                            AuditEvent::new(
                                "catalog.import",
                                AuditActor::System {
                                    name: "catalog upstream",
                                },
                            )
                            .summary(format!(
                                "imported the upstream catalog: {}",
                                report.summary()
                            )),
                        );
                        if let Some(images) = &self.images {
                            images.request_run();
                        }
                    }
                    Ok(JobReport::new(self.message(&report, &runs).await))
                }
                Err(error) => Err(error.into()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::export::ImportEntry;
    use super::*;

    #[test]
    fn a_run_that_held_something_back_gets_the_same_games_again() {
        let entry = |held: &str| ImportEntry {
            slug: "game".to_owned(),
            name: "Game".to_owned(),
            changed: Vec::new(),
            warnings: Vec::new(),
            held: vec![held.to_owned()],
        };
        let report = |held: &str| ImportReport {
            unchanged: vec![entry(held)],
            ..ImportReport::default()
        };
        assert_eq!(held_back(&ImportReport::default()), None);
        let (mark, text) = held_back(&report("saves on Linux: a is now b")).unwrap();
        assert_eq!(text, "Game: saves on Linux: a is now b");
        assert_ne!(held_back(&report("another")).unwrap().0, mark);

        let run = |at: &str, message: String| JobRunRow {
            id: at.to_owned(),
            job: "catalog.upstream".to_owned(),
            started_at: at.to_owned(),
            finished_at: None,
            outcome: outcome::SUCCESS.to_owned(),
            message,
            ..JobRunRow::default()
        };
        let took = |at| run(at, format!("{REPORT_PREFIX}1 new"));
        let held = |at| run(at, format!("{mark}{REPORT_PREFIX}1 new"));
        assert_eq!(UpstreamImport::since(&[]), FIRST_SINCE);
        assert_eq!(UpstreamImport::since(&[held("3"), took("2")]), "2");
        assert_eq!(UpstreamImport::since(&[took("4"), held("3")]), "4");

        // The same goes for a run that left a game out.
        let left_out = ImportReport {
            skipped: vec!["Game".to_owned()],
            ..ImportReport::default()
        };
        let (all, left_out) = (summary(&ImportReport::default()), summary(&left_out));
        assert!(left_out.contains("1 skipped"), "{left_out}");
        let runs = [run("5", left_out), run("4", all)];
        assert_eq!(UpstreamImport::since(&runs), "4");
    }

    #[test]
    fn upstream_urls_must_be_plain_https() {
        assert!(check_url("").is_ok());
        assert!(check_url("https://catalog.example.com/gw").is_ok());
        for bad in [
            "http://catalog.example.com",
            "https://user@catalog.example.com",
            "https://catalog.example.com/?a=1",
            "https://catalog.example.com/#x",
            "ftp://catalog.example.com",
            "not a url",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    // Public test vectors of the minisign-verify crate; every signature covers `test`.
    const ED25519_KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const ED25519_LEGACY: &str = "untrusted comment: signature from minisign secret key
RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=
trusted comment: timestamp:1555779966\tfile:test
QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";
    const ED25519_PREHASHED: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1556193335\tfile:test
y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";
    const SLH_DSA_KEY: &str = "U0wBI0VniavN7yAhIiMkJSYnKCkqKywtLi+ZDOYph5KxKIRqjko6aJVM";
    const SLH_DSA_SIGNATURE: &str = include_str!("../../tests/support/slh-dsa-sha2-128s.minisig");

    fn key(text: &str) -> MinisignKey {
        MinisignKey::parse(text).unwrap()
    }

    #[test]
    fn keys_must_be_minisign_keys() {
        assert!(check_key("").is_ok());
        assert!(check_key(ED25519_KEY).is_ok());
        assert!(check_key(SLH_DSA_KEY).is_ok());
        assert!(check_key(&format!("untrusted comment: key\n{SLH_DSA_KEY}\n")).is_ok());
        for bad in ["not a key", "TWFu", "untrusted comment: only a comment"] {
            assert!(check_key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn legacy_and_prehashed_ed25519_signatures_verify() {
        let key = key(ED25519_KEY);
        for signature in [ED25519_LEGACY, ED25519_PREHASHED] {
            key.verify(b"test", signature).unwrap();
            assert!(key.verify(b"Test", signature).is_err());
            let tampered = signature.replace("file:test", "file:Test");
            assert!(key.verify(b"test", &tampered).is_err(), "trusted comment");
        }
    }

    #[test]
    fn slh_dsa_signatures_verify() {
        let key = key(SLH_DSA_KEY);
        key.verify(b"test", SLH_DSA_SIGNATURE).unwrap();
        assert!(key.verify(b"Test", SLH_DSA_SIGNATURE).is_err());
        let tampered = SLH_DSA_SIGNATURE.replace("file:test", "file:Test");
        assert!(key.verify(b"test", &tampered).is_err(), "trusted comment");
    }

    #[test]
    fn keys_and_signatures_of_other_kinds_are_refused() {
        let message = |key: &MinisignKey, signature: &str| {
            key.verify(b"test", signature).unwrap_err().to_string()
        };
        assert_eq!(
            message(&key(ED25519_KEY), SLH_DSA_SIGNATURE),
            "the signature algorithm does not match the key"
        );
        assert_eq!(
            message(&key(SLH_DSA_KEY), ED25519_PREHASHED),
            "the signature algorithm does not match the key"
        );
        assert_eq!(
            message(&key(SLH_DSA_KEY), "garbage"),
            "the signature file is malformed"
        );
        assert_eq!(
            message(&key(ED25519_KEY), ""),
            "the signature file is malformed"
        );
    }
}
