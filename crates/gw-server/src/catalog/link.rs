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
//! No layer can hold ports, so a server gets ports for the roles the new definition adds, and the
//! transports a role speaks from now on, in the same transaction, as far as its host has free ones.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use gw_db::repo::catalog_dismissed::{
    DismissedRepo, DismissedRow, EntryKeys, ExistingGame, SqlDismissedRepo,
};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo, VersionCheckRow};
use gw_db::repo::game_servers::{
    GameServerRepo, GameServerRow, HOST_PROFILE_OLDER, HostProfile, SqlGameServerRepo,
};
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo};
use gw_db::repo::games::{GameManager, GameRepo, GameRow, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::grants::SqlGrantRepo;
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::profiles::{
    KIND_DEFAULT, KIND_SHARED, ORIGIN_NATIVE, ProfileRepo, ProfileRow, SqlProfileRepo,
};
use gw_db::{Db, DbError, Tx, TxFuture, new_id};
use gw_gamedef::backup::BackupSpec;
use gw_gamedef::{
    Definition, Difference, Issue, Kept, LaunchStep, Os, ProfileOverlay, first_start_step,
    overlay_between, primary_step,
};

use super::collection::{Catalog, CatalogGame};
use super::details::{Chosen, Preference};
use super::entry::{CheckedEntry, Entry};
use super::follow::Followed;
use super::profiles::{ProfileLayers, ProfileRules, game_linked, stored_overlay};
use super::rename::Names;
use super::source::GameSource;
use super::steam::client::DEFAULT_BRANCH;
use super::systems::Systems;
use crate::auth::{now, timestamp};
use crate::error::ApiError;
use crate::rbac::Scope;
use crate::rbac::manage::grant_owner_in;
use crate::servers::config::host_os;
use crate::servers::host_profile::{definition_hash, paths_before_records, process_hash};
use crate::servers::ports::{AddedPorts, PortFiller};
use crate::servers::service::ServerService;
use crate::settings::Settings;

/// Name of the shared profile that takes the local differences.
const LOCAL_PROFILE_NAME: &str = "Local changes";
/// Most differences a report lists.
const MAX_LISTED: usize = 200;

/// A checked entry a game can follow.
#[derive(Debug, Clone)]
pub struct LinkTarget {
    /// The entry.
    pub entry: Entry,
    /// Its checked parts.
    pub checked: CheckedEntry,
    /// Lowest Woven version that can run its definition.
    pub min_woven: semver::Version,
    /// Names this version of the entry.
    pub digest: String,
}

impl LinkTarget {
    /// A game of the catalog.
    pub fn catalog(game: &CatalogGame) -> Self {
        Self {
            entry: game.entry().clone(),
            checked: game.checked().clone(),
            min_woven: game.min_woven().clone(),
            digest: game.digest().to_owned(),
        }
    }

    fn manager(&self) -> GameManager {
        GameManager::linked(MANAGED_CATALOG, &self.entry.id)
    }

    /// Whether `game` can follow the entry: the same source, and for Steam the same server app.
    pub fn fits(&self, game: &GameRow) -> bool {
        self.is_of(&game.source_kind, game.steam_server_app_id)
    }

    /// Whether the entry is for a game from `source_kind` with this Steam server app.
    pub fn is_of(&self, source_kind: &str, steam_server_app_id: Option<i64>) -> bool {
        self.entry.source().as_str() == source_kind
            && (self.entry.source() != GameSource::Steam
                || self.entry.steam_server_app_id == steam_server_app_id)
    }

    /// What names the entry among the games and the removed ones.
    pub fn keys(&self) -> EntryKeys {
        EntryKeys {
            entry_id: Some(self.entry.id.clone()),
            steam_server_app_id: self.entry.steam_server_app_id,
            slug: Some(self.checked.game.slug.clone()),
        }
    }
}

/// The entry for `game`: the one asked for, else the `former` one that it followed until somebody
/// unlinked it, else the one with its Steam server app id, else the one with its slug.
pub fn target_for(
    catalog: &Catalog,
    game: &GameRow,
    entry_id: Option<&str>,
    former: Option<&GameManager>,
) -> Result<LinkTarget, ApiError> {
    let former = || {
        let former = former.filter(|former| former.managed_by == MANAGED_CATALOG)?;
        let entry = catalog.get(former.catalog_entry_id.as_deref()?)?;
        entry.link_target().fits(game).then_some(entry)
    };
    let found = entry_id
        .map_or_else(
            || former().or_else(|| entry_of(catalog, game)),
            |id| catalog.get(id),
        )
        .map(CatalogGame::link_target)
        .ok_or_else(|| ApiError::not_found("the catalog has no entry for this game"))?;
    if found.fits(game) {
        Ok(found)
    } else {
        Err(ApiError::Conflict(
            "the catalog entry is for another game: its source or Steam server app differs".into(),
        ))
    }
}

/// The entry with the Steam server app of `game`, else the one with its slug.
pub fn entry_of<'a>(catalog: &'a Catalog, game: &GameRow) -> Option<&'a CatalogGame> {
    game.steam_server_app_id
        .and_then(|app| catalog.by_server_app(app))
        .or_else(|| catalog.get(&game.slug))
}

/// Why the default definition is replaced.
#[derive(Debug, Clone)]
pub enum Cause {
    /// The game starts to follow the entry; local differences move to the layers above.
    Link {
        /// Owner of the new shared profile.
        owner: Option<String>,
        /// Nobody asked for it, so a game that somebody unlinked stays as it is.
        unasked: bool,
        /// Somebody may have changed the game. What the entry replaces in one that nobody changed
        /// came with an earlier release or from Steam and is no loss.
        edited: bool,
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
    pub servers_with_new_issues: Vec<NewIssues>,
    /// Servers that need ports the entry adds and for which their host has none.
    pub missing_ports: Vec<MissingPorts>,
    /// Where the game looks for its files, and its Steam branch, when the entry says something else
    /// from now on. The files of existing servers are not moved.
    pub paths_changed: Vec<String>,
    /// What no profile can keep, with what applies instead.
    pub not_moved: Vec<Difference>,
}

/// A server whose configuration gets problems it did not have before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIssues {
    /// Id of the server.
    pub server_id: String,
    /// Its name.
    pub server_name: String,
    /// The problems.
    pub problems: Vec<String>,
}

/// The problems of `is` that `was` does not have. Their place in the document may have moved,
/// so only what they say counts.
fn new_issues(was: &[Issue], is: &[Issue]) -> Vec<String> {
    let mut known: Vec<&str> = was.iter().map(|i| i.message.as_str()).collect();
    is.iter()
        .filter(
            |issue| match known.iter().position(|m| *m == issue.message) {
                Some(at) => {
                    known.swap_remove(at);
                    false
                }
                None => true,
            },
        )
        .map(ToString::to_string)
        .collect()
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
    followed: Followed,
    default: Option<ProfileRow>,
    overlays: Vec<ProfileRow>,
    servers: Vec<(GameServerRow, HostProfile)>,
    /// Operating systems of their hosts, by host id.
    systems: HashMap<String, String>,
    ports: PortFiller,
}

/// The writes that replace a default definition.
struct Plan {
    followed: Followed,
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
pub(super) fn unfilled(definition: &Definition) -> bool {
    definition.resources.is_empty() && definition.launch.is_empty()
}

/// The backed up resources of `old` that `next` has somewhere else.
fn changed_paths(old: &Definition, next: &Definition) -> Vec<String> {
    let shown = |path: &Option<String>| path.clone().unwrap_or_else(|| "none".to_owned());
    BackupSpec::resources(old.backup.as_ref(), old)
        .iter()
        .filter_map(|was| next.resource(&was.key).map(|is| (was, is)))
        .flat_map(|(was, is)| {
            [
                ("Windows", &was.path_windows, &is.path_windows),
                ("Linux", &was.path_linux, &is.path_linux),
            ]
            .into_iter()
            .filter(|(_, was, is)| was.is_some() && was != is)
            .map(|(os, a, b)| format!("{} on {os}: {} is now {}", was.key, shown(a), shown(b)))
            .collect::<Vec<_>>()
        })
        .take(MAX_LISTED)
        .collect()
}

/// The systems for which `folder` differs between two definitions; `unset` says where the files
/// are without one.
fn changed_folders(
    what: &str,
    unset: &str,
    folders: [&Definition; 2],
    folder: impl Fn(&Definition, Os) -> Option<&str>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (name, os) in [("Windows", Os::Windows), ("Linux", Os::Linux)] {
        let [was, is] = folders.map(|d| folder(d, os).unwrap_or(unset));
        if was != is {
            changed.push(format!("{what} on {name}: {was} is now {is}"));
        }
    }
    changed
}

/// Everything between two definitions of a game from `source`, the older one with the present
/// names, that may move the files its servers have.
pub(super) fn moved_files(old: &Definition, next: &Definition, source: &str) -> Vec<String> {
    let mut moved = changed_paths(old, next);
    moved.extend(changed_ground(old, next));
    if source == GameSource::Manual.as_str() {
        moved.extend(changed_folders(
            "server files",
            "the whole archive",
            [old, next],
            |d, os| d.archive_folder.as_ref()?.for_os(os),
        ));
    }
    moved.extend(changed_folders(
        "user profile of the game",
        "none",
        [old, next],
        |d, os| d.profile_folder.as_ref()?.for_os(os),
    ));
    moved
}

/// What differs between two definitions, the older one with the present names, so that servers may
/// no longer find or read the files they have: the folder a launch step starts in, the file that is
/// made before the first start, the files that make it unnecessary, and the Steam branch. A step
/// that only one of them has moves nothing, unless it is the game itself.
pub(super) fn changed_ground(old: &Definition, next: &Definition) -> Vec<String> {
    let mut changed = Vec::new();
    for (name, os) in [("Windows", Os::Windows), ("Linux", Os::Linux)] {
        let own = |d: &Definition| -> Vec<_> {
            let steps = d.launch.iter();
            let steps = steps.filter(|s| s.os.is_none_or(|own| own == os));
            steps.cloned().collect()
        };
        let mut pairs: Vec<_> = own(old)
            .into_iter()
            .filter_map(|was| {
                let is = next.launch.iter().find(|is| is.key == was.key)?;
                is.os.is_none_or(|own| own == os).then(|| (was, is.clone()))
            })
            .collect();
        if let (Some(was), Some(is)) = (primary_step(old, os), primary_step(next, os))
            && was.key != is.key
        {
            pairs.push((was.clone(), is.clone()));
        }
        // A server whose world has another name would get a new one next to it.
        let first = |d| first_start_step(d, os)?.first_start.as_ref();
        let (was, is) = (first(old), first(next));
        if let Some(is) = is.filter(|is| was.is_none_or(|was| was.creates != is.creates)) {
            let was = was.map_or("none", |was| &was.creates);
            changed.push(format!(
                "file made before the first start on {name}: {was} is now {}",
                is.creates
            ));
        }
        // So would one whose world has counted instead. New ones that count only save a run.
        let counted = was.and_then(|was| was.unless.as_deref());
        if let (Some(was), Some(is)) = (counted, is)
            && is.unless.as_deref() != Some(was)
        {
            let is = is.unless.as_deref().unwrap_or("none");
            changed.push(format!(
                "files that make a first start unnecessary on {name}: {was} is now {is}"
            ));
        }
        for (was, is) in pairs {
            let shown = |step: &LaunchStep| match &step.working_dir {
                Some(folder) => folder.clone(),
                None => "the server folder".to_owned(),
            };
            let (from, to) = (shown(&was), shown(&is));
            if from != to {
                let key = &is.key;
                changed.push(format!(
                    "folder that `{key}` starts in on {name}: {from} is now {to}"
                ));
            }
        }
    }
    changed.extend(changed_folders(
        "Steam branch",
        DEFAULT_BRANCH,
        [old, next],
        |d, os| d.steam_branch.as_ref()?.for_os(os),
    ));
    changed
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
        prefer: Preference,
        rules: ProfileRules,
    ) -> Result<Self, ApiError> {
        let at = timestamp(now());
        let checked = rules.check_default(&target.entry.definition)?;
        let next = &target.checked.definition;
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
        let known = before.followed.record.as_ref();
        let renamed = names.renamed(old.clone());
        outcome.paths_changed = moved_files(&renamed, next, &game.source_kind);
        if outcome.paths_changed.is_empty()
            && i64::from(target.entry.paths_revision) > known.map_or(0, |r| r.paths_revision)
        {
            outcome
                .paths_changed
                .push("the entry says that its files moved".to_owned());
        }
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
        let edited = !matches!(cause, Cause::Link { edited: false, .. });
        if edited {
            outcome.not_moved = kept.lost;
        }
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
            (Some(overlay), Cause::Link { owner, .. }) => {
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
            let problems = new_issues(&was_effective.issues, &is_effective.issues);
            if !problems.is_empty() {
                outcome.servers_with_new_issues.push(NewIssues {
                    server_id: server.id.clone(),
                    server_name: server.name.clone(),
                    problems,
                });
            }
            let mut stamped = restamp(
                host,
                &process_hash(&was.game_default, &was_effective.resolved),
                &process_hash(&is.game_default, &is_effective.resolved),
            );
            // What the host holds is whole, but a later start has to bring the new definition.
            if host.host_definition_hash.is_empty()
                && ServerService::has_files(server)
                && definition_hash(&was_effective.resolved)
                    != definition_hash(&is_effective.resolved)
            {
                HOST_PROFILE_OLDER.clone_into(&mut stamped.host_definition_hash);
            }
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
        let runs = |os: Os| {
            before
                .systems
                .values()
                .any(|name| host_os(name) == Some(os))
        };
        let mut lost = Vec::new();
        let followed = before.followed.after(
            target,
            matches!(cause, Cause::Update),
            prefer,
            Systems {
                windows: runs(Os::Windows),
                linux: runs(Os::Linux),
            },
            &at,
            &mut lost,
        );
        if edited {
            outcome.not_moved.append(&mut lost);
        }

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
            followed,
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
    files: SqlGameFileRepo,
    records: SqlCatalogRepo,
    licenses: SqlGameLicenseRepo,
    dismissed: SqlDismissedRepo,
    steam: SqlSteamDetailsRepo,
    chosen: Chosen,
}

/// What came of an entry that a job wanted to add.
#[derive(Debug)]
pub enum Addition {
    /// The new game.
    Added(Box<GameRow>),
    /// This game stands for the entry already.
    Here(ExistingGame),
    /// Somebody removed the game.
    Removed(DismissedRow),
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
            files: SqlGameFileRepo::new(db.clone()),
            records: SqlCatalogRepo::new(db.clone()),
            licenses: SqlGameLicenseRepo::new(db.clone()),
            dismissed: SqlDismissedRepo::new(db.clone()),
            steam: SqlSteamDetailsRepo::new(db.clone()),
            chosen: Chosen::default(),
        }
    }

    /// Take the source of the texts that wins from `settings`.
    #[must_use]
    pub fn with_settings(mut self, settings: Option<&Settings>) -> Self {
        self.chosen = Chosen::of(settings);
        self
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
            followed: Followed {
                game: self.games.get_in(tx, game_id).await?,
                check: self.files.check_in(tx, game_id).await?,
                record: self.records.game_in(tx, game_id).await?,
                steam: self.steam.get_in(tx, game_id).await?,
            },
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
                    links
                        .replace_in(tx, &game, &target, &cause, dry_run, approve)
                        .await
                })
            })
            .await
            .map_err(link_error)?
    }

    /// Add a game that follows `target` from the start, because somebody asked for it. That the
    /// game was removed earlier no longer counts. [`ApiError::Conflict`] when the slug is taken
    /// or another game follows the entry.
    pub async fn add(&self, target: &LinkTarget, by: Option<&str>) -> Result<GameRow, ApiError> {
        let (row, check) = new_game(target, by);
        let (links, game, target) = (self.clone(), row.clone(), target.clone());
        self.all_or_nothing(move |tx| {
            Box::pin(async move {
                links.dismissed.lock_in(tx).await?;
                links.dismissed.clear_in(tx, &target.keys()).await?;
                links.create_in(tx, &game, check.as_ref(), &target).await
            })
        })
        .await?;
        // Linking gave the game its default profile.
        self.games.get(&row.id).await.map_err(ApiError::internal)
    }

    /// Add a game that follows `target` unless a game here stands for the entry or somebody
    /// removed it. Removals up to the time `removed_before` do not count. Looking and adding are
    /// one transaction, so nothing that happens at the same time leads to a second game or brings
    /// one back. [`ApiError::Conflict`] when the game changed meanwhile.
    pub async fn add_missing(
        &self,
        target: &LinkTarget,
        removed_before: Option<&str>,
    ) -> Result<Addition, ApiError> {
        let (row, check) = new_game(target, None);
        let (links, game, target) = (self.clone(), row.clone(), target.clone());
        let removed_before = removed_before.map(str::to_owned);
        let found = self
            .all_or_nothing(move |tx| {
                Box::pin(async move {
                    let keys = target.keys();
                    links.dismissed.lock_in(tx).await?;
                    if let Some(game) = (links.dismissed)
                        .existing_in(tx, MANAGED_CATALOG, &keys)
                        .await?
                    {
                        return Ok(Ok(Some(Addition::Here(game))));
                    }
                    if let Some(removed) = links.dismissed.find_in(tx, &keys).await? {
                        if removed_before.is_none_or(|time| removed.dismissed_at > time) {
                            return Ok(Ok(Some(Addition::Removed(removed))));
                        }
                        links.dismissed.clear_in(tx, &keys).await?;
                    }
                    let added = links.create_in(tx, &game, check.as_ref(), &target).await?;
                    Ok(added.map(|()| None))
                })
            })
            .await?;
        Ok(found.unwrap_or_else(|| Addition::Added(Box::new(row))))
    }

    /// Write a new game, its version check and its default profile. An error of either kind has
    /// to undo the transaction.
    async fn create_in(
        &self,
        tx: &mut Tx,
        game: &GameRow,
        check: Option<&VersionCheckRow>,
        target: &LinkTarget,
    ) -> Result<Result<(), ApiError>, DbError> {
        self.games.create_in(tx, game).await?;
        if let Some(check) = check {
            self.files.put_check_in(tx, check).await?;
        }
        Ok(self.link_in(tx, game, target).await?.map(drop))
    }

    /// Run `work` in a transaction that writes nothing when it answers with an error, be it of
    /// the database or its own.
    async fn all_or_nothing<T, F>(&self, work: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: for<'t> FnOnce(&'t mut Tx) -> TxFuture<'t, Result<T, ApiError>> + Send + 'static,
    {
        let refused = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&refused);
        let done = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    work(tx).await?.map_err(|error| {
                        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                        DbError::Conflict
                    })
                })
            })
            .await;
        if let Some(error) = refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(error);
        }
        done.map_err(|error| match error {
            DbError::Conflict => ApiError::Conflict("the slug is already in use".into()),
            other => link_error(other),
        })
    }

    /// Let the new `game` follow `target`, in the transaction that creates it.
    pub async fn link_in(
        &self,
        tx: &mut Tx,
        game: &GameRow,
        target: &LinkTarget,
    ) -> Result<Result<Outcome, ApiError>, DbError> {
        let cause = Cause::Link {
            owner: None,
            unasked: true,
            edited: true,
        };
        self.replace_in(tx, game, target, &cause, false, Box::new(|_| Ok(())))
            .await
    }

    /// [`Self::replace_default`] in a transaction of the caller. The inner error means that
    /// nothing was written.
    async fn replace_in(
        &self,
        tx: &mut Tx,
        game: &GameRow,
        target: &LinkTarget,
        cause: &Cause,
        dry_run: bool,
        approve: Gate,
    ) -> Result<Result<Outcome, ApiError>, DbError> {
        let manager = self.games.manager_in(tx, &game.id).await?;
        match cause {
            Cause::Link { .. } if manager.is_linked() => {
                return Ok(Err(ApiError::Coded {
                    status: axum::http::StatusCode::CONFLICT,
                    code: "game_linked",
                    message: "the game already follows a catalog; unlink it first".into(),
                }));
            }
            Cause::Update if manager != target.manager() => {
                return Ok(Err(ApiError::Conflict(
                    "the game does not follow this catalog entry".into(),
                )));
            }
            _ => {}
        }
        if matches!(cause, Cause::Link { unasked: true, .. })
            && self.games.unlinked_in(tx, &game.id).await?
        {
            return Ok(Err(ApiError::Conflict(
                "somebody unlinked the game meanwhile".into(),
            )));
        }
        let before = self.snapshot(tx, &game.id).await?;
        // Nothing is written yet, so an error may end the transaction normally.
        let prefer = self.chosen.now();
        let planned = Plan::new(game, before, target, cause, prefer, self.rules).and_then(|plan| {
            approve(&plan.outcome)?;
            Ok(plan)
        });
        let plan = match planned {
            Ok(plan) => plan,
            Err(error) => return Ok(Err(error)),
        };
        if dry_run {
            return Ok(Ok(plan.outcome));
        }
        self.write(tx, &game.id, target, plan).await.map(Ok)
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
        // The game was read before it had a default profile, if it is new.
        let mut game = plan.followed.game;
        game.default_profile_id = Some(plan.default.id);
        self.games.update_in(tx, &game).await?;
        if let Some(check) = &plan.followed.check {
            self.files.put_check_in(tx, check).await?;
        }
        if let Some(record) = &plan.followed.record {
            self.records.put_game_in(tx, record).await?;
        }
        let license = target.entry.eula.as_ref().map(|eula| &*eula.url);
        self.licenses.set_in(tx, game_id, license).await?;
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
        let (games, records, id) = (self.games.clone(), self.records.clone(), game_id.to_owned());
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
                    // The definition stays and with it the Woven it needs.
                    if let Some(record) = records.game_in(tx, &id).await? {
                        records.put_game_in(tx, &record.released()).await?;
                    }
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

/// The rows of a new game with what `target` says, and of its version check, which `by` set.
fn new_game(target: &LinkTarget, by: Option<&str>) -> (GameRow, Option<VersionCheckRow>) {
    let at = timestamp(now());
    let info = &target.checked.game;
    let row = GameRow {
        id: new_id(),
        name: info.name.clone(),
        slug: info.slug.clone(),
        description: info.description.clone(),
        source_kind: target.entry.source().as_str().to_owned(),
        steam_app_id: target.entry.steam_app_id,
        steam_server_app_id: target.entry.steam_server_app_id,
        supports_windows: target.entry.game.supports_windows,
        supports_linux: target.entry.game.supports_linux,
        latest_version: String::new(),
        latest_version_checked_at: None,
        default_profile_id: None,
        cover_image_url: info.cover_image_url.clone(),
        header_image_url: info.header_image_url.clone(),
        store_url: info.store_url.clone(),
        created_at: at.clone(),
        updated_at: at.clone(),
        developers: info.developers.clone(),
        publishers: info.publishers.clone(),
        genres: info.genres.clone(),
    };
    let check = target.checked.version_check.as_ref();
    let check = check.map(|setup| setup.to_row(&row.id, by, &at));
    (row, check)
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
    use serde_json::{Value, json};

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
    fn a_new_user_profile_of_the_game_is_a_place_that_changes() {
        let game = |folder: Value| {
            let text = json!({ "schema_version": 1, "profile_folder": folder }).to_string();
            Definition::from_json(&text).expect("definition")
        };
        let changed = |old: Value, next: Value| {
            changed_folders("profile", "none", [&game(old), &game(next)], |d, os| {
                d.profile_folder.as_ref()?.for_os(os)
            })
        };
        assert_eq!(
            changed(json!(null), json!({ "windows": "profile" })),
            ["profile on Windows: none is now profile"]
        );
        assert_eq!(
            changed(
                json!({ "linux": "a", "windows": "w" }),
                json!({ "linux": "b", "windows": "w" })
            ),
            ["profile on Linux: a is now b"]
        );
        assert_eq!(changed(json!({}), json!(null)), Vec::<String>::new());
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
