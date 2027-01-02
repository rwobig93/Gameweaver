//! Sharing the catalog between instances: the versioned bundle format, the exporter behind
//! the `changes` and `export` routes, and the importer that the import route and the upstream
//! job share.
//!
//! A bundle is JSON (`format` `gameweaver-catalog`, `schema_version` 1) with one entry per
//! game: identity, Steam ids, metadata and the default profile (a `gw-gamedef` definition).
//! It holds no secrets: definitions carry placeholder templates, never values, and servers,
//! hosts, files and version history are not part of it. Of a game that follows a catalog, the texts
//! that came from Steam are left out too: the bundle has those of the entry and those written here.
//!
//! Bundles are untrusted input. The importer judges every game on its own, so one invalid
//! game never blocks the others, and runs the same checks as the games and profiles APIs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;

use gw_db::repo::catalog_dismissed::{DismissedRepo, EntryKeys, SqlDismissedRepo};
use gw_db::repo::game_images::{GameImageRepo, KIND_COVER, KIND_HEADER, SqlGameImageRepo};
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::games::{
    GameManager, GameQuery, GameRepo, GameRow, GameSort, MANAGED_UPSTREAM, SqlGameRepo,
};
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_db::repo::profiles::{
    KIND_DEFAULT, ProfileQuery, ProfileRepo, ProfileRow, ProfileSort, SqlProfileRepo,
};
use gw_db::{Db, DbError, Tx};
use gw_gamedef::Definition;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::checks::{CheckedGame, GameDraft};
use super::details::{Details, StoredSources, Texts};
use super::games::{ImagePolicy, Slug, is_steam_default, list_from_json, store_url};
use super::link::{Links, moved_files};
use super::profiles::{DEFAULT_MAX_FILE_BYTES, MAX_FILE_BYTES_SETTING, ProfileRules};
use super::source::GameSource;
use super::systems::{Systems, in_use_reason, system_in_use};
use crate::auth::{now, timestamp};
use crate::error::ApiError;
use crate::settings::{SettingDef, Settings, SettingsRegistry};

/// Value of the `format` field of every bundle.
pub const FORMAT: &str = "gameweaver-catalog";
/// The only bundle schema version this server reads and writes.
pub const SCHEMA_VERSION: u32 = 1;
/// How far back `changes` looks without a `since`.
pub const DEFAULT_WINDOW_HOURS: i64 = 26;
/// Most games a bundle may hold.
pub const MAX_BUNDLE_GAMES: usize = 10_000;
/// Setting that lets anonymous callers read `changes` and `export`.
pub const PUBLIC_EXPORT_SETTING: &str = "catalog.public_export";
/// Setting capping the size of an import bundle after decompression.
pub const MAX_IMPORT_SETTING: &str = "catalog.max_import_bytes";
/// Default of [`MAX_IMPORT_SETTING`].
pub const DEFAULT_MAX_IMPORT_BYTES: i64 = 16 * 1024 * 1024;
/// Most slugs `export` accepts in one request.
pub const MAX_EXPORT_SLUGS: usize = 200;
const PAGE: u64 = 500;
const MAX_REASON_ITEMS: usize = 20;
const SLUG_ECHO: usize = 80;

/// Register the settings of the sharing routes.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            PUBLIC_EXPORT_SETTING,
            false,
            "Let anyone without an account read the catalog changes and export routes",
        )
        .admin_only(),
    );
    registry.add(SettingDef::new(
        MAX_IMPORT_SETTING,
        crate::settings::SettingKind::Int {
            min: 1024,
            max: 256 * 1024 * 1024,
        },
        serde_json::json!(DEFAULT_MAX_IMPORT_BYTES),
        "Largest catalog import bundle in bytes, measured after decompression; also the largest upload body, compressed or not",
    ));
}

/// A catalog bundle.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Bundle {
    /// Always `gameweaver-catalog`.
    pub format: &'static str,
    /// Always 1.
    pub schema_version: u32,
    /// When the bundle was made.
    pub generated_at: String,
    /// Which program produced it.
    pub source_instance: String,
    /// The games.
    pub games: Vec<BundleGame>,
}

/// One game of a bundle.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleGame {
    /// Unique URL-safe name; matches a game whose dedicated server app is not known here.
    pub slug: String,
    /// Name shown in the UI.
    pub name: String,
    /// `steam` or `manual`.
    pub source_kind: String,
    /// Steam app id of the game.
    #[serde(default)]
    #[schema(required = true)]
    pub steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server; required for Steam games and the primary match key.
    #[serde(default)]
    #[schema(required = true)]
    pub steam_server_app_id: Option<i64>,
    /// Descriptive data.
    #[serde(default)]
    pub metadata: BundleMetadata,
    /// The game's default profile, a game definition (`schema_version` 1); null when the
    /// game has none.
    #[serde(default)]
    #[schema(value_type = Option<Object>, required = true)]
    pub default_profile: Option<Value>,
    /// Where the license agreement of the game is published, which a user accepts for each server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eula_url: Option<String>,
    /// When the game last changed on the producing instance; informational on import.
    #[serde(default)]
    pub updated_at: String,
}

/// Descriptive data of a bundled game.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleMetadata {
    /// Free text.
    #[serde(default)]
    pub description: String,
    /// Servers can be created on Windows hosts; at least one system must be supported.
    #[serde(default)]
    pub supports_windows: bool,
    /// Servers can be created on Linux hosts.
    #[serde(default)]
    pub supports_linux: bool,
    /// Cover image link; empty when none. An uploaded image is never in a bundle.
    #[serde(default)]
    pub cover_image_url: String,
    /// Header image link; empty when none. An uploaded image is never in a bundle.
    #[serde(default)]
    pub header_image_url: String,
    /// Store page URL; empty when none.
    #[serde(default)]
    pub store_url: String,
    /// Developers.
    #[serde(default)]
    pub developers: Vec<String>,
    /// Publishers.
    #[serde(default)]
    pub publishers: Vec<String>,
    /// Genres.
    #[serde(default)]
    pub genres: Vec<String>,
}

/// A parsed bundle whose games are not yet judged.
#[derive(Debug)]
pub struct RawBundle {
    /// When the sender made the bundle.
    pub generated_at: String,
    /// Which program produced it.
    pub source_instance: String,
    /// The games, each checked on its own.
    pub games: Vec<Value>,
}

/// Why a bundle could not be read at all.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The bundle is larger than the cap, compressed or not.
    #[error("the bundle is larger than {0} bytes")]
    TooLarge(u64),
    /// The bundle is not a readable catalog bundle.
    #[error("{0}")]
    Invalid(String),
}

impl From<BundleError> for ApiError {
    fn from(error: BundleError) -> Self {
        match error {
            BundleError::TooLarge(_) => Self::Coded {
                status: axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                code: "payload_too_large",
                message: error.to_string(),
            },
            BundleError::Invalid(message) => Self::Validation(message),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleHead {
    format: String,
    schema_version: u32,
    #[serde(default)]
    generated_at: String,
    #[serde(default)]
    source_instance: String,
    games: Vec<Value>,
}

impl RawBundle {
    /// Read a bundle from JSON, plain or gzip (detected by its magic bytes). `cap` limits
    /// the size after decompression.
    pub fn parse(bytes: &[u8], cap: u64) -> Result<Self, BundleError> {
        let text = if bytes.starts_with(&[0x1f, 0x8b]) {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(bytes)
                .take(cap.saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|_| BundleError::Invalid("the gzip data is not valid".into()))?;
            out
        } else {
            bytes.to_vec()
        };
        if text.len() as u64 > cap {
            return Err(BundleError::TooLarge(cap));
        }
        let head: BundleHead = serde_json::from_slice(&text)
            .map_err(|e| BundleError::Invalid(format!("not a catalog bundle: {e}")))?;
        if head.format != FORMAT {
            return Err(BundleError::Invalid(format!("format: must be {FORMAT}")));
        }
        if head.schema_version != SCHEMA_VERSION {
            return Err(BundleError::Invalid(format!(
                "schema_version: only {SCHEMA_VERSION} is supported"
            )));
        }
        if head.games.len() > MAX_BUNDLE_GAMES {
            return Err(BundleError::Invalid(format!(
                "games: at most {MAX_BUNDLE_GAMES} games per bundle"
            )));
        }
        Ok(Self {
            generated_at: head.generated_at,
            source_instance: head.source_instance,
            games: head.games,
        })
    }
}

/// The start of the `changes` window as stored timestamp text. `None` means the default
/// window; anything else must be RFC 3339.
pub fn parse_since(raw: Option<&str>) -> Result<String, ApiError> {
    let Some(raw) = raw else {
        return Ok(timestamp(
            now() - time::Duration::hours(DEFAULT_WINDOW_HOURS),
        ));
    };
    let parsed: jiff::Timestamp = raw
        .parse()
        .map_err(|_| ApiError::Validation("since: must be an RFC 3339 timestamp".into()))?;
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(parsed.as_nanosecond())
        .map_err(|_| ApiError::Validation("since: out of range".into()))?;
    Ok(timestamp(at))
}

pub(super) fn clip(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

async fn all_games(db: &Db) -> Result<Vec<GameRow>, ApiError> {
    let repo = SqlGameRepo::new(db.clone());
    let mut rows = Vec::new();
    loop {
        let (page, total) = repo
            .list(&GameQuery {
                q: None,
                source_kind: None,
                windows: false,
                linux: false,
                ids: None,
                sort: GameSort::CreatedAt,
                descending: false,
                offset: rows.len() as u64,
                limit: PAGE,
            })
            .await
            .map_err(ApiError::internal)?;
        let empty = page.is_empty();
        rows.extend(page);
        if empty || rows.len() as u64 >= total {
            return Ok(rows);
        }
    }
}

/// Reads games out of the catalog into bundles.
#[derive(Debug, Clone)]
pub struct Exporter {
    db: Db,
}

impl Exporter {
    /// An exporter over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Games created or changed at or after `since` (stored timestamp text), including games
    /// whose default profile changed.
    pub async fn changes(&self, since: &str) -> Result<Bundle, ApiError> {
        let profiles = SqlProfileRepo::new(self.db.clone())
            .list(&ProfileQuery {
                q: None,
                game_id: None,
                kind: Some(KIND_DEFAULT.to_owned()),
                sort: ProfileSort::UpdatedAt,
                descending: true,
            })
            .await
            .map_err(ApiError::internal)?;
        let profile_changed: BTreeSet<String> = profiles
            .into_iter()
            .filter(|p| p.updated_at.as_str() >= since)
            .map(|p| p.game_id)
            .collect();
        let rows = all_games(&self.db)
            .await?
            .into_iter()
            .filter(|g| g.updated_at.as_str() >= since || profile_changed.contains(&g.id))
            .collect();
        self.bundle(rows).await
    }

    /// Every game, or only those whose slug is in `slugs`.
    pub async fn export(&self, slugs: Option<&BTreeSet<String>>) -> Result<Bundle, ApiError> {
        let rows = all_games(&self.db)
            .await?
            .into_iter()
            .filter(|g| slugs.is_none_or(|wanted| wanted.contains(&g.slug)))
            .collect();
        self.bundle(rows).await
    }

    async fn bundle(&self, mut rows: Vec<GameRow>) -> Result<Bundle, ApiError> {
        rows.sort_by(|a, b| a.slug.cmp(&b.slug));
        let profiles = SqlProfileRepo::new(self.db.clone());
        let licenses = SqlGameLicenseRepo::new(self.db.clone()).all().await;
        let licenses = licenses.map_err(ApiError::internal)?;
        let managers = Links::managers(&self.db).await?;
        let sources = StoredSources::load(&self.db, None).await;
        let sources = sources.map_err(ApiError::internal)?;
        let mut games = Vec::with_capacity(rows.len());
        for row in rows {
            let default = profiles
                .default_for_game(&row.id)
                .await
                .map_err(ApiError::internal)?;
            let default_profile =
                default.and_then(|p| serde_json::from_str::<Value>(&p.definition_json).ok());
            let texts = if managers.contains_key(&row.id) {
                sources.of(&row.id).shared(&row)
            } else {
                Texts::of(&row)
            };
            games.push(BundleGame {
                slug: row.slug,
                name: row.name,
                source_kind: row.source_kind,
                steam_app_id: row.steam_app_id,
                steam_server_app_id: row.steam_server_app_id,
                metadata: BundleMetadata {
                    description: texts.description,
                    supports_windows: row.supports_windows,
                    supports_linux: row.supports_linux,
                    cover_image_url: row.cover_image_url,
                    header_image_url: row.header_image_url,
                    store_url: row.store_url,
                    developers: list_from_json(&texts.developers),
                    publishers: list_from_json(&texts.publishers),
                    genres: list_from_json(&texts.genres),
                },
                default_profile,
                eula_url: licenses.get(&row.id).cloned(),
                updated_at: row.updated_at,
            });
        }
        Ok(Bundle {
            format: FORMAT,
            schema_version: SCHEMA_VERSION,
            generated_at: timestamp(now()),
            source_instance: concat!("gameweaver ", env!("CARGO_PKG_VERSION")).to_owned(),
            games,
        })
    }
}

/// One game the import accepted.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ImportEntry {
    /// The game's slug in this catalog.
    pub slug: String,
    /// The game's name.
    pub name: String,
    /// Fields that change (`default_profile` for the profile); empty for new and unchanged
    /// games.
    pub changed: Vec<String>,
    /// Things the importer adjusted, such as stripped extra arguments, and the files of the
    /// game's servers that the new default profile moves.
    pub warnings: Vec<String>,
    /// What keeps the new default profile out: it moves files that servers of the game have.
    /// Only an import that nobody looks at (the upstream) holds one back.
    pub held: Vec<String>,
}

/// One game the import turned down.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ImportRejection {
    /// The slug the bundle gave it; may be empty or shortened.
    pub slug: String,
    /// Every problem found.
    pub reasons: Vec<String>,
}

/// What an import did, or with `dry_run` would do.
#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct ImportReport {
    /// Nothing was written.
    pub dry_run: bool,
    /// Games added.
    pub new: Vec<ImportEntry>,
    /// Games that change.
    pub updated: Vec<ImportEntry>,
    /// Games that already match.
    pub unchanged: Vec<ImportEntry>,
    /// Games turned down with the reasons.
    pub rejected: Vec<ImportRejection>,
    /// Names of games the upstream has and somebody removed here, which stay away.
    #[serde(skip)]
    pub dismissed: Vec<String>,
    /// Names of games left out of an import of the upstream because somebody changed them while
    /// it ran.
    #[serde(skip)]
    pub skipped: Vec<String>,
}

impl ImportReport {
    /// The games whose new default profile was held back.
    pub fn held(&self) -> impl Iterator<Item = &ImportEntry> {
        let known = self.updated.iter().chain(&self.unchanged);
        known.filter(|entry| !entry.held.is_empty())
    }

    /// Take a game out that was not written although it was accepted.
    fn skip(&mut self, slug: &str) {
        for list in [&mut self.new, &mut self.updated, &mut self.unchanged] {
            if let Some(at) = list.iter().position(|entry| entry.slug == slug) {
                self.skipped.push(list.remove(at).name);
                return;
            }
        }
    }

    /// One line for logs and job reports.
    pub fn summary(&self) -> String {
        let skipped = match self.skipped.len() {
            0 => String::new(),
            skipped => format!(", {skipped} skipped"),
        };
        let held = match self.held().count() {
            0 => String::new(),
            held => format!(", {held} held"),
        };
        format!(
            "{} new, {} updated, {} unchanged, {} rejected{held}{skipped}{}",
            self.new.len(),
            self.updated.len(),
            self.unchanged.len(),
            self.rejected.len(),
            if self.dry_run { " (dry run)" } else { "" }
        )
    }
}

enum ProfileWrite {
    Create(ProfileRow),
    Update(ProfileRow, i64),
}

enum Plan {
    New(GameRow, Option<ProfileWrite>),
    Update(GameRow, Option<ProfileWrite>),
    /// A game that shows what it should already. It only starts to follow the upstream, or the
    /// upstream has other texts than those the game shows.
    Adopt(GameRow),
}

/// What an import writes about one game.
struct Planned {
    /// The keys of the game in the document.
    keys: EntryKeys,
    plan: Plan,
    /// The license in the document.
    license: Option<String>,
    /// Its texts there.
    texts: Texts,
}

/// The keys a document names a game by.
#[derive(Debug, Clone, Copy)]
pub(super) struct GameKeys<'a> {
    pub slug: &'a str,
    pub server_app_id: Option<i64>,
    pub app_id: Option<i64>,
}

/// What a document's game is in the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Found {
    /// No game here.
    None,
    /// The game at this position.
    One(usize),
    /// Several games fit and nothing tells them apart.
    Several,
}

/// Existing games with lookups for the match keys.
pub(super) struct Index {
    rows: Vec<GameRow>,
    /// Game id and kind of the images uploaded here.
    uploads: HashSet<(String, String)>,
    /// Game id and system of the hosts that have servers.
    in_use: HashSet<(String, String)>,
    /// Ids of the games that have servers, also on hosts whose system is not known yet.
    with_servers: HashSet<String>,
    /// Managers of the linked games by game id.
    managers: BTreeMap<String, GameManager>,
    /// Ids of the games someone unlinked.
    unlinked: HashSet<String>,
    /// The unlinked games by the entry of the upstream they followed.
    by_former: HashMap<String, usize>,
    /// What the upstream and Steam last said about the games.
    sources: StoredSources,
    by_slug: HashMap<String, usize>,
    by_server: HashMap<i64, Vec<usize>>,
    by_app: HashMap<i64, Vec<usize>>,
}

impl Index {
    pub(super) fn new(rows: Vec<GameRow>) -> Self {
        let mut index = Self {
            rows: Vec::new(),
            uploads: HashSet::new(),
            in_use: HashSet::new(),
            with_servers: HashSet::new(),
            managers: BTreeMap::new(),
            unlinked: HashSet::new(),
            by_former: HashMap::new(),
            sources: StoredSources::default(),
            by_slug: HashMap::new(),
            by_server: HashMap::new(),
            by_app: HashMap::new(),
        };
        for row in rows {
            index.push(row);
        }
        index
    }

    /// Take the game at `at` out of the index.
    pub(super) fn take(mut self, at: usize) -> GameRow {
        self.rows.swap_remove(at)
    }

    fn link(&mut self, at: usize) {
        let row = &self.rows[at];
        let (slug, server, app) = (row.slug.clone(), row.steam_server_app_id, row.steam_app_id);
        self.by_slug.insert(slug, at);
        if let Some(id) = server {
            self.by_server.entry(id).or_default().push(at);
        }
        if let Some(id) = app {
            self.by_app.entry(id).or_default().push(at);
        }
    }

    /// Find the unlinked games by the entry of the upstream that they followed too.
    fn remember(&mut self, former: Vec<(String, GameManager)>) {
        let at: HashMap<&str, usize> = (self.rows.iter().enumerate())
            .map(|(at, row)| (row.id.as_str(), at))
            .collect();
        self.by_former = (former.into_iter().rev())
            .filter(|(_, manager)| manager.managed_by == MANAGED_UPSTREAM)
            .filter_map(|(id, manager)| Some((manager.catalog_entry_id?, *at.get(id.as_str())?)))
            .collect();
    }

    fn push(&mut self, row: GameRow) {
        self.rows.push(row);
        self.link(self.rows.len() - 1);
    }

    fn replace(&mut self, at: usize, row: GameRow) {
        for list in self.by_server.values_mut().chain(self.by_app.values_mut()) {
            list.retain(|i| *i != at);
        }
        self.rows[at] = row;
        self.link(at);
    }

    /// The game `keys` name: by its dedicated server app, which no two entries of a game share.
    /// Otherwise by slug, unless the game there has another server app and so is another entry. A
    /// game without a server app may also be the only one here with its Steam app and none. Else it
    /// is the one that followed the document until somebody unlinked it.
    pub(super) fn find(&self, keys: GameKeys<'_>) -> Found {
        match self.find_by_name(keys) {
            Found::None => {
                (self.by_former.get(keys.slug)).map_or(Found::None, |at| Found::One(*at))
            }
            found => found,
        }
    }

    fn find_by_name(&self, keys: GameKeys<'_>) -> Found {
        let by_slug = self.by_slug.get(keys.slug).copied();
        let only = |hits: &[usize]| match hits {
            [] => Found::None,
            [at] => Found::One(*at),
            _ => Found::Several,
        };
        let Some(server) = keys.server_app_id else {
            return by_slug.map_or_else(
                || {
                    let same = keys.app_id.and_then(|id| self.by_app.get(&id));
                    let bare: Vec<usize> = same
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|at| self.rows[*at].steam_server_app_id.is_none())
                        .collect();
                    only(&bare)
                },
                Found::One,
            );
        };
        let hits = self.by_server.get(&server).map_or(&[][..], Vec::as_slice);
        match (only(hits), by_slug) {
            (Found::None, Some(at)) if self.rows[at].steam_server_app_id.is_none() => {
                Found::One(at)
            }
            (Found::Several, Some(at)) if hits.contains(&at) => Found::One(at),
            (found, _) => found,
        }
    }

    /// A slug for a new game: `slug`, or with the server app id when another entry has it.
    fn free_slug(&self, slug: &str, server_app_id: Option<i64>) -> Option<String> {
        let numbered = server_app_id.map(|id| Slug::numbered(slug, id));
        std::iter::once(slug.to_owned())
            .chain(numbered)
            .find(|slug| !self.by_slug.contains_key(slug))
    }
}

/// What names a game of a document among the games and the removed ones. A game that followed it
/// had its slug as the entry.
fn entry_keys(game: &BundleGame) -> EntryKeys {
    EntryKeys {
        entry_id: Some(game.slug.clone()),
        steam_server_app_id: game.steam_server_app_id,
        slug: Some(game.slug.clone()),
    }
}

/// Writes what an import decided about one game.
#[derive(Clone)]
struct Writer {
    games: SqlGameRepo,
    profiles: SqlProfileRepo,
    licenses: SqlGameLicenseRepo,
    dismissed: SqlDismissedRepo,
    details: Details,
    upstream: bool,
}

impl Writer {
    /// Write one game. A document without a license takes none away.
    async fn write(&self, tx: &mut Tx, planned: Planned) -> Result<(), DbError> {
        let Planned {
            keys,
            plan,
            license,
            texts,
        } = planned;
        let row = plan_game(&plan);
        let follows = if matches!(plan, Plan::New(..)) {
            if self.upstream {
                // Somebody may have added or removed it since it was judged.
                let same = EntryKeys {
                    slug: None,
                    ..keys.clone()
                };
                let here = self.dismissed.existing_in(tx, MANAGED_UPSTREAM, &same);
                if here.await?.is_some() || self.dismissed.find_in(tx, &keys).await?.is_some() {
                    return Err(DbError::Conflict);
                }
            } else {
                self.dismissed.clear_in(tx, &keys).await?;
            }
            self.games.create_in(tx, row).await?;
            false
        } else {
            // Someone may have linked or unlinked it since it was judged.
            let manager = self.games.manager_in(tx, &row.id).await?;
            let follows = manager.managed_by == MANAGED_UPSTREAM;
            let unlinked = self.games.unlinked_in(tx, &row.id).await?;
            let refused = if self.upstream {
                !follows && (manager.is_linked() || unlinked)
            } else {
                manager.is_linked()
            };
            if refused {
                return Err(DbError::Conflict);
            }
            follows
        };
        if license.is_some() {
            self.licenses
                .set_in(tx, &row.id, license.as_deref())
                .await?;
        }
        if self.upstream && !follows {
            let manager =
                GameManager::linked(MANAGED_UPSTREAM, keys.slug.as_deref().unwrap_or_default());
            self.games
                .set_manager_in(tx, &row.id, &manager, &row.updated_at)
                .await?;
        }
        let profile = match plan {
            Plan::New(row, profile) => {
                if self.upstream {
                    self.details.record_entry_in(tx, &row.id, &texts).await?;
                }
                profile
            }
            Plan::Update(mut row, profile) => {
                if self.upstream {
                    let now = self.games.get_in(tx, &row.id).await?;
                    Texts::of(&now).write_to(&mut row);
                    self.details.take_entry_in(tx, &mut row, &texts).await?;
                }
                self.games.update_in(tx, &row).await?;
                profile
            }
            Plan::Adopt(row) => {
                let mut now = self.games.get_in(tx, &row.id).await?;
                // A server that reads this catalog gets the new texts.
                if self.details.take_entry_in(tx, &mut now, &texts).await? {
                    now.updated_at = timestamp(crate::auth::now());
                    self.games.update_in(tx, &now).await?;
                }
                None
            }
        };
        let (document, version) = match profile {
            Some(ProfileWrite::Create(p)) => (p, None),
            Some(ProfileWrite::Update(p, version)) => (p, Some(version)),
            None => return Ok(()),
        };
        match version {
            _ if self.upstream => {
                self.profiles
                    .write_managed_default_in(tx, &document, version)
                    .await
            }
            None => self.profiles.create_in(tx, &document).await,
            Some(version) => self.profiles.update_in(tx, &document, version).await,
        }
    }
}

/// Writes bundle games into the catalog.
pub struct Importer {
    db: Db,
    details: Details,
    images: ImagePolicy,
    rules: ProfileRules,
    allow_extra_args: bool,
    legacy: bool,
    upstream: bool,
}

impl Importer {
    /// An importer with explicit rules. `allow_extra_args` keeps free-form launch arguments
    /// of imported definitions; without it they are removed.
    pub fn new(db: Db, images: ImagePolicy, rules: ProfileRules, allow_extra_args: bool) -> Self {
        Self {
            details: Details::new(&db, None),
            db,
            images,
            rules,
            allow_extra_args,
            legacy: false,
            upstream: false,
        }
    }

    /// Import on behalf of `catalog.upstream`: new games follow it, and so does a local game it
    /// matches from then on, which is how it treated the games it brought before games had a
    /// manager. A game of the catalog and one that someone unlinked stay as they are. Without it
    /// only local games change.
    #[must_use]
    pub fn upstream(mut self) -> Self {
        self.upstream = true;
        self
    }

    /// Why this importer may not write a game that `manager` manages.
    fn foreign(&self, manager: &GameManager, unlinked: bool) -> Option<&'static str> {
        match (self.upstream, manager.managed_by.as_str()) {
            (true, MANAGED_UPSTREAM) => None,
            (true, _) if manager.is_linked() => Some("the game here follows another catalog"),
            (true, _) if unlinked => Some("the game here was unlinked, so it stays as it is"),
            (false, _) if manager.is_linked() => {
                Some("the game follows a catalog, which writes it; unlink it first")
            }
            _ => None,
        }
    }

    /// Mark the default profiles this importer writes as converted from an original export,
    /// which need a review.
    #[must_use]
    pub fn legacy(mut self, legacy: bool) -> Self {
        self.legacy = legacy;
        self
    }

    fn origin(&self) -> &'static str {
        if self.legacy {
            gw_db::repo::profiles::ORIGIN_LEGACY
        } else {
            gw_db::repo::profiles::ORIGIN_NATIVE
        }
    }

    /// An importer with the image hosts and size limit from the settings.
    pub fn from_settings(db: Db, settings: Option<&Settings>, allow_extra_args: bool) -> Self {
        let limit = settings
            .and_then(|s| s.get::<i64>(MAX_FILE_BYTES_SETTING).ok())
            .unwrap_or(DEFAULT_MAX_FILE_BYTES);
        let details = Details::new(&db, settings);
        Self {
            details,
            ..Self::new(
                db,
                ImagePolicy::from_settings(settings),
                ProfileRules::with_limit(limit),
                allow_extra_args,
            )
        }
    }

    /// Judge every game of `bundle` and, unless `dry_run`, write the accepted ones in one
    /// transaction.
    pub async fn import(&self, bundle: RawBundle, dry_run: bool) -> Result<ImportReport, ApiError> {
        let uploads = SqlGameImageRepo::new(self.db.clone())
            .uploads()
            .await
            .map_err(ApiError::internal)?;
        let mut index = Index::new(all_games(&self.db).await?);
        index.uploads = uploads.into_iter().map(|u| (u.game_id, u.kind)).collect();
        index.in_use = SqlGameRepo::new(self.db.clone())
            .systems_in_use()
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .collect();
        index.with_servers = SqlGameServerRepo::new(self.db.clone())
            .game_ids_in_use()
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .collect();
        index.managers = Links::managers(&self.db).await?;
        index.unlinked = SqlGameRepo::new(self.db.clone())
            .unlinked()
            .await
            .map_err(ApiError::internal)?
            .into_iter()
            .collect();
        if self.upstream {
            index.sources = StoredSources::load(&self.db, None)
                .await
                .map_err(ApiError::internal)?;
            let former = SqlGameRepo::new(self.db.clone()).former().await;
            index.remember(former.map_err(ApiError::internal)?);
        }
        let mut report = ImportReport {
            dry_run,
            ..ImportReport::default()
        };
        // What a person imports, they want here again.
        let dismissed = if self.upstream {
            SqlDismissedRepo::new(self.db.clone())
                .all()
                .await
                .map_err(ApiError::internal)?
        } else {
            Vec::new()
        };
        let mut plans = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for raw in bundle.games {
            let hint = raw
                .get("slug")
                .and_then(Value::as_str)
                .map_or_else(String::new, |s| clip(s, SLUG_ECHO));
            let game: BundleGame = match serde_json::from_value(raw) {
                Ok(game) => game,
                Err(error) => {
                    report.rejected.push(ImportRejection {
                        slug: hint,
                        reasons: vec![clip(&error.to_string(), 300)],
                    });
                    continue;
                }
            };
            let keys = [
                Some(format!("slug:{}", game.slug)),
                game.steam_server_app_id.map(|id| format!("server:{id}")),
            ];
            if keys.iter().flatten().any(|key| seen.contains(key)) {
                report.rejected.push(ImportRejection {
                    slug: hint,
                    reasons: vec!["the bundle holds this game twice".into()],
                });
                continue;
            }
            seen.extend(keys.into_iter().flatten());
            let found = index.find(GameKeys {
                slug: &game.slug,
                server_app_id: game.steam_server_app_id,
                app_id: game.steam_app_id,
            });
            if found == Found::None && dismissed.iter().any(|row| row.covers(&entry_keys(&game))) {
                report.dismissed.push(clip(&game.name, 200));
                continue;
            }
            match self.plan(&game, &mut index).await {
                Ok((plan, texts, mut entry)) => {
                    entry.slug.clone_from(&plan_game(&plan).slug);
                    entry.name.clone_from(&plan_game(&plan).name);
                    match (&plan, entry.changed.is_empty()) {
                        (Plan::New(..), _) => report.new.push(entry),
                        (Plan::Update(..), false) => report.updated.push(entry),
                        (Plan::Adopt(..), _) => report.unchanged.push(entry),
                        (Plan::Update(..), true) => {
                            report.unchanged.push(entry);
                            continue;
                        }
                    }
                    plans.push(Planned {
                        keys: entry_keys(&game),
                        plan,
                        license: game.eula_url,
                        texts,
                    });
                }
                Err(reasons) => report.rejected.push(ImportRejection {
                    slug: hint,
                    reasons: reasons
                        .into_iter()
                        .take(MAX_REASON_ITEMS)
                        .map(|r| clip(&r, 300))
                        .collect(),
                }),
            }
        }
        if !dry_run && !plans.is_empty() {
            for slug in self.apply(plans).await? {
                report.skip(&slug);
            }
        }
        Ok(report)
    }

    /// Write `plans` and answer with the slugs of the games left out. Somebody may change a game
    /// after it was judged: an upstream import goes on without that game, and one that a person
    /// asked for writes nothing.
    async fn apply(&self, plans: Vec<Planned>) -> Result<Vec<String>, ApiError> {
        let writer = Writer {
            games: SqlGameRepo::new(self.db.clone()),
            profiles: SqlProfileRepo::new(self.db.clone()),
            licenses: SqlGameLicenseRepo::new(self.db.clone()),
            dismissed: SqlDismissedRepo::new(self.db.clone()),
            details: self.details.clone(),
            upstream: self.upstream,
        };
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    writer.dismissed.lock_in(tx).await?;
                    let mut skipped = Vec::new();
                    for planned in plans {
                        if !writer.upstream {
                            writer.write(tx, planned).await?;
                            continue;
                        }
                        let slug = plan_game(&planned.plan).slug.clone();
                        let writer = writer.clone();
                        let written = tx
                            .part(move |tx| {
                                Box::pin(async move { writer.write(tx, planned).await })
                            })
                            .await;
                        match written {
                            Ok(()) => {}
                            Err(
                                DbError::Conflict
                                | DbError::VersionConflict
                                | DbError::GameLinked
                                | DbError::NotFound
                                | DbError::SystemInUse(_),
                            ) => skipped.push(slug),
                            Err(error) => return Err(error),
                        }
                    }
                    Ok(skipped)
                })
            })
            .await
            .map_err(|e| match e {
                DbError::Conflict | DbError::VersionConflict | DbError::GameLinked => {
                    ApiError::Conflict("the catalog changed during the import; try again".into())
                }
                DbError::SystemInUse(system) => system_in_use(system),
                other => ApiError::internal(other),
            })
    }

    /// Validate one game and decide what happens to it; the index follows the decision so
    /// later games of the same bundle see it.
    async fn plan(
        &self,
        game: &BundleGame,
        index: &mut Index,
    ) -> Result<(Plan, Texts, ImportEntry), Vec<String>> {
        let CheckedGame {
            name,
            slug,
            description,
            cover_image_url: cover,
            header_image_url: header,
            store_url: store,
            developers,
            publishers,
            genres,
            source,
            mut problems,
        } = GameDraft {
            name: &game.name,
            slug: &game.slug,
            description: &game.metadata.description,
            source_kind: &game.source_kind,
            steam_app_id: game.steam_app_id,
            steam_server_app_id: game.steam_server_app_id,
            cover_image_url: &game.metadata.cover_image_url,
            header_image_url: &game.metadata.header_image_url,
            store_url: &game.metadata.store_url,
            developers: &game.metadata.developers,
            publishers: &game.metadata.publishers,
            genres: &game.metadata.genres,
        }
        .check(&self.images);

        let mut warnings = Vec::new();
        let mut definition = game.default_profile.clone();
        if let Some(document) = definition.as_mut()
            && !self.allow_extra_args
            && strip_extra_args(document)
        {
            warnings.push("free-form extra arguments were removed".to_owned());
        }
        let existing_at = match index.find(GameKeys {
            slug: &game.slug,
            server_app_id: game.steam_server_app_id,
            app_id: game.steam_app_id,
        }) {
            Found::None => None,
            Found::One(at) => Some(at),
            Found::Several => {
                problems.push("matches several games in the catalog".into());
                None
            }
        };
        let existing = existing_at.map(|at| index.rows[at].clone());
        let local = GameManager::local();
        let manager = existing
            .as_ref()
            .and_then(|existing| index.managers.get(&existing.id))
            .unwrap_or(&local);
        let foreign = existing
            .as_ref()
            .and_then(|e| self.foreign(manager, index.unlinked.contains(&e.id)));
        let starts_to_follow = self.upstream && !manager.is_linked();
        let taken = starts_to_follow
            && index.managers.values().any(|m| {
                m.managed_by == MANAGED_UPSTREAM && m.catalog_entry_id.as_ref() == Some(&game.slug)
            });
        problems.extend(foreign.map(str::to_owned));
        let license = game.eula_url.as_deref();
        if license.is_some_and(|url| url.is_empty() || store_url(url).is_err()) {
            problems.push("eula_url: must be an https URL without credentials or port".to_owned());
        }
        if taken {
            problems.push("slug: another game here follows this entry".to_owned());
        }
        if let Some(existing) = &existing
            && Some(existing.source_kind.as_str()) != source.map(GameSource::as_str)
        {
            problems.push(format!(
                "source_kind: the catalog's {} game cannot change source",
                existing.slug
            ));
        }
        let systems = Systems {
            windows: game.metadata.supports_windows,
            linux: game.metadata.supports_linux,
        };
        let had = existing.as_ref().map_or_default(Systems::of);
        // A game that never named a system may stay so; it cannot have a new server anyway.
        if let Err(reason) = systems.check()
            && (existing.is_none() || had.any())
        {
            problems.push(format!("metadata: {reason}"));
        }
        if let Some(existing) = &existing {
            for (system, dropped) in [
                ("windows", had.windows && !systems.windows),
                ("linux", had.linux && !systems.linux),
            ] {
                let key = (existing.id.clone(), system.to_owned());
                if dropped && index.in_use.contains(&key) {
                    problems.push(in_use_reason(system));
                }
            }
        }
        let mut slug = slug;
        if existing.is_none() && !slug.is_empty() {
            match index.free_slug(&slug, game.steam_server_app_id) {
                Some(free) if free == slug => {}
                Some(free) => {
                    warnings.push(format!(
                        "`{slug}` is the game of another server app here, so this one is `{free}`"
                    ));
                    slug = free;
                }
                None => problems.push("slug: another game has it".into()),
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }

        let current = match &existing {
            Some(existing) => SqlProfileRepo::new(self.db.clone())
                .default_for_game(&existing.id)
                .await
                .map_err(|e| vec![format!("the catalog cannot be read: {e}")])?,
            None => None,
        };
        if let (Some(document), Some(current), false) =
            (definition.as_mut(), &current, self.allow_extra_args)
        {
            keep_extra_args(document, &current.definition_json);
        }
        let checked = match &definition {
            Some(document) => Some(
                self.rules
                    .check_default(document)
                    .map_err(|e| vec![format!("default_profile: {e}")])?,
            ),
            None => None,
        };

        let at = timestamp(now());
        let mut changed = Vec::new();
        let source = source.map_or("manual", GameSource::as_str);
        let texts = Texts {
            description,
            developers,
            publishers,
            genres,
        };
        let mut shown = texts.clone();
        let mut has_news = false;
        if let Some(existing) = existing.as_ref().filter(|_| self.upstream) {
            let before = index.sources.of(&existing.id);
            let mut follower = existing.clone();
            follower.steam_app_id = game.steam_app_id.or(follower.steam_app_id);
            has_news = before.entry.as_ref() != Some(&texts);
            before.follow(
                &before.with_entry(texts.clone()),
                &mut follower,
                self.details.preference(),
            );
            shown = Texts::of(&follower);
        }
        let Texts {
            description,
            developers,
            publishers,
            genres,
        } = shown;
        let (row, is_new) = match existing {
            None => (
                GameRow {
                    id: gw_db::new_id(),
                    name,
                    slug,
                    description,
                    source_kind: source.to_owned(),
                    steam_app_id: game.steam_app_id,
                    steam_server_app_id: game.steam_server_app_id,
                    supports_windows: game.metadata.supports_windows,
                    supports_linux: game.metadata.supports_linux,
                    latest_version: String::new(),
                    latest_version_checked_at: None,
                    default_profile_id: None,
                    cover_image_url: cover,
                    header_image_url: header,
                    store_url: store,
                    created_at: at.clone(),
                    updated_at: at.clone(),
                    developers,
                    publishers,
                    genres,
                },
                true,
            ),
            Some(mut row) => {
                // The local slug stays when the game was matched by its Steam ids.
                let mut set = |field: &'static str, differs: bool| {
                    if differs {
                        changed.push(field.to_owned());
                    }
                };
                set("name", row.name != name);
                set("description", row.description != description);
                set(
                    "steam_app_id",
                    game.steam_app_id.is_some() && row.steam_app_id != game.steam_app_id,
                );
                set(
                    "steam_server_app_id",
                    game.steam_server_app_id.is_some()
                        && row.steam_server_app_id != game.steam_server_app_id,
                );
                set(
                    "supports_windows",
                    row.supports_windows != game.metadata.supports_windows,
                );
                set(
                    "supports_linux",
                    row.supports_linux != game.metadata.supports_linux,
                );
                let ids = [row.steam_app_id, row.steam_server_app_id];
                for (field, kind, current, new) in [
                    (
                        "cover_image_url",
                        KIND_COVER,
                        &mut row.cover_image_url,
                        cover,
                    ),
                    (
                        "header_image_url",
                        KIND_HEADER,
                        &mut row.header_image_url,
                        header,
                    ),
                ] {
                    // An image set here wins, and an import without one clears nothing.
                    let own = !current.is_empty()
                        || index.uploads.contains(&(row.id.clone(), kind.to_owned()));
                    if !own && !new.is_empty() && !is_steam_default(&new, &ids) {
                        set(field, true);
                        *current = new;
                    }
                }
                set("store_url", row.store_url != store);
                set("developers", row.developers != developers);
                set("publishers", row.publishers != publishers);
                set("genres", row.genres != genres);
                row.name = name;
                row.description = description;
                row.steam_app_id = game.steam_app_id.or(row.steam_app_id);
                row.steam_server_app_id = game.steam_server_app_id.or(row.steam_server_app_id);
                row.supports_windows = game.metadata.supports_windows;
                row.supports_linux = game.metadata.supports_linux;
                row.store_url = store;
                row.developers = developers;
                row.publishers = publishers;
                row.genres = genres;
                (row, false)
            }
        };

        if let (false, Some(url)) = (is_new, license) {
            let known = SqlGameLicenseRepo::new(self.db.clone()).url(&row.id).await;
            let known = known.map_err(|e| vec![format!("the catalog cannot be read: {e}")])?;
            if known.as_deref() != Some(url) {
                changed.push("eula_url".to_owned());
            }
        }

        let moved = match (&checked, &current) {
            (Some(checked), Some(current)) if index.with_servers.contains(&row.id) => {
                let read = |json: &str| Definition::from_json(json);
                match (read(&current.definition_json), read(&checked.json)) {
                    (Ok(old), Ok(next)) => moved_files(&old, &next, &row.source_kind),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        let mut held = Vec::new();
        let checked = if self.upstream && !moved.is_empty() {
            held = moved;
            None
        } else {
            warnings.extend(
                moved
                    .into_iter()
                    .map(|what| format!("the game has servers, and their files stay: {what}")),
            );
            checked
        };

        let profile = match (checked, current) {
            (Some(checked), None) => {
                changed.push("default_profile".to_owned());
                Some(ProfileWrite::Create(ProfileRow {
                    id: gw_db::new_id(),
                    game_id: row.id.clone(),
                    kind: KIND_DEFAULT.to_owned(),
                    name: row.name.clone(),
                    owner_id: None,
                    allow_auto_delete: false,
                    origin: self.origin().to_owned(),
                    review_required: self.legacy,
                    definition_json: checked.json,
                    schema_version: checked.schema_version,
                    version: 1,
                    created_at: at.clone(),
                    updated_at: at.clone(),
                }))
            }
            (Some(checked), Some(current)) if current.definition_json != checked.json => {
                changed.push("default_profile".to_owned());
                let version = current.version;
                Some(ProfileWrite::Update(
                    ProfileRow {
                        origin: if self.legacy {
                            self.origin().to_owned()
                        } else {
                            current.origin.clone()
                        },
                        review_required: self.legacy || current.review_required,
                        definition_json: checked.json,
                        schema_version: checked.schema_version,
                        updated_at: at.clone(),
                        ..current
                    },
                    version,
                ))
            }
            _ => None,
        };
        let mut row = row;
        if !is_new && !changed.is_empty() {
            row.updated_at = at;
        }
        let entry = ImportEntry {
            slug: String::new(),
            name: String::new(),
            changed: if is_new { Vec::new() } else { changed },
            warnings,
            held,
        };
        match existing_at {
            Some(at) => index.replace(at, row.clone()),
            None => index.push(row.clone()),
        }
        if starts_to_follow {
            let manager = GameManager::linked(MANAGED_UPSTREAM, &game.slug);
            index.managers.insert(row.id.clone(), manager);
        }
        Ok((
            if is_new {
                Plan::New(row, profile)
            } else if (starts_to_follow || has_news) && entry.changed.is_empty() {
                Plan::Adopt(row)
            } else {
                Plan::Update(row, profile)
            },
            texts,
            entry,
        ))
    }
}

fn plan_game(plan: &Plan) -> &GameRow {
    match plan {
        Plan::New(row, _) | Plan::Update(row, _) | Plan::Adopt(row) => row,
    }
}

/// Remove `extra_args` from every launch step of a definition document; whether any step had
/// some.
fn strip_extra_args(document: &mut Value) -> bool {
    let mut removed = false;
    if let Some(steps) = document.get_mut("launch").and_then(Value::as_array_mut) {
        for step in steps {
            if let Some(map) = step.as_object_mut()
                && let Some(Value::Array(args)) = map.remove("extra_args")
            {
                removed |= !args.is_empty();
            }
        }
    }
    removed
}

/// Give the launch steps of `document` the extra arguments the stored definition has for the
/// same step key, so an import without the right to set them never wipes local ones.
fn keep_extra_args(document: &mut Value, stored: &str) {
    let Ok(stored) = serde_json::from_str::<Value>(stored) else {
        return;
    };
    let local: BTreeMap<String, Value> = stored
        .get("launch")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let key = step.get("key")?.as_str()?.to_owned();
            let args = step.get("extra_args")?.clone();
            args.as_array()
                .is_some_and(|a| !a.is_empty())
                .then_some((key, args))
        })
        .collect();
    if let Some(steps) = document.get_mut("launch").and_then(Value::as_array_mut) {
        for step in steps {
            let Some(key) = step.get("key").and_then(Value::as_str).map(str::to_owned) else {
                continue;
            };
            if let (Some(args), Some(map)) = (local.get(&key), step.as_object_mut()) {
                map.insert("extra_args".to_owned(), args.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn extra_args_are_stripped_and_kept_per_step() {
        let mut document = json!({"launch": [
            {"key": "a", "extra_args": ["-x"]},
            {"key": "b", "extra_args": []},
            {"key": "c"},
        ]});
        assert!(strip_extra_args(&mut document));
        assert!(!strip_extra_args(&mut document));
        let stored = json!({"launch": [{"key": "a", "extra_args": ["-local"]}]}).to_string();
        keep_extra_args(&mut document, &stored);
        assert_eq!(document["launch"][0]["extra_args"], json!(["-local"]));
        assert!(document["launch"][1].get("extra_args").is_none());
    }

    #[test]
    fn since_defaults_to_the_last_26_hours_and_rejects_text() {
        let default = parse_since(None).unwrap();
        let cutoff = timestamp(now() - time::Duration::hours(25));
        assert!(default < cutoff, "{default} < {cutoff}");
        assert_eq!(
            parse_since(Some("2026-01-02T03:04:05+02:00")).unwrap(),
            "2026-01-02T01:04:05.000Z"
        );
        assert!(parse_since(Some("yesterday")).is_err());
    }

    #[test]
    fn bundles_are_checked_before_games_are_read() {
        let ok = json!({"format": FORMAT, "schema_version": 1, "games": [{"slug": 1}]});
        let bundle = RawBundle::parse(ok.to_string().as_bytes(), 1 << 20).unwrap();
        assert_eq!(bundle.games.len(), 1);
        for bad in [
            json!({"format": "other", "schema_version": 1, "games": []}),
            json!({"format": FORMAT, "schema_version": 2, "games": []}),
            json!({"format": FORMAT, "schema_version": 1, "games": [], "extra": 1}),
        ] {
            assert!(RawBundle::parse(bad.to_string().as_bytes(), 1 << 20).is_err());
        }
        assert!(matches!(
            RawBundle::parse(ok.to_string().as_bytes(), 10),
            Err(BundleError::TooLarge(10))
        ));
    }
}
