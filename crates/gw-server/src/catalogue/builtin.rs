//! Built-in game definitions the catalogue offers for import on demand.
//!
//! A built-in is a JSON document compiled into the binary: the game's metadata, the
//! definition of its default profile, the version check that finds and verifies its server
//! files, and the prerequisites and licence an operator has to meet. Nothing is created at
//! startup; [`Builtins::add`] copies one into the catalogue when an authorised user asks.
//!
//! The Minecraft Java definition doubles as the reference for the manual game path.

use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{KIND_DEFAULT, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::{DbError, new_id};
use gw_gamedef::{Definition, Requirements, validate_definition};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::games::{Slug, clean_description, clean_name, list_json, store_url};
use super::manual::version_check::{CheckSetup, VersionCheckConfig};
use super::profiles::ProfileRules;
use super::source::GameSource;
use crate::auth::{now, timestamp};
use crate::error::ApiError;

/// The Minecraft Java Edition definition.
const MINECRAFT_JAVA: &str = include_str!("../../catalogue/builtin/minecraft-java.json");

/// Every built-in document, in display order.
const DOCUMENTS: &[&str] = &[MINECRAFT_JAVA];

/// Catalogue metadata of a built-in game.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BuiltinGameInfo {
    /// Unique URL-safe name the game gets in the catalogue.
    pub slug: String,
    /// Name shown in the UI.
    pub name: String,
    /// Free text.
    pub description: String,
    /// A Windows build exists.
    pub supports_windows: bool,
    /// A Linux build exists.
    pub supports_linux: bool,
    /// Store or project page.
    pub store_url: String,
    /// Developers.
    pub developers: Vec<String>,
    /// Publishers.
    pub publishers: Vec<String>,
    /// Genres.
    pub genres: Vec<String>,
}

/// A licence agreement a user must accept explicitly; it is never accepted automatically.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Eula {
    /// Where the agreement is published.
    pub url: String,
    /// The definition placeholder that renders the acceptance (`true` or `false`).
    pub placeholder: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuiltinCheck {
    allowed_download_hosts: Vec<String>,
    config: VersionCheckConfig,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    id: String,
    game: BuiltinGameInfo,
    #[serde(default)]
    eula: Option<Eula>,
    version_check: BuiltinCheck,
    definition: Value,
}

/// A built-in game, checked when it was loaded.
#[derive(Debug, Clone)]
pub struct BuiltinGame {
    id: String,
    game: BuiltinGameInfo,
    requires: Option<Requirements>,
    eula: Option<Eula>,
    check: CheckSetup,
    definition: Value,
}

impl BuiltinGame {
    fn from_document(text: &str) -> Result<Self, BuiltinError> {
        let doc: Document = serde_json::from_str(text).map_err(BuiltinError::Parse)?;
        let id = doc.id;
        let bad = |reason: String| BuiltinError::Invalid {
            id: id.clone(),
            reason,
        };
        Slug::check(&id).map_err(bad)?;
        Slug::check(&doc.game.slug).map_err(bad)?;
        let parsed = serde_json::from_value::<Definition>(doc.definition.clone())
            .map_err(|e| bad(format!("definition: {e}")))?;
        validate_definition(&parsed).map_err(|e| bad(format!("definition: {e}")))?;
        let check = CheckSetup {
            enabled: true,
            auto_fetch: true,
            allowed_download_hosts: doc.version_check.allowed_download_hosts,
            config: doc.version_check.config,
        }
        .validated()
        .map_err(bad)?;
        Ok(Self {
            id,
            game: doc.game,
            requires: parsed.requires,
            eula: doc.eula,
            check,
            definition: doc.definition,
        })
    }

    /// Stable id of the built-in, also its default slug.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Catalogue metadata.
    pub fn info(&self) -> &BuiltinGameInfo {
        &self.game
    }

    /// Host prerequisites, as the definition declares them.
    pub fn requires(&self) -> Option<Requirements> {
        self.requires
    }

    /// The licence agreement a user must accept, if the game has one.
    pub fn eula(&self) -> Option<&Eula> {
        self.eula.as_ref()
    }

    /// The version check the game is added with.
    pub fn version_check(&self) -> &CheckSetup {
        &self.check
    }

    /// The definition of the default profile.
    pub fn definition(&self) -> &Value {
        &self.definition
    }
}

/// Why the built-in set is unusable or a built-in could not be added.
#[derive(Debug, thiserror::Error)]
pub enum BuiltinError {
    /// A document is not valid JSON of the expected shape.
    #[error("built-in document: {0}")]
    Parse(serde_json::Error),
    /// A document breaks a rule.
    #[error("built-in `{id}`: {reason}")]
    Invalid {
        /// Built-in id.
        id: String,
        /// What is wrong.
        reason: String,
    },
}

/// The built-in games.
#[derive(Debug, Clone)]
pub struct Builtins {
    games: Vec<BuiltinGame>,
}

impl Builtins {
    /// Parse and check every compiled-in document.
    pub fn load() -> Result<Self, BuiltinError> {
        let games = DOCUMENTS
            .iter()
            .map(|text| BuiltinGame::from_document(text))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { games })
    }

    /// The built-in games.
    pub fn list(&self) -> &[BuiltinGame] {
        &self.games
    }

    /// One built-in by id.
    pub fn get(&self, id: &str) -> Option<&BuiltinGame> {
        self.games.iter().find(|g| g.id == id)
    }

    /// Add the built-in `id` to the catalogue: the game, its default profile and its version
    /// check, in one transaction. The definition goes through the same rules as an uploaded
    /// profile. [`ApiError::Conflict`] when the slug is taken.
    pub async fn add(
        &self,
        db: &Db,
        rules: &ProfileRules,
        id: &str,
        by: Option<&str>,
    ) -> Result<GameRow, ApiError> {
        let game = self
            .get(id)
            .ok_or_else(|| ApiError::not_found("no such built-in game"))?;
        let checked = rules.check_default(&game.definition)?;
        let info = &game.game;
        let invalid = ApiError::Validation;
        let at = timestamp(now());
        let row = GameRow {
            id: new_id(),
            name: clean_name(&info.name).map_err(invalid)?,
            slug: Slug::check(&info.slug).map_err(invalid)?,
            description: clean_description(&info.description).map_err(invalid)?,
            source_kind: GameSource::Manual.as_str().to_owned(),
            steam_app_id: None,
            steam_server_app_id: None,
            supports_windows: info.supports_windows,
            supports_linux: info.supports_linux,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            cover_image_url: String::new(),
            header_image_url: String::new(),
            store_url: store_url(&info.store_url).map_err(invalid)?,
            created_at: at.clone(),
            updated_at: at.clone(),
            developers: list_json("developers", &info.developers).map_err(invalid)?,
            publishers: list_json("publishers", &info.publishers).map_err(invalid)?,
            genres: list_json("genres", &info.genres).map_err(invalid)?,
        };
        let profile = ProfileRow {
            id: new_id(),
            game_id: row.id.clone(),
            kind: KIND_DEFAULT.to_owned(),
            name: format!("{} default", row.name),
            owner_id: None,
            allow_auto_delete: false,
            origin: gw_db::repo::profiles::ORIGIN_NATIVE.to_owned(),
            review_required: false,
            definition_json: checked.json,
            schema_version: checked.schema_version,
            version: 1,
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let check = game.check.to_row(&row.id, by, &at);
        let (games, profiles, files) = (
            SqlGameRepo::new(db.clone()),
            SqlProfileRepo::new(db.clone()),
            SqlGameFileRepo::new(db.clone()),
        );
        let (insert_game, insert_profile) = (row.clone(), profile);
        db.tx(move |tx| {
            Box::pin(async move {
                games.create_in(tx, &insert_game).await?;
                profiles.create_in(tx, &insert_profile).await?;
                files.put_check_in(tx, &check).await?;
                Ok(())
            })
        })
        .await
        .map_err(|e| match e {
            DbError::Conflict => ApiError::Conflict("the slug is already in use".into()),
            other => ApiError::internal(other),
        })?;
        Ok(row)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../gw-gamedef/tests/fixtures/minecraft-java.json");

    #[test]
    fn the_compiled_in_documents_load() {
        let builtins = Builtins::load().expect("loads");
        let minecraft = builtins.get("minecraft-java").expect("minecraft");
        assert_eq!(minecraft.info().slug, "minecraft-java");
        assert_eq!(
            minecraft.requires(),
            Some(Requirements {
                java_min_major: Some(25),
                ..Requirements::default()
            })
        );
        assert!(minecraft.eula().is_some());
    }

    #[test]
    fn the_definition_matches_the_gamedef_fixture() {
        let builtins = Builtins::load().expect("loads");
        let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
        assert_eq!(
            builtins
                .get("minecraft-java")
                .expect("minecraft")
                .definition(),
            &fixture
        );
    }

    #[test]
    fn the_version_check_stays_on_the_mojang_hosts() {
        let builtins = Builtins::load().expect("loads");
        let check = builtins
            .get("minecraft-java")
            .expect("minecraft")
            .version_check();
        assert!(
            check
                .config
                .url
                .starts_with("https://piston-meta.mojang.com/")
        );
        assert!(
            check
                .allowed_download_hosts
                .iter()
                .all(|h| h.ends_with(".mojang.com"))
        );
    }

    #[test]
    fn a_document_with_an_out_of_range_java_version_is_refused() {
        let text = MINECRAFT_JAVA.replace("\"java_min_major\": 25", "\"java_min_major\": 0");
        assert!(matches!(
            BuiltinGame::from_document(&text),
            Err(BuiltinError::Invalid { .. })
        ));
    }
}
