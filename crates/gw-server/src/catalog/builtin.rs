//! The game catalog compiled into the server: a copy of a published one, in
//! `crates/gw-server/catalog/`, which `scripts/update-catalog.mjs` replaces after it checked the
//! signature. A test checks it again.
//!
//! It is what a server uses that never got a copy from the network, and after an upgrade when it
//! is newer than the last copy. Nothing is added at startup: a game comes from it when an
//! authorized user asks, and the sync links games that were never edited.
//!
//! The Minecraft Java definition doubles as the reference for the manual game path.

use semver::Version;

use super::collection::{Catalog, CatalogGame, Edition};
use super::entry::Entry;
use super::repository::Index;
use super::steam::servers::{ServerList, ServerListError};

/// The index of the publish the files were taken from. Its sequence decides whether a server uses
/// them or its last copy.
const INDEX: &str = include_str!("../../catalog/index.json");

/// Every compiled-in entry, by slug.
const GAMES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/builtin_games.rs"));

/// Why the compiled-in catalog is unusable.
#[derive(Debug, thiserror::Error)]
pub enum BuiltinError {
    /// The index is not usable.
    #[error("built-in index: {0}")]
    Index(String),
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
        let index: Index =
            serde_json::from_str(INDEX).map_err(|e| BuiltinError::Index(e.to_string()))?;
        let games = index
            .games
            .iter()
            .map(|listed| {
                let (_, text) = GAMES
                    .iter()
                    .find(|(slug, _)| *slug == listed.slug)
                    .ok_or_else(|| BuiltinError::Index(format!("`{}` is missing", listed.slug)))?;
                let woven = Version::parse(&listed.min_woven_version)
                    .map_err(|e| BuiltinError::Index(format!("`{}`: {e}", listed.slug)))?;
                Ok(game(text)?.needing_woven(woven))
            })
            .collect::<Result<Vec<_>, BuiltinError>>()?;
        let edition = Edition {
            sequence: index.sequence,
            created_at: index.created_at.parse().ok(),
            commit: index.commit,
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
    use std::path::{Path, PathBuf};

    use gw_gamedef::Requirements;
    use serde_json::Value;
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::catalog::repo_sync::keys::CatalogKeys;
    use crate::catalog::repository::SIGNATURE_FILE;

    const SIGNATURE: &str = include_str!("../../catalog/index.json.minisig2");
    const COMMIT: &str = include_str!("../../catalog/COMMIT");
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

    fn text(slug: &str) -> &'static str {
        GAMES
            .iter()
            .find(|(s, _)| *s == slug)
            .map(|(_, text)| *text)
            .expect("compiled in")
    }

    fn files_below(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("reads") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                files_below(&path, found);
            } else {
                found.push(path);
            }
        }
    }

    #[test]
    fn the_files_are_those_of_a_publish_the_catalog_keys_signed() {
        CatalogKeys::embedded()
            .expect("the keys parse")
            .verify(INDEX.as_bytes(), SIGNATURE)
            .expect("a catalog key signed the index");
        let index: Index = serde_json::from_str(INDEX).expect("an index");
        assert!(index.sequence > 0);
        let commit = COMMIT.trim_end();
        assert!(commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()));

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("catalog");
        let mut present = Vec::new();
        files_below(&root, &mut present);
        let mut unlisted = Vec::new();
        for file in present {
            let name = file.strip_prefix(&root).expect("below the root");
            let name = name.to_string_lossy().replace('\\', "/");
            let sum = crate::auth::hex(&Sha256::digest(std::fs::read(&file).expect("reads")));
            match index.files.iter().find(|f| f.path == name) {
                Some(listed) => assert_eq!(listed.sha256, sum, "{name}"),
                None => unlisted.push(name),
            }
        }
        unlisted.sort();
        assert_eq!(unlisted, ["COMMIT", "index.json", SIGNATURE_FILE]);

        // Nothing the server uses was left behind.
        let slugs: Vec<&str> = index.games.iter().map(|g| g.slug.as_str()).collect();
        let compiled: Vec<&str> = GAMES.iter().map(|(slug, _)| *slug).collect();
        assert_eq!(compiled, slugs);
        let catalog = Catalog::built_in().expect("loads");
        assert!(catalog.skipped().is_empty(), "{:?}", catalog.skipped());
        assert_eq!(catalog.edition().sequence, index.sequence);
        assert_eq!(
            catalog
                .list()
                .iter()
                .map(CatalogGame::id)
                .collect::<Vec<_>>(),
            slugs
        );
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
        let mut document: Value =
            serde_json::from_str(text("minecraft-java")).expect("the entry parses");
        *document
            .pointer_mut("/definition/requires/java_min_major")
            .expect("a needed version") = 0.into();
        assert!(matches!(
            game(&document.to_string()),
            Err(BuiltinError::Invalid { .. })
        ));
    }
}
