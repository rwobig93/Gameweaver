//! Portable single items: one profile or one game as a versioned JSON document, the import
//! of those, of catalog bundles and of original `GameWeaver` game exports, and the CSV export
//! of the game list.
//!
//! Documents:
//! - `gameweaver-profile` (`schema_version` 1): the game's identity (slug and Steam ids), the
//!   profile kind and name, and the definition or overlay.
//! - `gameweaver-game` (`schema_version` 1): one catalog bundle game with its default profile.
//! - `gameweaver-catalog`: a bundle of the catalog sharing routes.
//! - the original export, detected by its property names and converted by
//!   [`super::legacy_import`].
//!
//! Imports are untrusted input. Games and default profiles go through the catalog
//! [`Importer`] (per-game validation, extra argument stripping without `settings.manage`, one
//! transaction); shared profiles go through the same [`ProfileRules`] as the profiles API.
//! Exports hold placeholders only, never values, and nothing about servers or hosts.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use gw_db::Db;
use gw_db::repo::games::{GameQuery, GameRepo, GameRow, GameSort, SqlGameRepo};
use gw_db::repo::grants::SqlGrantRepo;
use gw_db::repo::profiles::{KIND_DEFAULT, KIND_SHARED, ProfileRepo, ProfileRow, SqlProfileRepo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::export::{
    BundleError, BundleGame, DEFAULT_MAX_IMPORT_BYTES, Exporter, Found, GameKeys, ImportReport,
    Importer, Index, MAX_IMPORT_SETTING, RawBundle,
};
use super::games::{ImagePolicy, list_from_json};
use super::legacy_import::{LegacyConverter, is_legacy};
use super::profiles::{
    DEFAULT_MAX_FILE_BYTES, MAX_FILE_BYTES_SETTING, ProfileLayers, ProfileRules,
};
use super::{DEFAULT_IMAGE_HOSTS, IMAGE_HOSTS_SETTING};
use crate::auth::{now, timestamp};
use crate::error::ApiError;
use crate::rbac::Scope;
use crate::rbac::manage::grant_owner_in;
use crate::settings::Settings;

/// `kind` of a profile document.
pub const PROFILE_KIND: &str = "gameweaver-profile";
/// `kind` of a game document.
pub const GAME_KIND: &str = "gameweaver-game";
/// The only schema version of profile and game documents.
pub const SCHEMA_VERSION: u32 = 1;
/// Longest profile name.
const MAX_NAME: usize = 128;
/// Most diff entries returned.
const MAX_DIFF: usize = 500;
const PAGE: u64 = 500;

/// The identity of a game inside a profile document.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GameRef {
    /// The game's slug; matches a game whose dedicated server app is not known here.
    pub slug: String,
    /// Name shown in the UI; informational.
    #[serde(default)]
    pub name: String,
    /// `steam` or `manual`; informational.
    #[serde(default)]
    pub source_kind: String,
    /// Steam app id of the game.
    #[serde(default)]
    #[schema(required = true)]
    pub steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server; the first match key.
    #[serde(default)]
    #[schema(required = true)]
    pub steam_server_app_id: Option<i64>,
}

impl GameRef {
    fn keys(&self) -> GameKeys<'_> {
        GameKeys {
            slug: &self.slug,
            server_app_id: self.steam_server_app_id,
            app_id: self.steam_app_id,
        }
    }
}

/// Kind and name of the exported profile.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileMeta {
    /// `default` (a full definition) or `shared` (an overlay).
    pub kind: String,
    /// Profile name, 1 to 128 characters.
    pub name: String,
}

/// A profile as a portable document.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProfileExport {
    /// Always `gameweaver-profile`.
    pub kind: &'static str,
    /// Always 1.
    pub schema_version: u32,
    /// The game the profile belongs to.
    pub game: GameRef,
    /// Kind and name.
    pub profile: ProfileMeta,
    /// A game definition for `default`, a profile overlay for `shared`; see
    /// `docs/dev/game-definitions.md`.
    #[schema(value_type = Object)]
    pub definition: Value,
}

/// A game and its default profile as a portable document.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GameExport {
    /// Always `gameweaver-game`.
    pub kind: &'static str,
    /// Always 1.
    pub schema_version: u32,
    /// The game with its metadata and default profile.
    pub game: BundleGame,
}

/// A parsed `gameweaver-profile` document.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDocument {
    #[serde(rename = "kind")]
    _kind: String,
    schema_version: u32,
    game: GameRef,
    profile: ProfileMeta,
    definition: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GameDocument {
    #[serde(rename = "kind")]
    _kind: String,
    schema_version: u32,
    game: Value,
}

/// A parsed import document.
#[derive(Debug)]
pub enum PortableDoc {
    /// One profile.
    Profile(Box<ProfileDocument>),
    /// One game with its default profile, as a raw bundle game.
    Game(Value),
    /// A catalog bundle.
    Catalog(RawBundle),
    /// An original `GameWeaver` game export.
    Legacy(Value),
}

impl PortableDoc {
    /// Read a document from JSON, plain or gzip (detected by its magic bytes). `cap` limits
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
        let text = text.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&text);
        let value: Value = serde_json::from_slice(text)
            .map_err(|e| BundleError::Invalid(format!("not a JSON document: {e}")))?;
        let invalid =
            |e: serde_json::Error| BundleError::Invalid(format!("not a valid document: {e}"));
        let field = |name: &str| value.get(name).and_then(Value::as_str);
        if field("format") == Some(super::export::FORMAT) {
            return Ok(Self::Catalog(RawBundle::parse(text, cap)?));
        }
        match field("kind") {
            Some(PROFILE_KIND) => {
                let doc: ProfileDocument = serde_json::from_value(value).map_err(invalid)?;
                Self::version(doc.schema_version)?;
                Ok(Self::Profile(Box::new(doc)))
            }
            Some(GAME_KIND) => {
                let doc: GameDocument = serde_json::from_value(value).map_err(invalid)?;
                Self::version(doc.schema_version)?;
                Ok(Self::Game(doc.game))
            }
            Some(other) => Err(BundleError::Invalid(format!(
                "kind: `{}` is not a Gameweaver document",
                other.chars().take(40).collect::<String>()
            ))),
            None if is_legacy(&value) => Ok(Self::Legacy(value)),
            None if value.get("format").is_some() => Err(BundleError::Invalid(format!(
                "format: must be {}",
                super::export::FORMAT
            ))),
            None => Err(BundleError::Invalid(
                "not a Gameweaver export: it has no `kind` or `format` field and is not an \
                 original GameWeaver game export"
                    .into(),
            )),
        }
    }

    fn version(found: u32) -> Result<(), BundleError> {
        if found == SCHEMA_VERSION {
            Ok(())
        } else {
            Err(BundleError::Invalid(format!(
                "schema_version: only {SCHEMA_VERSION} is supported"
            )))
        }
    }

    /// What the document is, as named in the report.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Profile(_) => "profile",
            Self::Game(_) => "game",
            Self::Catalog(_) => "catalog",
            Self::Legacy(_) => "legacy",
        }
    }
}

/// What the caller may do, resolved by the route from the account's grants.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    /// Holds the global `game.manage`.
    pub manage_games: bool,
    /// Holds the global `profile.edit`.
    pub edit_profiles: bool,
    /// Holds the global `settings.manage`.
    pub manage_settings: bool,
    /// The account that becomes the owner of an imported shared profile.
    pub account_id: Option<String>,
}

/// One change between the stored default profile and the imported one.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DiffEntry {
    /// `resources`, `launch`, `items` or another top-level section of the definition.
    pub section: String,
    /// The resource or step key; `resource: path[category]key` for items.
    pub key: String,
    /// `added`, `removed` or `changed`.
    pub change: &'static str,
}

/// A shared profile an import added.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SharedProfileEntry {
    /// The new profile's id; null on a dry run.
    #[schema(required = true)]
    pub id: Option<String>,
    /// Profile name.
    pub name: String,
    /// Slug of the game it belongs to.
    pub game_slug: String,
}

/// What an import did, or with `dry_run` would do.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortableReport {
    /// `profile`, `game`, `catalog` or `legacy`.
    pub kind: &'static str,
    /// Nothing was written.
    pub dry_run: bool,
    /// `legacy` for a converted original export: its profiles are best-effort and need a
    /// review; null otherwise.
    #[schema(required = true)]
    pub origin: Option<&'static str>,
    /// The imported definitions should be reviewed before servers use them.
    pub review_required: bool,
    /// Games and default profiles added, changed, unchanged or turned down.
    pub report: ImportReport,
    /// The shared profile a `gameweaver-profile` document of kind `shared` adds.
    #[schema(required = true)]
    pub shared_profile: Option<SharedProfileEntry>,
    /// How the imported default profile differs from the stored one; for single documents.
    pub diff: Vec<DiffEntry>,
    /// What the conversion of an original export dropped or changed.
    pub issues: Vec<String>,
}

impl PortableReport {
    /// Whether the import wrote anything.
    pub fn wrote(&self) -> bool {
        !self.dry_run
            && (!self.report.new.is_empty()
                || !self.report.updated.is_empty()
                || self.shared_profile.is_some())
    }

    /// One line for the audit log.
    pub fn summary(&self) -> String {
        match &self.shared_profile {
            Some(profile) => format!("added shared profile {}", profile.name),
            None => self.report.summary(),
        }
    }
}

fn clean_profile_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "name: 1 to {MAX_NAME} characters without control characters"
        )));
    }
    Ok(name.to_owned())
}

/// Exports, imports and the CSV of the catalog's portable documents.
pub struct Portable {
    db: Db,
    hosts: Vec<String>,
    limit: i64,
}

impl Portable {
    /// A service with the image hosts and size limit from the settings.
    pub fn from_settings(db: Db, settings: Option<&Settings>) -> Self {
        Self {
            db,
            hosts: settings
                .and_then(|s| s.get::<Vec<String>>(IMAGE_HOSTS_SETTING).ok())
                .unwrap_or_else(|| {
                    DEFAULT_IMAGE_HOSTS
                        .iter()
                        .map(|h| (*h).to_owned())
                        .collect()
                }),
            limit: settings
                .and_then(|s| s.get::<i64>(MAX_FILE_BYTES_SETTING).ok())
                .unwrap_or(DEFAULT_MAX_FILE_BYTES),
        }
    }

    /// The largest import document in bytes after decompression.
    pub fn import_cap(settings: &Settings) -> u64 {
        let cap = settings
            .get::<i64>(MAX_IMPORT_SETTING)
            .unwrap_or(DEFAULT_MAX_IMPORT_BYTES);
        u64::try_from(cap).unwrap_or(0)
    }

    fn rules(&self) -> ProfileRules {
        ProfileRules::with_limit(self.limit)
    }

    fn importer(&self, allow_extra_args: bool) -> Importer {
        Importer::new(
            self.db.clone(),
            ImagePolicy::new(self.hosts.clone()),
            self.rules(),
            allow_extra_args,
        )
    }

    async fn games(&self) -> Result<Vec<GameRow>, ApiError> {
        let repo = SqlGameRepo::new(self.db.clone());
        let mut rows = Vec::new();
        loop {
            let (page, total) = repo
                .list(&GameQuery {
                    q: None,
                    source_kind: None,
                    windows: false,
                    linux: false,
                    ids: None,
                    sort: GameSort::Name,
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

    /// The game a document names; see [`Index::find`]. Several that fit are none.
    async fn matching_game(&self, keys: GameKeys<'_>) -> Result<Option<GameRow>, ApiError> {
        let index = Index::new(self.games().await?);
        Ok(match index.find(keys) {
            Found::One(at) => Some(index.take(at)),
            Found::None | Found::Several => None,
        })
    }

    /// A profile as a portable document.
    pub async fn export_profile(&self, row: &ProfileRow) -> Result<ProfileExport, ApiError> {
        if row.kind != KIND_DEFAULT && row.kind != KIND_SHARED {
            return Err(ApiError::Validation(
                "server profiles belong to their server and are not exported".into(),
            ));
        }
        let game = SqlGameRepo::new(self.db.clone())
            .get(&row.game_id)
            .await
            .map_err(ApiError::internal)?;
        let definition = serde_json::from_str(&row.definition_json)
            .map_err(|e| ApiError::internal(anyhow::anyhow!("stored profile {}: {e}", row.id)))?;
        Ok(ProfileExport {
            kind: PROFILE_KIND,
            schema_version: SCHEMA_VERSION,
            game: GameRef {
                slug: game.slug,
                name: game.name,
                source_kind: game.source_kind,
                steam_app_id: game.steam_app_id,
                steam_server_app_id: game.steam_server_app_id,
            },
            profile: ProfileMeta {
                kind: row.kind.clone(),
                name: row.name.clone(),
            },
            definition,
        })
    }

    /// A game and its default profile as a portable document; `None` when it does not exist.
    pub async fn export_game(&self, game_id: &str) -> Result<Option<GameExport>, ApiError> {
        let game = match SqlGameRepo::new(self.db.clone()).get(game_id).await {
            Ok(game) => game,
            Err(gw_db::DbError::NotFound) => return Ok(None),
            Err(other) => return Err(ApiError::internal(other)),
        };
        Ok(Some(GameExport {
            kind: GAME_KIND,
            schema_version: SCHEMA_VERSION,
            game: self.bundle_game(&game.slug).await?,
        }))
    }

    async fn bundle_game(&self, slug: &str) -> Result<BundleGame, ApiError> {
        let slugs = BTreeSet::from([slug.to_owned()]);
        Exporter::new(self.db.clone())
            .export(Some(&slugs))
            .await?
            .games
            .into_iter()
            .next()
            .ok_or_else(|| ApiError::not_found("no such game"))
    }

    /// The game list as CSV. Cells that a spreadsheet would read as a formula start with `'`.
    pub async fn games_csv(&self) -> Result<String, ApiError> {
        let mut out = String::new();
        csv_row(
            &mut out,
            &[
                "name",
                "slug",
                "source",
                "steam_app_id",
                "steam_server_app_id",
                "supports_windows",
                "supports_linux",
                "latest_version",
                "genres",
                "developers",
                "publishers",
                "store_url",
                "updated_at",
            ]
            .map(str::to_owned),
        );
        for game in self.games().await? {
            let id = |v: Option<i64>| v.map_or_else(String::new, |v| v.to_string());
            csv_row(
                &mut out,
                &[
                    game.name.clone(),
                    game.slug.clone(),
                    game.source_kind.clone(),
                    id(game.steam_app_id),
                    id(game.steam_server_app_id),
                    game.supports_windows.to_string(),
                    game.supports_linux.to_string(),
                    game.latest_version.clone(),
                    list_from_json(&game.genres).join("; "),
                    list_from_json(&game.developers).join("; "),
                    list_from_json(&game.publishers).join("; "),
                    game.store_url.clone(),
                    game.updated_at.clone(),
                ],
            );
        }
        Ok(out)
    }

    /// Validate `doc` and, unless `dry_run`, write it. The caller's rights decide what is
    /// allowed: games, default profiles and bundles need `game.manage`, shared profiles
    /// `profile.edit` (and `settings.manage` for free-form arguments and new resources).
    pub async fn import(
        &self,
        doc: PortableDoc,
        caller: &Caller,
        dry_run: bool,
    ) -> Result<PortableReport, ApiError> {
        let kind = doc.name();
        let mut issues = Vec::new();
        let (raw, origin) = match doc {
            PortableDoc::Catalog(bundle) => {
                Self::need_games(caller)?;
                (bundle, None)
            }
            PortableDoc::Game(game) => {
                Self::need_games(caller)?;
                (Self::single(game), None)
            }
            PortableDoc::Legacy(document) => {
                Self::need_games(caller)?;
                let converted = LegacyConverter::new(ImagePolicy::new(self.hosts.clone()))
                    .convert(document)
                    .map_err(ApiError::Validation)?;
                issues = converted.notes;
                let value = serde_json::to_value(&converted.game).map_err(ApiError::internal)?;
                (Self::single(value), Some("legacy"))
            }
            PortableDoc::Profile(parts) => match parts.profile.kind.as_str() {
                "shared" => return self.import_shared(*parts, caller, dry_run).await,
                "default" => {
                    Self::need_games(caller)?;
                    (self.default_profile_bundle(*parts).await?, None)
                }
                _ => {
                    return Err(ApiError::Validation(
                        "profile.kind: must be default or shared".into(),
                    ));
                }
            },
        };
        let diff = if raw.games.len() == 1 && kind != "catalog" {
            self.diff_for(&raw.games[0]).await?
        } else {
            Vec::new()
        };
        let report = self
            .importer(caller.manage_settings)
            .legacy(origin.is_some())
            .import(raw, dry_run)
            .await?;
        Ok(PortableReport {
            kind,
            dry_run,
            origin,
            review_required: origin.is_some(),
            report,
            shared_profile: None,
            diff,
            issues,
        })
    }

    fn need_games(caller: &Caller) -> Result<(), ApiError> {
        if caller.manage_games {
            Ok(())
        } else {
            Err(ApiError::Forbidden(
                "importing games and default profiles requires the `game.manage` permission".into(),
            ))
        }
    }

    fn single(game: Value) -> RawBundle {
        RawBundle {
            generated_at: String::new(),
            source_instance: String::new(),
            games: vec![game],
        }
    }

    /// The stored game with its default profile replaced by the document's definition, so the
    /// importer changes the profile and nothing else.
    async fn default_profile_bundle(&self, parts: ProfileDocument) -> Result<RawBundle, ApiError> {
        let Some(game) = self.matching_game(parts.game.keys()).await? else {
            return Err(ApiError::not_found(
                "no game matches the profile's slug or Steam server app id; import the game first",
            ));
        };
        let mut bundled = self.bundle_game(&game.slug).await?;
        bundled.default_profile = Some(parts.definition);
        Ok(Self::single(
            serde_json::to_value(&bundled).map_err(ApiError::internal)?,
        ))
    }

    async fn import_shared(
        &self,
        parts: ProfileDocument,
        caller: &Caller,
        dry_run: bool,
    ) -> Result<PortableReport, ApiError> {
        if !caller.edit_profiles {
            return Err(ApiError::Forbidden(
                "importing shared profiles requires the `profile.edit` permission".into(),
            ));
        }
        let name = clean_profile_name(&parts.profile.name)?;
        let Some(game) = self.matching_game(parts.game.keys()).await? else {
            return Err(ApiError::not_found(
                "no game matches the profile's slug or Steam server app id; import the game first",
            ));
        };
        let repo = SqlProfileRepo::new(self.db.clone());
        let default = repo
            .default_for_game(&game.id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| {
                ApiError::Conflict("the game has no default profile; create it first".into())
            })?;
        let layers = ProfileLayers::parse(&default, None)?;
        let checked = self
            .rules()
            .check_overlay(&layers.game_default, &parts.definition)?;
        if checked.requires_admin && !caller.manage_settings {
            return Err(ApiError::Forbidden(
                "free-form extra arguments and new resources in a profile need the \
                 `settings.manage` permission"
                    .into(),
            ));
        }
        let at = timestamp(now());
        let owner = caller.account_id.clone();
        let row = ProfileRow {
            id: gw_db::new_id(),
            game_id: game.id.clone(),
            kind: KIND_SHARED.to_owned(),
            name: name.clone(),
            owner_id: owner.clone(),
            allow_auto_delete: false,
            origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: checked.json,
            schema_version: checked.schema_version,
            version: 1,
            created_at: at.clone(),
            updated_at: at,
        };
        let entry = SharedProfileEntry {
            id: (!dry_run).then(|| row.id.clone()),
            name,
            game_slug: game.slug,
        };
        if !dry_run {
            let (grants, profiles) = (SqlGrantRepo::new(self.db.clone()), repo.clone());
            self.db
                .tx(move |tx| {
                    Box::pin(async move {
                        profiles.create_in(tx, &row).await?;
                        if let Some(owner) = owner {
                            let key = Scope::profile(row.id.clone()).key().clone();
                            grant_owner_in(tx, &grants, &key, &owner).await?;
                        }
                        Ok(())
                    })
                })
                .await
                .map_err(ApiError::internal)?;
        }
        Ok(PortableReport {
            kind: "profile",
            dry_run,
            origin: None,
            review_required: false,
            report: ImportReport {
                dry_run,
                ..ImportReport::default()
            },
            shared_profile: Some(entry),
            diff: Vec::new(),
            issues: Vec::new(),
        })
    }

    /// How the game's imported default profile differs from the stored one. Empty when the
    /// document cannot be read or names a new game; the importer reports those.
    async fn diff_for(&self, game: &Value) -> Result<Vec<DiffEntry>, ApiError> {
        let Ok(incoming) = serde_json::from_value::<BundleGame>(game.clone()) else {
            return Ok(Vec::new());
        };
        let Some(new) = incoming.default_profile.as_ref() else {
            return Ok(Vec::new());
        };
        let Some(existing) = self
            .matching_game(GameKeys {
                slug: &incoming.slug,
                server_app_id: incoming.steam_server_app_id,
                app_id: incoming.steam_app_id,
            })
            .await?
        else {
            return Ok(Vec::new());
        };
        let stored = SqlProfileRepo::new(self.db.clone())
            .default_for_game(&existing.id)
            .await
            .map_err(ApiError::internal)?
            .and_then(|p| serde_json::from_str::<Value>(&p.definition_json).ok());
        Ok(match stored {
            Some(old) => definition_diff(&old, new),
            None => vec![DiffEntry {
                section: "profile".into(),
                key: "default".into(),
                change: "added",
            }],
        })
    }
}

/// One CSV line. Cells starting with `=`, `+`, `-`, `@`, a tab or a carriage return get a
/// leading `'` so spreadsheets show them as text instead of evaluating a formula.
fn csv_row(out: &mut String, cells: &[String]) {
    for (at, cell) in cells.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        out.push_str(&csv_cell(cell));
    }
    out.push_str("\r\n");
}

/// One escaped CSV cell.
pub fn csv_cell(raw: &str) -> String {
    let mut text: String = raw.chars().filter(|c| *c != '\0').collect();
    // Some importers trim leading blanks and invisible characters before reading a formula.
    let visible =
        text.trim_start_matches(|c: char| c.is_whitespace() || gw_common::text::is_format_char(c));
    if text.starts_with(['\t', '\r']) || visible.starts_with(['=', '+', '-', '@']) {
        text.insert(0, '\'');
    }
    if text.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn keyed<'a>(document: &'a Value, section: &str) -> BTreeMap<String, &'a Value> {
    document
        .get(section)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry.get("key")?.as_str()?.to_owned(), entry)))
        .collect()
}

fn item_groups(resource: &Value) -> BTreeMap<String, Vec<&Value>> {
    let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for item in resource
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let text = |field: &str| item.get(field).and_then(Value::as_str).unwrap_or("");
        groups
            .entry(format!(
                "{}[{}]{}",
                text("path"),
                text("category"),
                text("key")
            ))
            .or_default()
            .push(item);
    }
    groups
}

/// The differences between two definitions: resources and launch steps by key, the items of
/// changed resources by identity, and the other sections as a whole.
pub fn definition_diff(old: &Value, new: &Value) -> Vec<DiffEntry> {
    let mut out = Vec::new();
    for section in ["resources", "launch"] {
        let (before, after) = (keyed(old, section), keyed(new, section));
        for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
            let change = match (before.get(key), after.get(key)) {
                (None, Some(_)) => "added",
                (Some(_), None) => "removed",
                (Some(a), Some(b)) if a != b => "changed",
                _ => continue,
            };
            out.push(DiffEntry {
                section: section.to_owned(),
                key: key.clone(),
                change,
            });
            if let (true, Some(a), Some(b)) = (
                section == "resources" && change == "changed",
                before.get(key),
                after.get(key),
            ) {
                let (items_before, items_after) = (item_groups(a), item_groups(b));
                for id in items_before
                    .keys()
                    .chain(items_after.keys())
                    .collect::<BTreeSet<_>>()
                {
                    let change = match (items_before.get(id), items_after.get(id)) {
                        (None, Some(_)) => "added",
                        (Some(_), None) => "removed",
                        (Some(a), Some(b)) if a != b => "changed",
                        _ => continue,
                    };
                    out.push(DiffEntry {
                        section: "items".to_owned(),
                        key: format!("{key}: {id}"),
                        change,
                    });
                }
            }
        }
    }
    let sections = |document: &Value| -> BTreeMap<String, Value> {
        document
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| !matches!(name.as_str(), "resources" | "launch"))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    };
    let (before, after) = (sections(old), sections(new));
    for name in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let change = match (before.get(name), after.get(name)) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (Some(a), Some(b)) if a != b => "changed",
            _ => continue,
        };
        out.push(DiffEntry {
            section: name.clone(),
            key: String::new(),
            change,
        });
    }
    out.truncate(MAX_DIFF);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn csv_cells_neutralize_formulas_and_quote_specials() {
        assert_eq!(csv_cell("Valheim"), "Valheim");
        for formula in ["=1+1", "+1", "-1", "@SUM(A1)", "\tcmd"] {
            assert!(csv_cell(formula).starts_with('\''), "{formula}");
        }
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_cell("=A,B"), "\"'=A,B\"");
        assert_eq!(csv_cell("line\nbreak"), "\"line\nbreak\"");
        assert_eq!(csv_cell("a=b"), "a=b");
    }

    #[test]
    fn documents_are_told_apart_and_checked() {
        let profile = json!({
            "kind": PROFILE_KIND, "schema_version": 1,
            "game": { "slug": "g" }, "profile": { "kind": "default", "name": "n" },
            "definition": { "schema_version": 1 }
        });
        assert!(matches!(
            PortableDoc::parse(profile.to_string().as_bytes(), 1 << 20),
            Ok(PortableDoc::Profile(_))
        ));
        let mut extra = profile.clone();
        extra["extra"] = json!(1);
        assert!(PortableDoc::parse(extra.to_string().as_bytes(), 1 << 20).is_err());
        let mut newer = profile;
        newer["schema_version"] = json!(2);
        assert!(PortableDoc::parse(newer.to_string().as_bytes(), 1 << 20).is_err());
        assert!(matches!(
            PortableDoc::parse(br#"{"FriendlyName":"X"}"#, 1 << 20),
            Ok(PortableDoc::Legacy(_))
        ));
        assert!(PortableDoc::parse(br#"{"unrelated":1}"#, 1 << 20).is_err());
        let other = br#"{"format":"other-bundle","schema_version":1,"games":[]}"#;
        let error = PortableDoc::parse(other, 1 << 20).expect_err("another format is refused");
        assert!(error.to_string().contains("format: must be"), "{error}");
        assert!(PortableDoc::parse(b"[]", 1 << 20).is_err());
        assert!(matches!(
            PortableDoc::parse(br#"{"FriendlyName":"X"}"#, 5),
            Err(BundleError::TooLarge(5))
        ));
    }

    #[test]
    fn the_diff_names_added_removed_and_changed_parts() {
        let old = json!({
            "schema_version": 1,
            "resources": [
                { "key": "a", "items": [{ "key": "k", "value": "1" }, { "key": "gone", "value": "x" }] },
                { "key": "b" }
            ],
            "stop": { "method": "signal" }
        });
        let new = json!({
            "schema_version": 1,
            "resources": [
                { "key": "a", "items": [{ "key": "k", "value": "2" }, { "key": "fresh", "value": "y" }] },
                { "key": "c" }
            ],
            "stop": { "method": "stdin" }
        });
        let found: Vec<String> = definition_diff(&old, &new)
            .into_iter()
            .map(|d| format!("{}|{}|{}", d.section, d.key, d.change))
            .collect();
        for want in [
            "resources|a|changed",
            "items|a: []k|changed",
            "items|a: []gone|removed",
            "items|a: []fresh|added",
            "resources|b|removed",
            "resources|c|added",
            "stop||changed",
        ] {
            assert!(found.contains(&want.to_owned()), "{want} in {found:?}");
        }
        assert!(definition_diff(&old, &old).is_empty());
    }
}
