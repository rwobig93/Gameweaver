//! The games the catalog offers: checked entries, the ones this server cannot use with the
//! reason, and the list of Steam servers. The catalog compiled into the server and every
//! downloaded copy have this form.

use std::collections::{BTreeMap, BTreeSet};

use gw_gamedef::Requirements;
use jiff::Timestamp;
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::entry::{CheckedEntry, Entry, Eula, GameInfo};
use super::link::LinkTarget;
use super::manual::version_check::CheckSetup;
use super::profiles::{DEFAULT_MAX_FILE_BYTES, ProfileRules};
use super::steam::servers::ServerList;
use crate::auth::hex;

/// Whether `own` is at least `wanted`. A pre-release counts as its release, and a build without
/// a version (0.0.0) as the newest.
pub fn satisfies(own: &Version, wanted: &Version) -> bool {
    let plain = |v: &Version| (v.major, v.minor, v.patch);
    plain(own) == (0, 0, 0) || plain(own) >= plain(wanted)
}

/// One game of the catalog, checked when it was read.
#[derive(Debug, Clone)]
pub struct CatalogGame {
    entry: Entry,
    checked: CheckedEntry,
    min_woven: Version,
    digest: String,
}

impl CatalogGame {
    /// Check `entry`; every problem is reported.
    pub fn new(entry: Entry) -> Result<Self, Vec<String>> {
        let checked = entry.check(&ProfileRules::with_limit(DEFAULT_MAX_FILE_BYTES))?;
        let (_, min_woven) = entry.minimum_versions();
        let digest = Self::digest_of(&entry).map_err(|e| vec![e.to_string()])?;
        Ok(Self {
            entry,
            checked,
            min_woven,
            digest,
        })
    }

    /// The same game with a higher need for Woven, as the index of a copy says.
    #[must_use]
    pub fn needing_woven(mut self, version: Version) -> Self {
        self.min_woven = self.min_woven.max(version);
        self
    }

    /// Where an entry was tried says nothing about the game, so it does not count.
    fn digest_of(entry: &Entry) -> Result<String, serde_json::Error> {
        let content = Entry {
            tested: Vec::new(),
            ..entry.clone()
        };
        Ok(hex(&Sha256::digest(serde_json::to_vec(&content)?)))
    }

    /// Stable id of the entry, also the slug a game added from it gets.
    pub fn id(&self) -> &str {
        &self.entry.id
    }

    /// Descriptive fields.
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

    /// The version check of a manual game.
    pub fn version_check(&self) -> Option<&CheckSetup> {
        self.checked.version_check.as_ref()
    }

    /// Whether somebody ran the entry.
    pub fn tested(&self) -> bool {
        !self.entry.tested.is_empty()
    }

    /// The document.
    pub fn entry(&self) -> &Entry {
        &self.entry
    }

    /// Its checked parts.
    pub fn checked(&self) -> &CheckedEntry {
        &self.checked
    }

    /// Lowest Woven version that can run the definition.
    pub fn min_woven(&self) -> &Version {
        &self.min_woven
    }

    /// SHA-256 of everything a game gets from the entry.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The definition of the default profile.
    pub fn definition(&self) -> &Value {
        &self.entry.definition
    }

    /// The entry as a target a game can be linked to.
    pub fn link_target(&self) -> LinkTarget {
        LinkTarget::catalog(self)
    }
}

/// An entry this server does not use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// Slug of the entry, or the file when there is none.
    pub entry: String,
    /// Why.
    pub reason: String,
}

/// Which publish a catalog is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edition {
    /// Place of the signing key among the accepted ones; a later one outranks an earlier.
    pub rank: usize,
    /// Number of the publish; 0 when it has none.
    pub sequence: u64,
    /// When it was made.
    pub created_at: Option<Timestamp>,
    /// Commit of its files; empty when unknown.
    pub commit: String,
    /// Id of the signing key; empty for an unsigned copy and the one compiled in.
    pub key_id: String,
    /// SHA-256 that names the content; empty for the copy compiled in.
    pub digest: String,
}

impl Edition {
    /// Whether this publish came after `other`, of the same source.
    pub fn newer_than(&self, other: &Self) -> bool {
        (self.rank, self.sequence) > (other.rank, other.sequence)
    }
}

/// A catalog.
#[derive(Debug, Clone)]
pub struct Catalog {
    games: Vec<CatalogGame>,
    skipped: Vec<Skipped>,
    servers: Option<ServerList>,
    edition: Edition,
}

impl Catalog {
    /// Put `games` together. Of two entries for one Steam server app the second is left out.
    pub fn new(
        games: Vec<CatalogGame>,
        mut skipped: Vec<Skipped>,
        servers: Option<ServerList>,
        edition: Edition,
    ) -> Self {
        let mut by_id = BTreeMap::new();
        let mut apps = BTreeSet::new();
        for game in games {
            let app = game.entry.steam_server_app_id;
            if by_id.contains_key(game.id()) || app.is_some_and(|id| !apps.insert(id)) {
                skipped.push(Skipped {
                    entry: game.id().to_owned(),
                    reason: "another entry is for the same game".to_owned(),
                });
            } else {
                by_id.insert(game.id().to_owned(), game);
            }
        }
        Self {
            games: by_id.into_values().collect(),
            skipped,
            servers,
            edition,
        }
    }

    /// The games, by id.
    pub fn list(&self) -> &[CatalogGame] {
        &self.games
    }

    /// One game by id.
    pub fn get(&self, id: &str) -> Option<&CatalogGame> {
        self.games.iter().find(|g| g.id() == id)
    }

    /// The game with the Steam server app `app`.
    pub fn by_server_app(&self, app: i64) -> Option<&CatalogGame> {
        self.games
            .iter()
            .find(|g| g.entry.steam_server_app_id == Some(app))
    }

    /// Entries this server does not use.
    pub fn skipped(&self) -> &[Skipped] {
        &self.skipped
    }

    /// Its list of Steam servers, when it has a usable one.
    pub fn servers(&self) -> Option<&ServerList> {
        self.servers.as_ref()
    }

    /// Which publish it is.
    pub fn edition(&self) -> &Edition {
        &self.edition
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pre_release_and_a_build_without_version_satisfy() {
        let v = |text: &str| Version::parse(text).unwrap();
        assert!(satisfies(&v("0.3.0"), &v("0.3.0")));
        assert!(satisfies(&v("0.3.0-rc.1"), &v("0.3.0")));
        assert!(satisfies(&v("0.0.0"), &v("9.0.0")));
        assert!(!satisfies(&v("0.2.9"), &v("0.3.0")));
    }

    #[test]
    fn a_later_key_outranks_every_number_of_an_earlier_one() {
        let edition = |rank, sequence| Edition {
            rank,
            sequence,
            ..Edition::default()
        };
        assert!(edition(0, 2).newer_than(&edition(0, 1)));
        assert!(!edition(0, 1).newer_than(&edition(0, 1)));
        assert!(edition(1, 1).newer_than(&edition(0, 900)));
        assert!(!edition(0, 900).newer_than(&edition(1, 1)));
    }
}
