//! Built-in game definitions the catalog offers for import on demand.
//!
//! A built-in is a JSON document compiled into the binary: the game's metadata, the
//! definition of its default profile, the version check that finds and verifies its server
//! files, and the prerequisites and license an operator has to meet. Nothing is created at
//! startup; [`Builtins::add`] copies one into the catalog when an authorized user asks.
//!
//! The Minecraft Java definition doubles as the reference for the manual game path.

use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{KIND_DEFAULT, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::{DbError, new_id};
use gw_gamedef::Requirements;
use serde_json::Value;

use super::entry::{CheckedEntry, Entry};
pub use super::entry::{Eula, GameInfo};
use super::link::LinkTarget;
use super::manual::version_check::CheckSetup;
use super::profiles::{DEFAULT_MAX_FILE_BYTES, ProfileRules};
use super::source::GameSource;
use crate::auth::{now, timestamp};
use crate::error::ApiError;

/// The Minecraft Java Edition definition.
const MINECRAFT_JAVA: &str = include_str!("../../catalog/builtin/minecraft-java.json");

/// Every built-in document, in display order.
const DOCUMENTS: &[&str] = &[MINECRAFT_JAVA];

/// A built-in game, checked when it was loaded.
#[derive(Debug, Clone)]
pub struct BuiltinGame {
    entry: Entry,
    checked: CheckedEntry,
    check: CheckSetup,
}

impl BuiltinGame {
    fn from_document(text: &str) -> Result<Self, BuiltinError> {
        let entry: Entry = serde_json::from_str(text).map_err(BuiltinError::Parse)?;
        let checked = entry
            .check(&ProfileRules::with_limit(DEFAULT_MAX_FILE_BYTES))
            .map_err(|reasons| BuiltinError::Invalid {
                id: entry.id.clone(),
                reason: reasons.join("; "),
            })?;
        let check = checked
            .version_check
            .clone()
            .ok_or_else(|| BuiltinError::Invalid {
                id: entry.id.clone(),
                reason: "a built-in needs a version_check".to_owned(),
            })?;
        Ok(Self {
            entry,
            checked,
            check,
        })
    }

    /// Stable id of the built-in, also its default slug.
    pub fn id(&self) -> &str {
        &self.entry.id
    }

    /// Catalog metadata.
    pub fn info(&self) -> &GameInfo {
        &self.entry.game
    }

    /// Host prerequisites, as the definition declares them.
    pub fn requires(&self) -> Option<Requirements> {
        self.checked.definition.requires
    }

    /// The license agreement a user must accept, if the game has one.
    pub fn eula(&self) -> Option<&Eula> {
        self.entry.eula.as_ref()
    }

    /// The version check the game is added with.
    pub fn version_check(&self) -> &CheckSetup {
        &self.check
    }

    /// The document.
    pub fn entry(&self) -> &Entry {
        &self.entry
    }

    /// The entry as a target a game can be linked to.
    pub fn link_target(&self) -> LinkTarget {
        LinkTarget::catalog(&self.entry, &self.checked)
    }

    /// The definition of the default profile.
    pub fn definition(&self) -> &Value {
        &self.entry.definition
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
        self.games.iter().find(|g| g.id() == id)
    }

    /// Add the built-in `id` to the catalog: the game, its default profile and its version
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
        let checked = rules.check_default(game.definition())?;
        let info = game.checked.game.clone();
        let at = timestamp(now());
        let row = GameRow {
            id: new_id(),
            name: info.name,
            slug: info.slug,
            description: info.description,
            source_kind: GameSource::Manual.as_str().to_owned(),
            steam_app_id: game.entry.steam_app_id,
            steam_server_app_id: None,
            supports_windows: game.entry.game.supports_windows,
            supports_linux: game.entry.game.supports_linux,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            cover_image_url: info.cover_image_url,
            header_image_url: info.header_image_url,
            store_url: info.store_url,
            created_at: at.clone(),
            updated_at: at.clone(),
            developers: info.developers,
            publishers: info.publishers,
            genres: info.genres,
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
