//! Linking a game to a catalog entry and replacing the default definition of a linked game.
//!
//! The default profile of a linked game belongs to the catalog. Everything local lives in the
//! layers above it, so a change of the default has to leave those layers in force: patches of
//! renamed elements move to the new names, and on linking, what the edited default said
//! differently from the entry becomes a shared profile. All of it is one transaction.
//!
//! A server whose host holds its current profile still does so afterward, because its
//! effective configuration is the same or changed with the default only, as with any edit of a
//! default. [`restamp`] keeps the record of `servers::host_profile` in step.
//!
//! No layer can hold ports, so a server gets ports for the roles the new definition adds in the
//! same transaction, as far as its host has free ones.

use std::collections::{BTreeMap, HashMap};

use gw_db::repo::game_servers::{
    GameServerRepo, GameServerRow, HOST_PROFILE_OLDER, HostProfile, SqlGameServerRepo,
};
use gw_db::repo::games::{GameManager, GameRepo, GameRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::grants::SqlGrantRepo;
use gw_db::repo::profiles::{
    KIND_DEFAULT, KIND_SHARED, ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo,
};
use gw_db::{Db, DbError, Tx, new_id};
use gw_gamedef::{Definition, Difference, Kept, ProfileOverlay, overlay_between};

use super::builtin::{BuiltinGame, Builtins};
use super::entry::{CheckedEntry, Entry};
use super::profiles::{ProfileLayers, ProfileRules, game_linked, stored_overlay};
use super::rename::Names;
use super::source::GameSource;
use crate::auth::{now, timestamp};
use crate::error::ApiError;
use crate::rbac::Scope;
use crate::rbac::manage::grant_owner_in;
use crate::servers::config::host_os;
use crate::servers::host_profile::{paths_before_records, process_hash};
use crate::servers::ports::{AddedPorts, PortFiller};
use crate::servers::service::ServerService;

/// Name of the shared profile that takes the local differences.
const LOCAL_PROFILE_NAME: &str = "Local changes";
/// Most differences a report lists.
const MAX_LISTED: usize = 200;

/// A checked entry a game can follow.
#[derive(Debug, Clone)]
pub struct LinkTarget {
    /// Who manages a game that follows it: `catalog` or `upstream`.
    pub managed_by: &'static str,
    /// The entry.
    pub entry: Entry,
    /// Its parsed definition.
    pub definition: Definition,
}

impl LinkTarget {
    /// An entry of the game catalog that passed [`Entry::check`].
    pub fn catalog(entry: &Entry, checked: &CheckedEntry) -> Self {
        Self {
            managed_by: MANAGED_CATALOG,
            entry: entry.clone(),
            definition: checked.definition.clone(),
        }
    }

    fn manager(&self) -> GameManager {
        GameManager::linked(self.managed_by, &self.entry.id)
    }

    /// Whether `game` can follow the entry: the same source, and for Steam the same server app.
    fn fits(&self, game: &GameRow) -> bool {
        self.entry.source().as_str() == game.source_kind
            && (self.entry.source() != GameSource::Steam
                || self.entry.steam_server_app_id == game.steam_server_app_id)
    }
}

/// The entry for `game`: the one asked for, else the one with its Steam server app id, else the
/// one with its slug.
pub fn target_for(
    builtins: &Builtins,
    game: &GameRow,
    entry_id: Option<&str>,
) -> Result<LinkTarget, ApiError> {
    let by_app = game.steam_server_app_id.and_then(|app| {
        builtins
            .list()
            .iter()
            .find(|b| b.entry().steam_server_app_id == Some(app))
    });
    let found = entry_id
        .map_or_else(
            || by_app.or_else(|| builtins.get(&game.slug)),
            |id| builtins.get(id),
        )
        .map(BuiltinGame::link_target)
        .ok_or_else(|| ApiError::not_found("the catalog has no entry for this game"))?;
    if found.fits(game) {
        Ok(found)
    } else {
        Err(ApiError::Conflict(
            "the catalog entry is for another game: its source or Steam server app differs".into(),
        ))
    }
}

/// Why the default definition is replaced.
#[derive(Debug, Clone)]
pub enum Cause {
    /// The game starts to follow the entry; local differences move to the layers above.
    Link {
        /// Owner of the new shared profile.
        owner: Option<String>,
    },
    /// The entry changed; the game already follows it.
    Update,
}

/// What replacing the default definition does.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// Version of the default profile it started from; 0 when the game had none.
    pub default_version: i64,
    /// The local differences that move to a new shared profile.
    pub moved: Option<ProfileOverlay>,
    /// Id of the new shared profile, once written.
    pub shared_profile_id: Option<String>,
    /// Servers of the game.
    pub servers: usize,
    /// Servers that inherit from the new shared profile from now on.
    pub servers_assigned: usize,
    /// Stored shared and server profiles that are rewritten.
    pub profiles_changed: usize,
    /// Servers whose configuration has problems it did not have before; saves and installs of
    /// them fail until someone fixes the profile.
    pub servers_with_new_issues: Vec<String>,
    /// Servers that need ports the entry adds and for which their host has none.
    pub missing_ports: Vec<MissingPorts>,
    /// What no profile can keep, with what applies instead.
    pub not_moved: Vec<Difference>,
}

/// A server without a port that its game needs from now on.
#[derive(Debug, Clone)]
pub struct MissingPorts {
    /// The server.
    pub server: GameServerRow,
    /// The roles without a port, such as `rcon`.
    pub roles: Vec<&'static str>,
}

/// A game with everything that hangs on its default definition.
struct Snapshot {
    default: Option<ProfileRow>,
    overlays: Vec<ProfileRow>,
    servers: Vec<(GameServerRow, HostProfile)>,
    /// Operating systems of their hosts, by host id.
    systems: HashMap<String, String>,
    ports: PortFiller,
}

/// The writes that replace a default definition.
struct Plan {
    default: ProfileRow,
    expected: Option<i64>,
    shared: Option<ProfileRow>,
    changed: Vec<(ProfileRow, i64)>,
    assigned: Vec<String>,
    hosts: Vec<(String, HostProfile)>,
    ports: Vec<AddedPorts>,
    outcome: Outcome,
}

/// What is known about a host after the hash of its server's profile went from `old` to `new`
/// without anything new for the host. A host that was behind must stay behind. When its old
/// hash now means something else it gets one of its own: what it holds is old, but whole.
pub fn restamp(host: &HostProfile, old: &str, new: &str) -> HostProfile {
    let hash = |known: &str| {
        if known == old {
            new.to_owned()
        } else if known == new {
            HOST_PROFILE_OLDER.to_owned()
        } else {
            known.to_owned()
        }
    };
    HostProfile {
        host_profile_hash: hash(&host.host_profile_hash),
        sent_profile_hash: hash(&host.sent_profile_hash),
        ..host.clone()
    }
}

/// A default profile that was never filled in has nothing to keep.
fn unfilled(definition: &Definition) -> bool {
    definition.resources.is_empty() && definition.launch.is_empty()
}

fn document(overlay: &ProfileOverlay) -> Result<String, ApiError> {
    serde_json::to_string(overlay).map_err(ApiError::internal)
}

impl Plan {
    fn new(
        game: &GameRow,
        mut before: Snapshot,
        target: &LinkTarget,
        cause: &Cause,
        rules: ProfileRules,
    ) -> Result<Self, ApiError> {
        let at = timestamp(now());
        let checked = rules.check_default(&target.entry.definition)?;
        let next = &target.definition;
        let old = match &before.default {
            Some(row) => ProfileLayers::parse(row, None)?.game_default,
            None => Definition::empty(),
        };
        let mut outcome = Outcome {
            default_version: before.default.as_ref().map_or(0, |row| row.version),
            servers: before.servers.len(),
            ..Outcome::default()
        };
        let names = Names::new(&target.entry.changes, &old, next);
        let kept = match cause {
            Cause::Update => Kept::default(),
            Cause::Link { .. } if unfilled(&old) => {
                let mut old = old.clone();
                old.resources.clone_from(&next.resources);
                old.launch.clone_from(&next.launch);
                if unfilled_rest(&old, next) {
                    Kept::default()
                } else {
                    overlay_between(next, &old)
                }
            }
            Cause::Link { .. } => overlay_between(next, &names.renamed(old.clone())),
        };
        outcome.not_moved = kept.lost;
        let beneath = (kept.overlay != ProfileOverlay::default()).then_some(kept.overlay);

        // Every profile above the old default was written for it, so the differences go below
        // each of them. The new shared profile is for the servers that have none.
        let mut documents: HashMap<String, (ProfileOverlay, ProfileOverlay)> = HashMap::new();
        let mut changed = Vec::new();
        for row in &before.overlays {
            let stored = stored_overlay(row)?;
            let carried = names.carry(stored.clone());
            let label = if row.kind == KIND_SHARED {
                "a shared profile"
            } else {
                "a server's own profile"
            };
            let mut lost: Vec<Difference> = carried
                .taken
                .iter()
                .map(|element| Difference {
                    location: element.to_string(),
                    message: "already has a value at the new name, which applies".to_owned(),
                })
                .chain(carried.removed.iter().map(|element| Difference {
                    location: element.to_string(),
                    message: "the entry removed it".to_owned(),
                }))
                .collect();
            let mut overlay = carried.overlay;
            if row.kind == KIND_SHARED
                && let Some(beneath) = &beneath
            {
                let merged = overlay.with_beneath(beneath.clone());
                overlay = merged.overlay;
                lost.extend(merged.lost);
            }
            outcome
                .not_moved
                .extend(lost.into_iter().map(|d| Difference {
                    location: format!("{label}: {}", d.location),
                    message: d.message,
                }));
            if overlay != stored {
                let json = document(&overlay)?;
                rules.parse_overlay(&serde_json::from_str(&json).map_err(ApiError::internal)?)?;
                changed.push((
                    ProfileRow {
                        definition_json: json,
                        schema_version: i64::from(overlay.schema_version),
                        updated_at: at.clone(),
                        ..row.clone()
                    },
                    row.version,
                ));
            }
            documents.insert(row.id.clone(), (stored, overlay));
        }
        outcome.profiles_changed = changed.len();
        outcome.not_moved.sort();
        outcome.not_moved.dedup();
        outcome.not_moved.truncate(MAX_LISTED);

        let shared = match (&beneath, cause) {
            (Some(overlay), Cause::Link { owner }) => {
                let json = document(overlay)?;
                rules.parse_overlay(&serde_json::from_str(&json).map_err(ApiError::internal)?)?;
                Some(ProfileRow {
                    id: new_id(),
                    game_id: game.id.clone(),
                    kind: KIND_SHARED.to_owned(),
                    name: LOCAL_PROFILE_NAME.to_owned(),
                    owner_id: owner.clone(),
                    allow_auto_delete: false,
                    origin: ORIGIN_NATIVE.to_owned(),
                    review_required: false,
                    definition_json: json,
                    schema_version: i64::from(overlay.schema_version),
                    version: 1,
                    created_at: at.clone(),
                    updated_at: at.clone(),
                })
            }
            _ => None,
        };

        let (mut assigned, mut hosts, mut ports) = (Vec::new(), Vec::new(), Vec::new());
        let nothing = (ProfileOverlay::default(), ProfileOverlay::default());
        for (server, host) in &before.servers {
            let own = documents
                .get(&server.override_profile_id)
                .unwrap_or(&nothing);
            let inherited = server
                .shared_profile_id
                .as_ref()
                .and_then(|id| documents.get(id));
            let (shared_before, shared_after) = match inherited {
                Some((before, after)) => (Some(before.clone()), Some(after.clone())),
                None => (None, beneath.clone()),
            };
            if server.shared_profile_id.is_none() && shared.is_some() {
                assigned.push(server.id.clone());
            }
            let was = ProfileLayers {
                game_default: old.clone(),
                shared: shared_before,
            };
            let is = ProfileLayers {
                game_default: next.clone(),
                shared: shared_after,
            };
            let (was_effective, is_effective) = (was.effective(&own.0), is.effective(&own.1));
            if is_effective.issues.len() > was_effective.issues.len() {
                outcome.servers_with_new_issues.push(server.id.clone());
            }
            let mut stamped = restamp(
                host,
                &process_hash(&was.game_default, &was_effective.resolved),
                &process_hash(&is.game_default, &is_effective.resolved),
            );
            // The files stay where they are, and the new default does not tell where that is.
            let os = before.systems.get(&server.host_id);
            if host.held().is_none()
                && ServerService::has_files(server)
                && let Some(os) = os.and_then(|os| host_os(os))
            {
                stamped.set_held(&paths_before_records(
                    &was.game_default,
                    &was_effective.resolved,
                    os,
                ));
            }
            if server.delete_requested_at.is_none() {
                let (added, missing) = before.ports.fill(server, &old, next)?;
                ports.extend(added);
                if !missing.is_empty() {
                    outcome.missing_ports.push(MissingPorts {
                        server: server.clone(),
                        roles: missing,
                    });
                }
            }
            if stamped != *host {
                hosts.push((server.id.clone(), stamped));
            }
        }
        outcome.servers_assigned = assigned.len();
        outcome.moved = beneath;

        let expected = before.default.as_ref().map(|row| row.version);
        let default = match before.default {
            Some(row) => ProfileRow {
                definition_json: checked.json,
                schema_version: checked.schema_version,
                origin: ORIGIN_NATIVE.to_owned(),
                review_required: false,
                updated_at: at,
                ..row
            },
            None => ProfileRow {
                id: new_id(),
                game_id: game.id.clone(),
                kind: KIND_DEFAULT.to_owned(),
                name: format!("{} default", game.name),
                owner_id: None,
                allow_auto_delete: false,
                origin: ORIGIN_NATIVE.to_owned(),
                review_required: false,
                definition_json: checked.json,
                schema_version: checked.schema_version,
                version: 1,
                created_at: at.clone(),
                updated_at: at,
            },
        };
        Ok(Self {
            default,
            expected,
            shared,
            changed,
            assigned,
            hosts,
            ports,
            outcome,
        })
    }
}

/// Whether `old`, with the resources and steps of `next`, says nothing of its own.
fn unfilled_rest(old: &Definition, next: &Definition) -> bool {
    let empty = Definition::empty();
    *old == Definition {
        resources: next.resources.clone(),
        launch: next.launch.clone(),
        ..empty
    }
}

/// Links games and writes the default profile of linked ones.
#[derive(Clone)]
pub struct Links {
    db: Db,
    rules: ProfileRules,
    games: SqlGameRepo,
    profiles: SqlProfileRepo,
    servers: SqlGameServerRepo,
    grants: SqlGrantRepo,
}

/// Decides whether to go ahead, with everything known about the change.
pub type Gate = Box<dyn FnOnce(&Outcome) -> Result<(), ApiError> + Send>;

impl Links {
    /// Links in `db` with the size limits of `rules`.
    pub fn new(db: &Db, rules: ProfileRules) -> Self {
        Self {
            db: db.clone(),
            rules,
            games: SqlGameRepo::new(db.clone()),
            profiles: SqlProfileRepo::new(db.clone()),
            servers: SqlGameServerRepo::new(db.clone()),
            grants: SqlGrantRepo::new(db.clone()),
        }
    }

    async fn snapshot(&self, tx: &mut Tx, game_id: &str) -> Result<Snapshot, DbError> {
        let (mut servers, mut systems) = (Vec::new(), HashMap::new());
        let mut ports = PortFiller::default();
        for server in self.servers.of_game_in(tx, game_id).await? {
            let host = self.servers.host_profile_in(tx, &server.id).await?;
            if !systems.contains_key(&server.host_id) {
                let place = self
                    .servers
                    .placement_in(tx, game_id, &server.host_id)
                    .await?;
                systems.insert(server.host_id.clone(), place.os);
                ports.read_host(tx, &self.db, &server.host_id).await?;
            }
            servers.push((server, host));
        }
        Ok(Snapshot {
            default: self.profiles.default_for_game_in(tx, game_id).await?,
            overlays: self.profiles.overlays_of_game_in(tx, game_id).await?,
            servers,
            systems,
            ports,
        })
    }

    /// Replace the default definition of `game` with the one of `target`. `approve` sees the
    /// outcome before anything is written; an error of it writes nothing. With `dry_run` nothing
    /// is written either way.
    ///
    /// [`Cause::Link`] needs a local game, [`Cause::Update`] one that follows this entry.
    pub async fn replace_default(
        &self,
        game: &GameRow,
        target: &LinkTarget,
        cause: Cause,
        dry_run: bool,
        approve: Gate,
    ) -> Result<Outcome, ApiError> {
        let (links, game, target) = (self.clone(), game.clone(), target.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    let manager = links.games.manager_in(tx, &game.id).await?;
                    match &cause {
                        Cause::Link { .. } if manager.is_linked() => {
                            return Ok(Err(ApiError::Coded {
                                status: axum::http::StatusCode::CONFLICT,
                                code: "game_linked",
                                message: "the game already follows a catalog; unlink it first"
                                    .into(),
                            }));
                        }
                        Cause::Update if manager != target.manager() => {
                            return Ok(Err(ApiError::Conflict(
                                "the game does not follow this catalog entry".into(),
                            )));
                        }
                        _ => {}
                    }
                    let before = links.snapshot(tx, &game.id).await?;
                    // Nothing is written yet, so an error may end the transaction normally.
                    let plan = match Plan::new(&game, before, &target, &cause, links.rules)
                        .and_then(|plan| {
                            approve(&plan.outcome)?;
                            Ok(plan)
                        }) {
                        Ok(plan) => plan,
                        Err(error) => return Ok(Err(error)),
                    };
                    if dry_run {
                        return Ok(Ok(plan.outcome));
                    }
                    links.write(tx, &game.id, &target, plan).await.map(Ok)
                })
            })
            .await
            .map_err(link_error)?
    }

    async fn write(
        &self,
        tx: &mut Tx,
        game_id: &str,
        target: &LinkTarget,
        plan: Plan,
    ) -> Result<Outcome, DbError> {
        let at = plan.default.updated_at.clone();
        self.profiles
            .write_managed_default_in(tx, &plan.default, plan.expected)
            .await?;
        self.games
            .set_manager_in(tx, game_id, &target.manager(), &at)
            .await?;
        for (row, version) in &plan.changed {
            self.profiles.update_in(tx, row, *version).await?;
        }
        let mut outcome = plan.outcome;
        if let Some(shared) = &plan.shared {
            self.profiles.create_in(tx, shared).await?;
            if let Some(owner) = &shared.owner_id {
                let key = Scope::profile(shared.id.clone()).key().clone();
                grant_owner_in(tx, &self.grants, &key, owner).await?;
            }
            for server in &plan.assigned {
                self.servers
                    .set_shared_profile_in(tx, server, &shared.id, &at)
                    .await?;
            }
            outcome.shared_profile_id = Some(shared.id.clone());
        }
        for (server, host) in &plan.hosts {
            self.servers.set_host_profile_in(tx, server, host).await?;
        }
        for added in &plan.ports {
            PortFiller::store(tx, &self.db, added).await?;
        }
        Ok(outcome)
    }

    /// Make the default profile of a linked game a local, editable copy. Answers with the
    /// entry it followed.
    pub async fn unlink(&self, game_id: &str) -> Result<GameManager, ApiError> {
        let (games, id) = (self.games.clone(), game_id.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    let manager = games.manager_in(tx, &id).await?;
                    if !manager.is_linked() {
                        return Ok(Err(ApiError::Conflict(
                            "the game does not follow a catalog".into(),
                        )));
                    }
                    games
                        .set_manager_in(tx, &id, &GameManager::local(), &timestamp(now()))
                        .await?;
                    Ok(Ok(manager))
                })
            })
            .await
            .map_err(link_error)?
    }

    /// The managers of the linked games by game id; every other game is local.
    pub async fn managers(db: &Db) -> Result<BTreeMap<String, GameManager>, ApiError> {
        Ok(SqlGameRepo::new(db.clone())
            .linked()
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .collect())
    }
}

fn link_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("no such game"),
        DbError::Conflict => {
            ApiError::Conflict("another game already follows this catalog entry".into())
        }
        DbError::VersionConflict => {
            ApiError::Conflict("a profile or port of the game changed meanwhile; try again".into())
        }
        DbError::GameLinked => game_linked(),
        other => ApiError::internal(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(held: &str, sent: &str) -> HostProfile {
        HostProfile {
            host_profile_hash: held.to_owned(),
            sent_profile_hash: sent.to_owned(),
            host_configured: true,
            ..HostProfile::default()
        }
    }

    #[test]
    fn a_host_in_step_stays_in_step_and_one_behind_stays_behind() {
        assert_eq!(restamp(&host("a", "a"), "a", "b"), host("b", "b"));
        assert_eq!(restamp(&host("", ""), "", ""), host("", ""));
        assert_eq!(restamp(&host("old", "a"), "a", "b"), host("old", "b"));
        // It held what the new profile looks like, but over another default.
        assert_eq!(
            restamp(&host("b", "b"), "a", "b"),
            host(HOST_PROFILE_OLDER, HOST_PROFILE_OLDER)
        );
    }
}
