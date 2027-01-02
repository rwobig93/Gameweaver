//! Brings the entries of a catalog to the games.
//!
//! Every game is one transaction of [`Links`], which looks at all servers of the game first.
//! An entry that would leave a server worse than before is not applied: the game keeps what it
//! has, the entry is recorded as waiting, and the next run tries again.
//!
//! A game that follows no entry is linked only when nobody edited it. One that somebody
//! unlinked is left alone, whatever the settings say.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context;
use gw_db::Db;
use gw_db::repo::catalog::{CatalogRepo, GameCatalogRow, SqlCatalogRepo};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::games::{GameManager, GameRepo, GameRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_gamedef::{Definition, Difference};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use super::{JOB_NAME, OVERWRITE_SETTING};
use crate::audit::summary::label;
use crate::audit::{AuditActor, AuditEvent};
use crate::auth::{AuthState, now, timestamp};
use crate::catalog::collection::{Catalog, CatalogGame};
use crate::catalog::entry::EntryCheck;
use crate::catalog::follow::same_check;
use crate::catalog::games::every_game;
use crate::catalog::link::{Cause, Gate, LinkTarget, Links, Outcome, entry_of, unfilled};
use crate::catalog::profiles::ProfileRules;
use crate::catalog::source::GameSource;
use crate::catalog::systems::Systems;
use crate::error::ApiError;
use crate::jobs::Progress;
use crate::settings::Settings;

/// Most servers a notice names.
const MAX_NAMED: usize = 10;

/// Code of a change that has to wait; its reasons are in [`Held`].
pub const HELD_CODE: &str = "catalog_update_held";

/// Entries as earlier releases added them, by entry id. Those releases did not record where a
/// game came from, so a game that still says the same was never edited.
const RELEASED: &[(&str, Systems, &str)] = &[(
    "minecraft-java",
    Systems {
        windows: true,
        linux: true,
    },
    include_str!("../released/minecraft-java-0.1.0.json"),
)];

/// Why an entry was not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = CatalogHeldReason)]
pub enum HeldReason {
    /// The configuration of a server would get problems it does not have now.
    NewIssues,
    /// A server needs a port its host has none free for.
    MissingPorts,
    /// The game looks for its files somewhere else or comes from another Steam branch, so somebody
    /// has to agree.
    PathsChanged,
    /// A rule of this server refuses the entry.
    Refused,
}

impl HeldReason {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewIssues => "new_issues",
            Self::MissingPorts => "missing_ports",
            Self::PathsChanged => "paths_changed",
            Self::Refused => "refused",
        }
    }

    /// The reason stored as `name`.
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::NewIssues,
            Self::MissingPorts,
            Self::PathsChanged,
            Self::Refused,
        ]
        .into_iter()
        .find(|reason| reason.as_str() == name)
    }
}

/// What stands in the way, for one server or for the whole game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = CatalogHeldDetail)]
pub struct HeldDetail {
    /// The server; null for the whole game.
    #[schema(required = true)]
    pub server_id: Option<String>,
    /// Its name; empty for the whole game.
    pub server_name: String,
    /// What is wrong.
    pub problems: Vec<String>,
}

/// An entry that waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The game.
    pub game_id: String,
    /// Its name.
    pub game_name: String,
    /// The version of the entry.
    pub digest: String,
    /// Why it waits.
    pub reason: HeldReason,
    /// The details.
    pub details: Vec<HeldDetail>,
}

impl Held {
    /// The text for admins.
    pub fn notice(&self) -> String {
        let name = label(&self.game_name);
        let what = match self.reason {
            HeldReason::NewIssues => {
                "it would leave servers with an invalid configuration. Fix their profiles; the \
                 next sync tries again"
            }
            HeldReason::MissingPorts => {
                "servers need a new port and their hosts have none free. Widen the port ranges; \
                 the next sync tries again"
            }
            HeldReason::PathsChanged => {
                "it changes where the game looks for its files, or the Steam branch it comes from. \
                 Back up the servers, move the files if needed and accept the update"
            }
            HeldReason::Refused => "this server does not accept it",
        };
        let mut lines = vec![format!("{name} keeps its previous catalog entry: {what}.")];
        for detail in self.details.iter().take(MAX_NAMED) {
            let first = detail.problems.first().map_or("", String::as_str);
            lines.push(if detail.server_name.is_empty() {
                first.to_owned()
            } else {
                format!("{}: {first}", label(&detail.server_name))
            });
        }
        if self.details.len() > MAX_NAMED {
            lines.push(format!("and {} more", self.details.len() - MAX_NAMED));
        }
        notice_text(&lines)
    }
}

/// Local changes of a game that no profile could keep when it got its entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotKept {
    /// The game.
    pub game_name: String,
    /// The changes, with what applies instead.
    pub changes: Vec<Difference>,
}

impl NotKept {
    /// The text for admins.
    pub fn notice(&self) -> String {
        let mut lines = vec![format!(
            "{} got its catalog entry, and these local changes could not be moved to a \
             profile:",
            label(&self.game_name)
        )];
        for change in self.changes.iter().take(MAX_NAMED) {
            lines.push(format!("{}: {}", label(&change.location), change.message));
        }
        if self.changes.len() > MAX_NAMED {
            lines.push(format!(
                "and {} more, see the audit log",
                self.changes.len() - MAX_NAMED
            ));
        }
        notice_text(&lines)
    }

    /// The changes of the audit entry: by location, what applies instead.
    fn audited(&self) -> serde_json::Value {
        let mut fields: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for change in &self.changes {
            fields
                .entry(label(&change.location))
                .or_default()
                .push(&change.message);
        }
        fields
            .into_iter()
            .map(|(field, messages)| (field, serde_json::json!({ "after": messages.join("; ") })))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

/// The lines of a notice without control characters.
fn notice_text(lines: &[String]) -> String {
    lines
        .join("\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

/// A game that an internal error kept from its entry; the next run tries again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The game.
    pub game_id: String,
    /// Its name.
    pub game_name: String,
    /// What went wrong.
    pub reason: String,
}

/// What a run did with the games.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Games that follow their entry from now on.
    pub linked: usize,
    /// Games that got a newer entry.
    pub updated: usize,
    /// Games with an entry that somebody edited or unlinked.
    pub left: usize,
    /// Games that changed while the run looked at them; the next one tries again.
    pub busy: usize,
    /// Entries that wait.
    pub held: Vec<Held>,
    /// Games that got an entry and lost local changes to it.
    pub not_kept: Vec<NotKept>,
    /// Games with an internal error.
    pub failed: Vec<Failure>,
    /// The run was canceled before it had looked at every game.
    pub stopped: bool,
}

impl Applied {
    /// Games that changed.
    pub const fn changed(&self) -> usize {
        self.linked + self.updated
    }

    /// The names of the games with an internal error, when there are any.
    pub fn failed_names(&self) -> Option<String> {
        let failed = self.failed.iter().take(MAX_NAMED);
        let names: Vec<String> = failed.map(|f| label(&f.game_name)).collect();
        (!names.is_empty()).then(|| crate::audit::summary::list(&names))
    }

    fn fail(&mut self, game: &GameRow, error: &anyhow::Error) {
        let reason = format!("{error:#}");
        tracing::error!(game = %game.id, reason, "a game cannot get its catalog entry");
        self.failed.push(Failure {
            game_id: game.id.clone(),
            game_name: game.name.clone(),
            reason,
        });
    }
}

impl fmt::Display for Applied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "games updated: {}, linked: {}, waiting: {}, edited or unlinked: {}",
            self.updated,
            self.linked,
            self.held.len(),
            self.left
        )?;
        if self.busy > 0 {
            write!(f, ", postponed: {}", self.busy)?;
        }
        if !self.failed.is_empty() {
            write!(f, ", failed: {}", self.failed.len())?;
        }
        for failure in self.failed.iter().take(MAX_NAMED) {
            write!(f, "; {}: {}", label(&failure.game_name), failure.reason)?;
        }
        Ok(())
    }
}

/// What stands in the way of an entry; `accept_paths` says that somebody agreed to new paths.
fn obstacle(outcome: &Outcome, accept_paths: bool) -> Option<(HeldReason, Vec<HeldDetail>)> {
    if !outcome.servers_with_new_issues.is_empty() {
        let details = outcome
            .servers_with_new_issues
            .iter()
            .map(|server| HeldDetail {
                server_id: Some(server.server_id.clone()),
                server_name: server.server_name.clone(),
                problems: server.problems.clone(),
            })
            .collect();
        return Some((HeldReason::NewIssues, details));
    }
    if !outcome.missing_ports.is_empty() {
        let details = outcome
            .missing_ports
            .iter()
            .map(|missing| HeldDetail {
                server_id: Some(missing.server.id.clone()),
                server_name: missing.server.name.clone(),
                problems: missing
                    .roles
                    .iter()
                    .map(|role| format!("no free {role} port"))
                    .collect(),
            })
            .collect();
        return Some((HeldReason::MissingPorts, details));
    }
    if !accept_paths && outcome.servers > 0 && !outcome.paths_changed.is_empty() {
        let details = vec![HeldDetail {
            server_id: None,
            server_name: String::new(),
            problems: outcome.paths_changed.clone(),
        }];
        return Some((HeldReason::PathsChanged, details));
    }
    None
}

/// How an attempt to apply an entry ended.
#[derive(Debug)]
pub enum Attempt {
    /// The game has it.
    Done(Box<Outcome>),
    /// It waits.
    Held(Held),
}

/// Applies entries to games.
#[derive(Clone)]
pub struct Applier {
    db: Db,
    games: SqlGameRepo,
    records: SqlCatalogRepo,
    links: Links,
    auth: Arc<AuthState>,
    overwrite: bool,
    progress: Progress,
    cancel: CancellationToken,
}

impl Applier {
    /// Applies in `db` with the limits and choices in `settings`; changes are audited by `auth`.
    pub fn new(
        db: &Db,
        settings: Option<&Settings>,
        auth: &Arc<AuthState>,
    ) -> Result<Self, ApiError> {
        let rules = settings.map_or_else(
            || {
                Ok(ProfileRules::with_limit(
                    crate::catalog::profiles::DEFAULT_MAX_FILE_BYTES,
                ))
            },
            ProfileRules::from_settings,
        )?;
        Ok(Self {
            db: db.clone(),
            games: SqlGameRepo::new(db.clone()),
            records: SqlCatalogRepo::new(db.clone()),
            links: Links::new(db, rules).with_settings(settings),
            auth: Arc::clone(auth),
            overwrite: settings
                .and_then(|s| s.get::<bool>(OVERWRITE_SETTING).ok())
                .unwrap_or_default(),
            progress: Progress::detached(),
            cancel: CancellationToken::new(),
        })
    }

    /// Report to `progress`, and end between two games once `cancel` fires.
    #[must_use]
    pub fn for_run(mut self, progress: &Progress, cancel: &CancellationToken) -> Self {
        self.progress = progress.clone();
        self.cancel = cancel.clone();
        self
    }

    /// Bring every entry of `catalog` to the game that follows it, and link the games that may
    /// follow one. An internal error with one game does not hold the others back.
    pub async fn run(&self, catalog: &Catalog) -> anyhow::Result<Applied> {
        let mut applied = Applied::default();
        let managers: BTreeMap<String, GameManager> =
            self.games.linked().await?.into_iter().collect();
        let mut taken: BTreeSet<String> = managers
            .values()
            .filter(|m| m.managed_by == MANAGED_CATALOG)
            .filter_map(|m| m.catalog_entry_id.clone())
            .collect();
        let records: BTreeMap<String, GameCatalogRow> = self
            .records
            .games()
            .await?
            .into_iter()
            .map(|row| (row.game_id.clone(), row))
            .collect();
        let unlinked: BTreeSet<String> = self.games.unlinked().await?.into_iter().collect();
        let games = every_game(&self.games).await?;
        let licenses = SqlGameLicenseRepo::new(self.db.clone()).all().await?;
        self.progress.stage("updating games", Some(games.len()));
        for game in &games {
            if self.cancel.is_cancelled() {
                applied.stopped = true;
                return Ok(applied);
            }
            let (linked, updated, held) = (applied.linked, applied.updated, applied.held.len());
            let done = match managers.get(&game.id) {
                Some(manager) if manager.managed_by == MANAGED_CATALOG => {
                    let entry = manager
                        .catalog_entry_id
                        .as_deref()
                        .and_then(|id| catalog.get(id));
                    match entry {
                        Some(entry)
                            if records
                                .get(&game.id)
                                .is_none_or(|r| r.applied_digest != entry.digest()) =>
                        {
                            // The license counts from now on, also while the update waits. One
                            // that the entry drops goes with the update.
                            let url = entry.eula().map(|eula| eula.url.clone());
                            let mut recorded = Ok(());
                            if url.is_some() && licenses.get(&game.id) != url.as_ref() {
                                recorded = self.set_license(&game.id, url).await;
                            }
                            let stepped = self
                                .step(game, entry, Cause::Update, None, &mut applied)
                                .await;
                            recorded.and(stepped)
                        }
                        Some(entry) => {
                            let url = entry.eula().map(|eula| eula.url.clone());
                            if licenses.get(&game.id) == url.as_ref() {
                                Ok(())
                            } else {
                                self.set_license(&game.id, url).await
                            }
                        }
                        None => Ok(()),
                    }
                }
                Some(_) => Ok(()),
                None => match entry_of(catalog, game) {
                    Some(entry)
                        if !taken.contains(entry.id()) && entry.link_target().fits(game) =>
                    {
                        self.link(
                            game,
                            entry,
                            unlinked.contains(&game.id),
                            &mut taken,
                            &mut applied,
                        )
                        .await
                    }
                    _ => Ok(()),
                },
            };
            let name = &game.name;
            if let Err(error) = done {
                self.progress.error(&format!("{name}: {error:#}"));
                self.progress.count("failed", 1);
                applied.fail(game, &error);
            } else if applied.linked > linked {
                self.progress
                    .info(&format!("{name} follows the catalog now"));
                self.progress.count("linked", 1);
            } else if applied.updated > updated {
                self.progress.info(&format!("updated {name}"));
                self.progress.count("updated", 1);
            } else if applied.held.len() > held {
                self.progress
                    .warn(&format!("the update of {name} has to wait, see the game"));
                self.progress.count("waiting", 1);
            }
            self.progress.advance(1);
        }
        let open: BTreeSet<String> = (applied.held.iter().map(|h| h.game_id.clone()))
            .chain(applied.failed.iter().map(|f| f.game_id.clone()))
            .collect();
        for game in &games {
            if records
                .get(&game.id)
                .is_some_and(|r| !r.held_digest.is_empty())
                && !open.contains(&game.id)
                && let Err(error) = self.release(&game.id).await
            {
                applied.fail(game, &error);
            }
        }
        Ok(applied)
    }

    /// Records the license of an entry whose definition the game already has, or does not get
    /// yet.
    async fn set_license(&self, game: &str, url: Option<String>) -> anyhow::Result<()> {
        let (licenses, game) = (SqlGameLicenseRepo::new(self.db.clone()), game.to_owned());
        self.db
            .tx(move |tx| Box::pin(async move { licenses.set_in(tx, &game, url.as_deref()).await }))
            .await?;
        Ok(())
    }

    /// Link `game` to `entry` unless somebody edited or unlinked it.
    async fn link(
        &self,
        game: &GameRow,
        entry: &CatalogGame,
        unlinked: bool,
        taken: &mut BTreeSet<String>,
        applied: &mut Applied,
    ) -> anyhow::Result<()> {
        let (untouched, version) = self.untouched(game, entry).await?;
        if unlinked || !(untouched || self.overwrite) {
            applied.left += 1;
            return Ok(());
        }
        taken.insert(entry.id().to_owned());
        let cause = Cause::Link {
            owner: None,
            unasked: true,
            edited: !untouched,
        };
        self.step(game, entry, cause, Some(version), applied).await
    }

    /// Whether nobody edited `game`, and the version of its default profile that says so.
    pub async fn untouched(
        &self,
        game: &GameRow,
        entry: &CatalogGame,
    ) -> anyhow::Result<(bool, i64)> {
        let default = SqlProfileRepo::new(self.db.clone())
            .default_for_game(&game.id)
            .await?;
        let check = SqlGameFileRepo::new(self.db.clone())
            .check(&game.id)
            .await?;
        let released = released(entry.id());
        let same_check = check.is_none_or(|row| {
            entry
                .version_check()
                .is_some_and(|c| same_check(&row, &c.allowed_download_hosts, &c.config))
                || released
                    .as_ref()
                    .and_then(|r| r.check.as_ref())
                    .is_some_and(|c| same_check(&row, &c.allowed_download_hosts, &c.config))
        });
        let Some(row) = default else {
            return Ok((same_check, 0));
        };
        let Ok(definition) = Definition::from_json(&row.definition_json) else {
            return Ok((false, row.version));
        };
        if unfilled(&definition) {
            return Ok((same_check, row.version));
        }
        let plain = plain(definition);
        let own = Systems::of(game);
        let of_entry = Systems {
            windows: entry.info().supports_windows,
            linux: entry.info().supports_linux,
        };
        let same = |other: Definition, systems: Systems| {
            // The systems of a Steam game come from Steam.
            plain == self::plain(other)
                && (own == systems || game.source_kind == GameSource::Steam.as_str())
        };
        let unedited = same(entry.checked().definition.clone(), of_entry)
            || released.is_some_and(|r| same(r.definition, r.systems));
        Ok((same_check && unedited, row.version))
    }

    async fn step(
        &self,
        game: &GameRow,
        entry: &CatalogGame,
        cause: Cause,
        version: Option<i64>,
        applied: &mut Applied,
    ) -> anyhow::Result<()> {
        let links = matches!(cause, Cause::Link { .. });
        match self
            .attempt(game, &entry.link_target(), cause, version, false)
            .await
        {
            Ok(Attempt::Done(outcome)) => {
                let (action, what) = if links {
                    applied.linked += 1;
                    ("game.catalog_link", "linked")
                } else {
                    applied.updated += 1;
                    ("game.catalog_update", "updated")
                };
                let mut summary = format!(
                    "{what} {} {} the catalog entry {}; {} servers get it at their next start",
                    label(&game.name),
                    if links { "to" } else { "from" },
                    entry.id(),
                    outcome.servers
                );
                let mut lost = None;
                if !outcome.not_moved.is_empty() {
                    let not_kept = NotKept {
                        game_name: game.name.clone(),
                        changes: outcome.not_moved,
                    };
                    summary.push_str("; local changes that no profile can keep are lost");
                    lost = Some(not_kept.audited());
                    applied.not_kept.push(not_kept);
                }
                let mut event = AuditEvent::new(action, AuditActor::System { name: JOB_NAME })
                    .target("game", &game.id)
                    .summary(summary);
                if let Some(changes) = lost {
                    event = event.changes(changes);
                }
                self.auth.audit(event);
            }
            Ok(Attempt::Held(held)) => applied.held.push(held),
            // Somebody changed the game at the same time.
            Err(ApiError::Conflict(reason)) => {
                tracing::info!(game = %game.id, reason, "a catalog update is postponed");
                applied.busy += 1;
            }
            Err(ApiError::Internal(error)) => {
                return Err(error).with_context(|| format!("applying the entry {}", entry.id()));
            }
            Err(error) => {
                let held = Held {
                    game_id: game.id.clone(),
                    game_name: game.name.clone(),
                    digest: entry.digest().to_owned(),
                    reason: HeldReason::Refused,
                    details: vec![HeldDetail {
                        server_id: None,
                        server_name: String::new(),
                        problems: vec![error.to_string()],
                    }],
                };
                let stored = self.hold(&held).await;
                applied.held.push(held);
                stored?;
            }
        }
        Ok(())
    }

    /// Give `game` the entry `target` unless something stands in the way. With `version` the
    /// default profile must still have it. `accept_paths` says that somebody agreed to files in
    /// another place.
    pub async fn attempt(
        &self,
        game: &GameRow,
        target: &LinkTarget,
        cause: Cause,
        version: Option<i64>,
        accept_paths: bool,
    ) -> Result<Attempt, ApiError> {
        let found = Arc::new(Mutex::new(None));
        let approve: Gate = {
            let found = Arc::clone(&found);
            Box::new(move |outcome| {
                if version.is_some_and(|v| v != outcome.default_version) {
                    return Err(ApiError::Conflict("the default profile changed".into()));
                }
                match obstacle(outcome, accept_paths) {
                    None => Ok(()),
                    Some(obstacle) => {
                        *found.lock().unwrap_or_else(PoisonError::into_inner) = Some(obstacle);
                        Err(ApiError::Coded {
                            status: axum::http::StatusCode::CONFLICT,
                            code: HELD_CODE,
                            message: "the update would leave servers worse than before".into(),
                        })
                    }
                }
            })
        };
        let result = self
            .links
            .replace_default(game, target, cause, false, approve)
            .await;
        let obstacle = found.lock().unwrap_or_else(PoisonError::into_inner).take();
        match (result, obstacle) {
            (Ok(outcome), _) => Ok(Attempt::Done(Box::new(outcome))),
            (Err(_), Some((reason, details))) => {
                let held = Held {
                    game_id: game.id.clone(),
                    game_name: game.name.clone(),
                    digest: target.digest.clone(),
                    reason,
                    details,
                };
                self.hold(&held).await.map_err(ApiError::internal)?;
                Ok(Attempt::Held(held))
            }
            (Err(error), None) => Err(error),
        }
    }

    /// Record that an entry waits; the time says since when this one does.
    async fn hold(&self, held: &Held) -> anyhow::Result<()> {
        let details = serde_json::to_string(&held.details)?;
        let (records, held) = (self.records.clone(), held.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    let mut row = records
                        .game_in(tx, &held.game_id)
                        .await?
                        .unwrap_or_else(|| GameCatalogRow {
                            game_id: held.game_id.clone(),
                            ..GameCatalogRow::default()
                        });
                    let known = row.held_digest == held.digest;
                    row.held_digest = held.digest;
                    held.reason.as_str().clone_into(&mut row.held_reason);
                    row.held_details = details;
                    if !known || row.held_at.is_none() {
                        row.held_at = Some(timestamp(now()));
                    }
                    records.put_game_in(tx, &row).await
                })
            })
            .await?;
        Ok(())
    }

    /// Nothing waits for the game any more.
    async fn release(&self, game_id: &str) -> anyhow::Result<()> {
        let (records, id) = (self.records.clone(), game_id.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    match records.game_in(tx, &id).await? {
                        Some(row) => records.put_game_in(tx, &row.released()).await,
                        None => Ok(()),
                    }
                })
            })
            .await?;
        Ok(())
    }
}

/// An entry as earlier releases added it.
pub struct Released {
    /// Its systems.
    pub systems: Systems,
    definition: Definition,
    /// Its version check.
    pub check: Option<EntryCheck>,
}

/// `id` as earlier releases added it.
pub fn released(id: &str) -> Option<Released> {
    #[derive(Deserialize)]
    struct Document {
        definition: serde_json::Value,
        version_check: Option<EntryCheck>,
    }
    let (_, systems, text) = RELEASED.iter().find(|(known, ..)| *known == id)?;
    let document: Document = serde_json::from_str(text).ok()?;
    Some(Released {
        systems: *systems,
        definition: Definition::from_json(&document.definition.to_string()).ok()?,
        check: document.version_check,
    })
}

/// A definition without the extra arguments, which an admin adds to a default without making it
/// another game.
fn plain(mut definition: Definition) -> Definition {
    for step in &mut definition.launch {
        step.extra_args.clear();
    }
    definition
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::link::NewIssues;

    #[test]
    fn the_released_documents_can_be_compared() {
        for (id, ..) in RELEASED {
            let document = released(id).expect(id);
            assert_eq!(document.definition.launch.len(), 1);
            assert!(document.check.is_some());
        }
    }

    #[test]
    fn a_problem_outranks_new_paths_and_only_paths_can_be_accepted() {
        let mut outcome = Outcome {
            servers: 1,
            paths_changed: vec!["resources.world: a -> b".to_owned()],
            ..Outcome::default()
        };
        let reason = |o: &Outcome, accept| obstacle(o, accept).map(|(reason, _)| reason);
        assert_eq!(reason(&outcome, false), Some(HeldReason::PathsChanged));
        assert_eq!(reason(&outcome, true), None);
        outcome.servers_with_new_issues.push(NewIssues {
            server_id: "s".to_owned(),
            server_name: "S".to_owned(),
            problems: vec!["bad".to_owned()],
        });
        assert_eq!(reason(&outcome, true), Some(HeldReason::NewIssues));
        outcome.servers = 0;
        outcome.servers_with_new_issues.clear();
        assert_eq!(reason(&outcome, false), None);
    }

    #[test]
    fn a_notice_lists_what_was_lost_and_says_where_the_rest_is() {
        let lost = NotKept {
            game_name: "Game".to_owned(),
            changes: (0..MAX_NAMED + 2)
                .map(|i| Difference {
                    location: format!("ports.p{i:02}\u{7}"),
                    message: "the ports of the game apply".to_owned(),
                })
                .collect(),
        };
        let text = lost.notice();
        assert!(text.contains("ports.p00"), "{text}");
        assert!(!text.contains("ports.p11"), "{text}");
        assert!(text.contains("and 2 more"), "{text}");
        assert!(!text.contains('\u{7}'), "{text}");
        assert_eq!(
            lost.audited().as_object().map(serde_json::Map::len),
            Some(12)
        );
    }

    #[test]
    fn a_notice_names_the_servers_and_holds_no_control_characters() {
        let held = Held {
            game_id: "g".to_owned(),
            game_name: "Game".to_owned(),
            digest: "d".to_owned(),
            reason: HeldReason::NewIssues,
            details: vec![HeldDetail {
                server_id: Some("s".to_owned()),
                server_name: "Alpha\u{7}".to_owned(),
                problems: vec!["launch[0]: bad".to_owned()],
            }],
        };
        let text = held.notice();
        assert!(text.contains("Alpha"), "{text}");
        assert!(text.contains("launch[0]: bad"), "{text}");
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'));
    }
}
