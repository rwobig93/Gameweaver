//! The game catalog compiled into the server.
//!
//! It is what a server uses that never got a copy from the network, and after an upgrade when it
//! is newer than the last copy. Nothing is added at startup: a game comes from it when an
//! authorized user asks, and the sync links games that were never edited.
//!
//! The Minecraft Java definition doubles as the reference for the manual game path.

use super::collection::{Catalog, CatalogGame, Edition};
use super::entry::Entry;
use super::steam::servers::{ServerList, ServerListError};

/// The Minecraft Java Edition definition.
const MINECRAFT_JAVA: &str = include_str!("../../catalog/builtin/minecraft-java.json");

/// Every compiled-in entry.
const DOCUMENTS: &[&str] = &[MINECRAFT_JAVA];

/// The publish the compiled-in files were taken from; 0 for files that were never published.
const SEQUENCE: u64 = 0;

/// Why the compiled-in catalog is unusable.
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
    /// The list of Steam servers is not usable.
    #[error(transparent)]
    Servers(#[from] ServerListError),
}

fn game(text: &str) -> Result<CatalogGame, BuiltinError> {
    let entry: Entry = serde_json::from_str(text).map_err(BuiltinError::Parse)?;
    let id = entry.id.clone();
    CatalogGame::new(entry).map_err(|reasons| BuiltinError::Invalid {
        id,
        reason: reasons.join("; "),
    })
}

impl Catalog {
    /// Parse and check the compiled-in catalog.
    pub fn built_in() -> Result<Self, BuiltinError> {
        let games = DOCUMENTS
            .iter()
            .map(|text| game(text))
            .collect::<Result<Vec<_>, _>>()?;
        let edition = Edition {
            sequence: SEQUENCE,
            ..Edition::default()
        };
        Ok(Self::new(
            games,
            Vec::new(),
            Some(ServerList::shipped()?),
            edition,
        ))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use gw_gamedef::Requirements;
    use serde_json::Value;

    use super::*;

    const FIXTURE: &str = include_str!("../../../gw-gamedef/tests/fixtures/minecraft-java.json");

    #[test]
    fn the_compiled_in_documents_load() {
        let catalog = Catalog::built_in().expect("loads");
        let minecraft = catalog.get("minecraft-java").expect("minecraft");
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
        let catalog = Catalog::built_in().expect("loads");
        let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
        assert_eq!(
            catalog
                .get("minecraft-java")
                .expect("minecraft")
                .definition(),
            &fixture
        );
    }

    #[test]
    fn the_version_check_stays_on_the_mojang_hosts() {
        let catalog = Catalog::built_in().expect("loads");
        let check = catalog
            .get("minecraft-java")
            .expect("minecraft")
            .version_check()
            .expect("a version check");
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
        assert!(matches!(game(&text), Err(BuiltinError::Invalid { .. })));
    }
}
