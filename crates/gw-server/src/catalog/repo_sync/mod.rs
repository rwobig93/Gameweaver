//! The game catalog sync: the job `catalog.sync` fetches the signed catalog repository once a
//! day and brings its entries to the games that follow them.
//!
//! The public catalog is on GitHub and on the project's GitLab with the same content, so they
//! count as one source and each stands in for the other. A custom source has none. The number of
//! the highest accepted publish is kept per source and signing key; a lower one is ignored, so
//! an old catalog cannot be played back. Whatever goes wrong, the last good copy stays in use.
//!
//! Fetching and applying are apart: the entries of the catalog in use are applied even when no
//! address answers, so an upgrade of an offline server brings its newer built-in entries.

pub mod apply;
pub mod copy;
pub mod fetch;
pub mod keys;
pub mod state;
pub mod store;

use std::fmt::{self, Write as _};
use std::sync::Arc;
use std::time::Duration;

use gw_common::archive::ArchiveError;
use gw_common::net::{HostAllowlist, NetClientBuilder, SharedAllowlist};
use gw_db::Db;
use gw_db::repo::catalog::{CatalogRepo, CatalogTrustRow, SqlCatalogRepo};
use gw_protocol::browser::NotificationLevel;
use jiff::Timestamp;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use self::apply::{Applied, Applier};
use self::copy::CopyError;
use self::fetch::{Answer, Endpoints, FetchError, Site};
use self::keys::CatalogKeys;
use self::state::{Status, SyncState};
use self::store::{CatalogStore, Selection, Trust, Unusable};
use super::add::{Added, Adder, is_automatic};
use super::collection::{Catalog, Edition};
use super::images::GameImages;
use crate::auth::oidc::ALLOWED_PRIVATE_HOSTS;
use crate::auth::{AuthState, now, timestamp};
use crate::events::EventBus;
use crate::jobs::registry::JobDeps;
use crate::jobs::{Audience, Job, JobContext, JobFuture, JobReport, Progress, Schedule};
use crate::notifications::audience::Recipients;
use crate::notifications::{NewNotification, Notifier};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Name of the job.
pub const JOB_NAME: &str = "catalog.sync";
/// Setting that chooses where the catalog comes from.
pub const SOURCE_SETTING: &str = "catalog.source";
/// Setting holding the address of a custom source.
pub const URL_SETTING: &str = "catalog.custom_url";
/// Setting holding the branch of a custom repository.
pub const BRANCH_SETTING: &str = "catalog.custom_branch";
/// Setting holding the key a custom source is signed with.
pub const KEY_SETTING: &str = "catalog.custom_minisign_pubkey";
/// Setting that confirms a custom source without a key, by repeating its address.
pub const CONFIRM_SETTING: &str = "catalog.custom_unsigned_url";
/// Setting that lets the sync take over games whose default profile was edited.
pub const OVERWRITE_SETTING: &str = "catalog.overwrite_edited";

/// Name of the public catalog among the sources.
pub(crate) const OFFICIAL: &str = "official";
const JOB_TIMEOUT: Duration = Duration::from_mins(15);
/// Runs in a row without a usable catalog before admins are told.
const FAILURES_BEFORE_NOTICE: u32 = 3;
/// Every publish is renewed weekly, so an older one means that something stands still.
const STALE_AFTER: Duration = Duration::from_hours(30 * 24);
/// How often both public addresses are asked, whatever the first one says.
const COMPARE_EVERY: Duration = Duration::from_hours(7 * 24);
/// How far a public address may be behind the other before admins are told.
const MIRROR_LAG: Duration = Duration::from_hours(2 * 24);

/// Register the settings of the sync.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            SOURCE_SETTING,
            SettingKind::Enum {
                values: &["github", "gitlab", "custom", "off"],
            },
            json!("github"),
            "Where the game catalog comes from: the public one on GitHub or GitLab (each stands in for the other), a custom address, or off",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            URL_SETTING,
            SettingKind::String {
                max_len: 512,
                check: Some(fetch::check_custom_url),
            },
            json!(""),
            "Address (https) of a GitHub or GitLab repository or of a .tar.gz archive with a game catalog, for the custom source",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            BRANCH_SETTING,
            SettingKind::String {
                max_len: 200,
                check: Some(fetch::check_branch),
            },
            json!("stable"),
            "Branch of the custom repository",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            KEY_SETTING,
            SettingKind::Text {
                max_len: 256,
                check: Some(keys::check_custom_key),
            },
            json!(""),
            "Minisign public key the index of the custom source must be signed with",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            CONFIRM_SETTING,
            SettingKind::String {
                max_len: 512,
                check: Some(fetch::check_custom_url),
            },
            json!(""),
            "Repeat the address of the custom source here to use it without a signature; whoever controls it then decides what your hosts run",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::boolean(
            OVERWRITE_SETTING,
            false,
            "Let the catalog take over games whose default profile was edited here; the edits move to a shared profile",
        )
        .admin_only(),
    );
}

/// What one address had.
#[derive(Debug)]
enum Found {
    /// A newer catalog than before; it is in use now.
    Newer(Edition),
    /// The one the server has.
    Same(Edition),
    /// An older one.
    Older(Edition),
    /// There is no such repository or branch.
    Missing,
    /// The catalog is for a newer server.
    NeedsNewerServer(String),
    /// No answer, or one that says to try later.
    Unreachable(String),
    /// Nothing usable.
    Failed(String),
    /// Something that is not what the source publishes.
    Refused(String),
}

impl Found {
    const fn usable(&self) -> bool {
        matches!(self, Self::Newer(_) | Self::Same(_))
    }

    const fn edition(&self) -> Option<&Edition> {
        match self {
            Self::Newer(e) | Self::Same(e) | Self::Older(e) => Some(e),
            _ => None,
        }
    }

    fn reason(&self) -> String {
        match self {
            Self::Newer(_) | Self::Same(_) => String::new(),
            Self::Older(e) => format!("has an older catalog (publish {})", e.sequence),
            Self::Missing => "has no catalog".to_owned(),
            Self::NeedsNewerServer(reason)
            | Self::Unreachable(reason)
            | Self::Failed(reason)
            | Self::Refused(reason) => reason.clone(),
        }
    }
}

/// What a run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// How it ended.
    pub status: Status,
    /// In words.
    pub message: String,
    /// What happened to the games.
    pub applied: Applied,
    /// The games it added; nothing when adding is off.
    pub added: Option<Added>,
}

impl fmt::Display for SyncReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}; {}", self.message, self.applied)?;
        match &self.added {
            Some(added) => write!(f, "; {added}"),
            None => Ok(()),
        }
    }
}

/// Brings the catalog to this server.
#[derive(Debug, Clone)]
pub struct CatalogSync {
    db: Db,
    settings: Option<Arc<Settings>>,
    events: Arc<EventBus>,
    auth: Arc<AuthState>,
    store: Arc<CatalogStore>,
    images: Option<Arc<GameImages>>,
    builder: NetClientBuilder,
    allow: SharedAllowlist,
    endpoints: Endpoints,
    progress: Progress,
    cancel: CancellationToken,
}

impl CatalogSync {
    /// The sync of a server with the parts in `deps`, on the system resolver with the SSRF
    /// guard.
    pub fn new(deps: &JobDeps) -> Self {
        let allow = SharedAllowlist::default();
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            events: deps.events.clone().unwrap_or_default(),
            auth: Arc::clone(&deps.auth),
            store: deps
                .catalog
                .clone()
                .unwrap_or_else(|| Arc::new(CatalogStore::new(&deps.config.paths.data_dir))),
            images: deps.images.clone(),
            builder: NetClientBuilder::new(allow.clone()),
            allow,
            endpoints: Endpoints::default(),
            progress: Progress::detached(),
            cancel: CancellationToken::new(),
        }
    }

    /// The same sync for the run of a job: it reports to the run and ends with it.
    #[must_use]
    pub fn for_run(&self, progress: &Progress, cancel: &CancellationToken) -> Self {
        Self {
            progress: progress.clone(),
            cancel: cancel.clone(),
            ..self.clone()
        }
    }

    /// The same sync that asks `endpoints` through `builder`, which must vet against `allow`.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn with_network(
        mut self,
        endpoints: Endpoints,
        builder: NetClientBuilder,
        allow: SharedAllowlist,
    ) -> Self {
        self.endpoints = endpoints;
        self.builder = builder;
        self.allow = allow;
        self
    }

    /// Follow `net.allowed_private_hosts`; without settings the list stays as it was built.
    fn sync_allowlist(&self) {
        let Some(settings) = &self.settings else {
            return;
        };
        let entries: Vec<String> = settings.get(ALLOWED_PRIVATE_HOSTS).unwrap_or_default();
        let (list, _) = HostAllowlist::parse(&entries);
        if *self.allow.get() != list {
            self.allow.set(list);
        }
    }

    /// Fetch the catalog and apply it. An error means that no address gave a usable one or that
    /// games could not be updated; the entries of the catalog in use were applied to the others
    /// all the same. Whatever happens, the next run knows what this one learned, unless this one
    /// was canceled before it had the catalog.
    pub async fn run(&self) -> anyhow::Result<SyncReport> {
        let mut state = SyncState::load(&self.db).await?;
        state.last_run_at = Some(timestamp(now()));
        let result = self.run_with(&mut state).await;
        match &result {
            Ok(report) => {
                state.status = report.status;
                state.message.clone_from(&report.message);
                if let Some(names) = report.applied.failed_names() {
                    state.message = format!("{}; could not update {names}", report.message);
                }
                let failed = report.added.as_ref().map_or(0, |added| added.failed.len());
                if failed > 0 {
                    let _ = write!(state.message, "; could not add {failed} games");
                }
            }
            Err(_) if self.cancel.is_cancelled() => {}
            Err(error) => {
                tracing::error!(error = format!("{error:#}"), "the catalog sync broke off");
                state.status = Status::Failed;
                "the sync broke off with an internal error; its job run says why"
                    .clone_into(&mut state.message);
            }
        }
        if result.is_err() && self.cancel.is_cancelled() {
            return result;
        }
        let saved = state.save(&self.db).await;
        let report = result?;
        saved?;
        let added = report.added.as_ref();
        if report.applied.stopped || added.is_some_and(|added| added.stopped) {
            anyhow::bail!("stopped before every game was looked at; {report}");
        }
        if report.status == Status::Failed
            || !report.applied.failed.is_empty()
            || added.is_some_and(|added| !added.failed.is_empty())
        {
            anyhow::bail!("{report}");
        }
        Ok(report)
    }

    async fn run_with(&self, state: &mut SyncState) -> anyhow::Result<SyncReport> {
        let selection = Selection::of(self.settings.as_deref());
        let mut report = match &selection {
            Selection::Off => SyncReport {
                status: Status::Off,
                message: "the catalog is off".into(),
                ..SyncReport::default()
            },
            Selection::Unusable(why) => {
                let (status, message) = match why {
                    Unusable::NoAddress => {
                        (Status::NotConfigured, "catalog.custom_url has no address")
                    }
                    Unusable::Unconfirmed => (
                        Status::ConfirmationNeeded,
                        "the custom source has no key; set one, or confirm the address in \
                         catalog.custom_unsigned_url",
                    ),
                };
                SyncReport {
                    status,
                    message: message.into(),
                    ..SyncReport::default()
                }
            }
            Selection::Official(first) => {
                *state = std::mem::take(state).for_scope(OFFICIAL);
                self.official(*first, state).await?
            }
            Selection::Custom(custom) => {
                *state = std::mem::take(state).for_scope(&custom.scope());
                self.custom(&custom.archive, &custom.trust, state).await?
            }
        };
        if matches!(selection, Selection::Official(_) | Selection::Custom(_)) {
            let catalog = self.store.current(&selection).await?;
            if self.applies(&selection, &catalog).await? {
                report.applied = Applier::new(&self.db, self.settings.as_deref(), &self.auth)?
                    .for_run(&self.progress, &self.cancel)
                    .run(&catalog)
                    .await?;
                // A part of the games does not say which notices are out of date.
                if !report.applied.stopped {
                    self.tell_waiting(&report.applied, state).await;
                }
                for lost in &report.applied.not_kept {
                    self.tell_admins("Local changes of a game were lost", &lost.notice())
                        .await;
                }
                // After the notices, which no later run would repeat.
                let adds = !report.applied.stopped && is_automatic(self.settings.as_deref());
                let added = if adds {
                    Box::pin(self.add_missing(&catalog)).await.map(Some)
                } else {
                    Ok(None)
                };
                let new = matches!(&added, Ok(Some(added)) if !added.added.is_empty());
                if (report.applied.changed() > 0 || new)
                    && let Some(images) = &self.images
                {
                    images.request_run();
                }
                report.added = added?;
            }
        }
        Ok(report)
    }

    /// Add the games that are not here, and tell the admins once about all of them.
    async fn add_missing(&self, catalog: &Catalog) -> anyhow::Result<Added> {
        let runner = Adder::new(
            &self.db,
            self.settings.as_deref(),
            &self.auth,
            JOB_NAME,
            &self.progress,
            &self.cancel,
        )?;
        let added = runner.run(catalog, None).await?;
        if !added.added.is_empty() {
            let body = format!(
                "New games from the catalog: {}. A game that you remove stays away. Turn off \
                 catalog.auto_add to add games only by hand",
                added.names()
            );
            let title = match added.added.len() {
                1 => "The catalog added a game".to_owned(),
                count => format!("The catalog added {count} games"),
            };
            notify_admins(
                &self.db,
                &self.events,
                NotificationLevel::Info,
                &title,
                &body,
                "/games",
            )
            .await;
        }
        Ok(added)
    }

    /// Whether the entries of `catalog` may go to the games: it has to be of the chosen source
    /// and no older than what was accepted from there.
    async fn applies(&self, selection: &Selection, catalog: &Catalog) -> anyhow::Result<bool> {
        let (scope, trust) = match selection {
            Selection::Custom(custom) => {
                if self
                    .store
                    .copy(&custom.scope(), &custom.trust)
                    .await?
                    .is_none()
                {
                    return Ok(false);
                }
                (custom.scope(), custom.trust.clone())
            }
            _ => (OFFICIAL.to_owned(), Trust::Embedded),
        };
        let Some(keys) = self.store.keys(&trust)? else {
            return Ok(true);
        };
        let accepted = self.accepted(&scope, &keys).await?;
        Ok(!accepted.is_some_and(|(highest, _)| highest.newer_than(catalog.edition())))
    }

    /// The highest publish accepted from `scope` with one of `keys`, and its digest.
    async fn accepted(
        &self,
        scope: &str,
        keys: &CatalogKeys,
    ) -> anyhow::Result<Option<(Edition, String)>> {
        let rows = SqlCatalogRepo::new(self.db.clone()).trust(scope).await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let edition = Edition {
                    rank: keys.rank(&row.key_id)?,
                    sequence: u64::try_from(row.sequence).ok()?,
                    ..Edition::default()
                };
                Some((edition, row.digest))
            })
            .max_by_key(|(edition, _)| (edition.rank, edition.sequence)))
    }

    async fn official(&self, first: Site, state: &mut SyncState) -> anyhow::Result<SyncReport> {
        self.sync_allowlist();
        let keys = self
            .store
            .keys(&Trust::Embedded)?
            .ok_or_else(|| anyhow::anyhow!("the public catalog has no key"))?;
        let ever = self.accepted(OFFICIAL, &keys).await?.is_some();
        let mut found = vec![(
            first,
            self.ask(first, OFFICIAL, &Trust::Embedded, state).await?,
        )];
        let compare = is_due(state.compared_at.as_deref(), COMPARE_EVERY);
        if let Some(second) = first.other()
            && (compare || !found.iter().any(|(_, f)| f.usable()))
        {
            let answer = self.ask(second, OFFICIAL, &Trust::Embedded, state).await?;
            found.push((second, answer));
        }
        if compare
            && let [(a, one), (b, two)] = found.as_slice()
            && let (Some(one), Some(two)) = (one.edition(), two.edition())
        {
            state.compared_at = Some(timestamp(now()));
            self.tell_mirror((*a, one), (*b, two), state).await;
        }
        self.conclude(&found, ever, state).await
    }

    async fn custom(
        &self,
        archive: &str,
        trust: &Trust,
        state: &mut SyncState,
    ) -> anyhow::Result<SyncReport> {
        self.sync_allowlist();
        let scope = state.scope.clone();
        let answer = self
            .ask_at(
                Site::Custom,
                self.endpoints.custom(archive),
                &scope,
                trust,
                state,
            )
            .await?;
        // Somebody chose this address, so trouble with it is worth telling from the start.
        self.conclude(&[(Site::Custom, answer)], true, state).await
    }

    async fn ask(
        &self,
        site: Site,
        scope: &str,
        trust: &Trust,
        state: &mut SyncState,
    ) -> anyhow::Result<Found> {
        let url = match site {
            Site::Gitlab => self.endpoints.gitlab.clone(),
            _ => self.endpoints.github.clone(),
        };
        self.ask_at(site, &url, scope, trust, state).await
    }

    /// Ask one address and take over what it has when that is newer.
    async fn ask_at(
        &self,
        site: Site,
        url: &str,
        scope: &str,
        trust: &Trust,
        state: &mut SyncState,
    ) -> anyhow::Result<Found> {
        let mut known = state.site(site, url);
        known.checked_at = Some(timestamp(now()));
        let copy = self.store.copy(scope, trust).await?;
        // "Unchanged" is of use only while the copy on disk is the one the tag was sent with.
        let same = |copy: &Arc<Catalog>| copy.edition().digest == known.digest;
        let etag = known
            .etag
            .clone()
            .filter(|_| copy.as_ref().is_some_and(same));
        let keys = self.store.keys(trust)?;
        let accepted = match &keys {
            Some(keys) => self.accepted(scope, keys).await?,
            None => None,
        };
        // After a restore the database can be older than the copy on disk.
        let highest = copy
            .as_ref()
            .map(|copy| copy.edition())
            .filter(|e| !e.key_id.is_empty())
            .filter(|e| accepted.as_ref().is_none_or(|(a, _)| e.newer_than(a)))
            .map(|e| (e.clone(), e.digest.clone()))
            .or(accepted);
        self.progress.stage("fetching the catalog", None);
        self.progress.message(&format!("asking {}", site.label()));
        let request = fetch::fetch(self.builder.clone(), site, url, etag.as_deref());
        let answer = self
            .cancel
            .run_until_cancelled(request)
            .await
            .ok_or_else(|| anyhow::anyhow!("stopped before the catalog was there"))?;
        let found = match answer {
            Ok(Answer::Unchanged) => {
                let rank = keys
                    .as_ref()
                    .and_then(|k| k.rank(&known.key_id))
                    .unwrap_or_default();
                let edition = known.edition(rank);
                known.error.clear();
                match &highest {
                    Some((highest, _)) if highest.newer_than(&edition) => Found::Older(edition),
                    _ => Found::Same(edition),
                }
            }
            Ok(Answer::Missing) => Found::Missing,
            Ok(Answer::Archive { bytes, etag }) => {
                let found = self
                    .take(scope, trust, bytes, copy.as_deref(), highest)
                    .await?;
                if let Some(edition) = found.edition() {
                    known.has(edition, etag);
                }
                found
            }
            Err(FetchError::Unreachable(reason)) => Found::Unreachable(reason),
            Err(FetchError::Refused(reason)) => Found::Failed(reason),
        };
        if !matches!(found, Found::Newer(_) | Found::Same(_)) {
            let reason = found.reason();
            if found.edition().is_some() {
                known.error = reason;
            } else {
                known.failed(&reason);
            }
        }
        self.log_found(site, &found);
        state.sites.insert(site, known);
        self.tell_refused(site, &found, state).await;
        Ok(found)
    }

    fn log_found(&self, site: Site, found: &Found) {
        let site = site.label();
        match found {
            Found::Newer(edition) => self.progress.info(&format!(
                "{site} has a newer catalog, publish {}",
                edition.sequence
            )),
            Found::Same(edition) => self.progress.info(&format!(
                "{site} has the catalog in use, publish {}",
                edition.sequence
            )),
            other => self.progress.warn(&format!("{site}: {}", other.reason())),
        }
    }

    /// Check `archive` and use it when it is newer than `highest`, the highest publish known
    /// with its digest.
    async fn take(
        &self,
        scope: &str,
        trust: &Trust,
        archive: Vec<u8>,
        copy: Option<&Catalog>,
        highest: Option<(Edition, String)>,
    ) -> anyhow::Result<Found> {
        let candidate = match self.store.unpack(scope, trust, archive).await? {
            Ok(candidate) => candidate,
            Err(CopyError::NeedsNewerServer(version)) => {
                return Ok(Found::NeedsNewerServer(format!(
                    "the catalog needs Gameweaver {version} or newer"
                )));
            }
            // The disk of this server is no fault of the source.
            Err(error @ CopyError::Archive(ArchiveError::Fs(_) | ArchiveError::Io(_))) => {
                return Ok(Found::Failed(error.to_string()));
            }
            Err(
                error @ (CopyError::Signature(_) | CopyError::Content(_) | CopyError::Archive(_)),
            ) => {
                return Ok(Found::Refused(error.to_string()));
            }
            Err(error) => return Ok(Found::Failed(error.to_string())),
        };
        let edition = candidate.catalog.edition().clone();
        let in_use = copy.is_some_and(|c| c.edition().digest == edition.digest);
        let found = match highest {
            _ if in_use => Found::Same(edition.clone()),
            Some((highest, _)) if highest.newer_than(&edition) => Found::Older(edition.clone()),
            Some((highest, digest))
                if !edition.newer_than(&highest) && digest != edition.digest =>
            {
                Found::Refused(format!(
                    "publish {} has other content than before",
                    edition.sequence
                ))
            }
            _ => Found::Newer(edition.clone()),
        };
        if matches!(found, Found::Newer(_)) {
            self.store.install(candidate, trust).await?;
        } else {
            self.store.reject(candidate).await;
        }
        if found.usable() && !edition.key_id.is_empty() {
            SqlCatalogRepo::new(self.db.clone())
                .accept(&CatalogTrustRow {
                    scope: scope.to_owned(),
                    key_id: edition.key_id,
                    sequence: i64::try_from(edition.sequence)?,
                    digest: edition.digest,
                    accepted_at: timestamp(now()),
                })
                .await?;
        }
        Ok(found)
    }

    /// What the answers mean for the run. `ever` says whether this source ever gave a catalog,
    /// or is one somebody chose; before that its silence alarms nobody.
    async fn conclude(
        &self,
        found: &[(Site, Found)],
        ever: bool,
        state: &mut SyncState,
    ) -> anyhow::Result<SyncReport> {
        let words = found
            .iter()
            .filter(|(_, f)| !f.usable())
            .map(|(site, f)| format!("{}: {}", site.label(), f.reason()))
            .collect::<Vec<_>>()
            .join("; ");
        let newer = found
            .iter()
            .rev()
            .find(|(_, f)| matches!(f, Found::Newer(_)));
        let used = newer.or_else(|| found.iter().find(|(_, f)| f.usable()));
        let (status, message) = if let Some((site, answer)) = used {
            state.used = Some(*site);
            let edition = answer.edition().cloned().unwrap_or_default();
            self.tell_stale(&edition, state).await;
            let what = if edition.sequence > 0 {
                format!("publish {} from {}", edition.sequence, site.label())
            } else {
                format!("the catalog from {}", site.label())
            };
            let what = match answer {
                Found::Newer(_) => format!("got {what}"),
                _ => format!("{what} is in use"),
            };
            (Status::Current, what)
        } else if found
            .iter()
            .any(|(_, f)| matches!(f, Found::NeedsNewerServer(_)))
        {
            (Status::NeedsNewerServer, words)
        } else if found.iter().any(|(_, f)| f.edition().is_some()) {
            (Status::Behind, words)
        } else if !ever
            && found.iter().any(|(_, f)| matches!(f, Found::Missing))
            && found
                .iter()
                .all(|(_, f)| matches!(f, Found::Missing | Found::Unreachable(_)))
        {
            (
                Status::NotPublished,
                "no catalog was published yet; the built-in one is in use".to_owned(),
            )
        } else {
            (Status::Failed, words)
        };
        if status == Status::Failed {
            state.failures = state.failures.saturating_add(1);
            if ever && state.failures >= FAILURES_BEFORE_NOTICE && state.tell("source", "failing") {
                self.tell_admins(
                    "The game catalog cannot be read",
                    &format!(
                        "The last {} attempts gave no usable catalog, so its last good copy stays \
                         in use. {message}",
                        state.failures
                    ),
                )
                .await;
            }
        } else {
            state.failures = 0;
            state.settled("source");
            state.last_success_at = Some(timestamp(now()));
        }
        Ok(SyncReport {
            status,
            message,
            ..SyncReport::default()
        })
    }

    async fn tell_refused(&self, site: Site, found: &Found, state: &mut SyncState) {
        let subject = format!("refused:{}", site.label());
        match found {
            Found::Refused(reason) => {
                if state.tell(&subject, reason) {
                    self.tell_admins(
                        "A game catalog was refused",
                        &format!(
                            "What {} sent is not what the catalog publishes: {reason}. Nothing of \
                             it was used.",
                            site.label()
                        ),
                    )
                    .await;
                }
            }
            Found::Newer(_) | Found::Same(_) | Found::Older(_) => state.settled(&subject),
            _ => {}
        }
    }

    async fn tell_stale(&self, edition: &Edition, state: &mut SyncState) {
        let Some(created_at) = edition.created_at else {
            return;
        };
        if !is_older(created_at, STALE_AFTER) {
            state.settled("stale");
        } else if state.tell("stale", "stale") {
            self.tell_admins(
                "The game catalog is not renewed any more",
                &format!(
                    "The newest catalog is from {created_at}. It is published at least once a \
                     week, so its source may be held back. Check catalog.source.",
                ),
            )
            .await;
        }
    }

    async fn tell_mirror(
        &self,
        (a, one): (Site, &Edition),
        (b, two): (Site, &Edition),
        state: &mut SyncState,
    ) {
        let (behind, late) = match (one.created_at, two.created_at) {
            (Some(x), Some(y)) if two.newer_than(one) => (a, y.duration_since(x)),
            (Some(x), Some(y)) if one.newer_than(two) => (b, x.duration_since(y)),
            _ => {
                state.settled("mirror");
                return;
            }
        };
        let limit = i64::try_from(MIRROR_LAG.as_secs()).unwrap_or(i64::MAX);
        if late.as_secs() < limit {
            state.settled("mirror");
        } else if state.tell("mirror", behind.label()) {
            self.tell_admins(
                "One address of the game catalog stands still",
                &format!(
                    "The catalog on {} is older than on the other public address. The newer one \
                     is in use.",
                    behind.label()
                ),
            )
            .await;
        }
    }

    /// Tell admins about updates that wait, once for each version of an entry.
    async fn tell_waiting(&self, applied: &Applied, state: &mut SyncState) {
        let subject = |game: &str| format!("game:{game}");
        let held = applied.held.iter().map(|h| &h.game_id);
        let failed = applied.failed.iter().map(|f| &f.game_id);
        let waiting: Vec<String> = held.chain(failed).map(|id| subject(id)).collect();
        state
            .told
            .retain(|key, _| !key.starts_with("game:") || waiting.contains(key));
        for held in &applied.held {
            let what = format!("{} {}", held.digest, held.reason.as_str());
            if state.tell(&subject(&held.game_id), &what) {
                self.tell_admins("A catalog update was not applied", &held.notice())
                    .await;
            }
        }
    }

    async fn tell_admins(&self, title: &str, body: &str) {
        tell_admins(&self.db, &self.events, title, body, "/games").await;
    }
}

/// Warn every admin. Best effort: a failure is logged.
pub async fn tell_admins(db: &Db, events: &Arc<EventBus>, title: &str, body: &str, link: &str) {
    notify_admins(db, events, NotificationLevel::Warning, title, body, link).await;
}

/// Tell every admin something. Best effort: a failure is logged.
async fn notify_admins(
    db: &Db,
    events: &Arc<EventBus>,
    level: NotificationLevel,
    title: &str,
    body: &str,
    link: &str,
) {
    let admins = match Recipients::new(db.clone()).admins().await {
        Ok(admins) => admins,
        Err(error) => {
            tracing::warn!(%error, title, "cannot list the admins to tell");
            return;
        }
    };
    let notifier = Notifier::new(db.clone(), Arc::clone(events));
    let body: String = body.chars().take(2000).collect();
    for id in admins {
        let note = NewNotification::new(id, level, title)
            .body(body.as_str())
            .link(link);
        if let Err(error) = notifier.notify(note).await {
            tracing::warn!(%error, title, "cannot tell an admin");
        }
    }
}

fn is_older(time: Timestamp, than: Duration) -> bool {
    let limit = i64::try_from(than.as_secs()).unwrap_or(i64::MAX);
    Timestamp::now().duration_since(time).as_secs() > limit
}

/// Whether `every` passed since the stored time `last`.
fn is_due(last: Option<&str>, every: Duration) -> bool {
    last.and_then(|text| text.parse::<Timestamp>().ok())
        .is_none_or(|time| is_older(time, every))
}

/// Syncs the game catalog once a day.
pub struct CatalogSyncJob {
    sync: CatalogSync,
    schedule: Schedule,
}

impl CatalogSyncJob {
    /// The job at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            sync: CatalogSync::new(deps),
            schedule: deps.daily.clone(),
        }
    }
}

impl Job for CatalogSyncJob {
    fn name(&self) -> &'static str {
        JOB_NAME
    }

    fn description(&self) -> &'static str {
        "Fetch the game catalog, update the games that follow it and add the missing ones; catalog.source chooses where it comes from, catalog.auto_add whether games are added"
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
            let sync = self.sync.for_run(&ctx.progress, &ctx.cancel);
            Ok(JobReport::new(sync.run().await?.to_string()))
        })
    }
}
