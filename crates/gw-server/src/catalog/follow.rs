//! What a game takes from its catalog entry besides the definition of its default profile.
//!
//! The systems, the Steam ids and the version check belong to the entry. Whether the check runs
//! is a local choice, and so is a download it may do on its own once somebody turned that off.
//! The descriptive fields stay editable: a field follows the entry as long as it says what the
//! last version of the entry said, and a value somebody chose here stays. For some of them Steam
//! has a say too, see [`super::details`].

use gw_db::repo::catalog::GameCatalogRow;
use gw_db::repo::game_files::VersionCheckRow;
use gw_db::repo::game_steam_details::SteamDetailsRow;
use gw_db::repo::games::GameRow;
use gw_gamedef::Difference;
use serde::{Deserialize, Serialize};

use super::checks::CheckedGame;
use super::details::{Preference, Sources, Texts};
use super::link::LinkTarget;
use super::manual::version_check::{CheckSetup, VersionCheckConfig};
use super::repo_sync::apply::released;
use super::source::GameSource;
use super::systems::Systems;

/// The descriptive fields of an entry as a game has them, kept to tell later what somebody
/// changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_field_names, reason = "the names of the entry")]
struct Description {
    name: String,
    description: String,
    cover_image_url: String,
    header_image_url: String,
    store_url: String,
    developers: String,
    publishers: String,
    genres: String,
    /// The entry had a version check.
    version_check: bool,
}

impl Description {
    fn of(game: &CheckedGame, version_check: bool) -> Self {
        Self {
            name: game.name.clone(),
            description: game.description.clone(),
            cover_image_url: game.cover_image_url.clone(),
            header_image_url: game.header_image_url.clone(),
            store_url: game.store_url.clone(),
            developers: game.developers.clone(),
            publishers: game.publishers.clone(),
            genres: game.genres.clone(),
            version_check,
        }
    }
}

/// A game with the parts that follow an entry.
#[derive(Debug, Clone)]
pub struct Followed {
    /// The game.
    pub game: GameRow,
    /// Its version check.
    pub check: Option<VersionCheckRow>,
    /// What it got from its entry so far.
    pub record: Option<GameCatalogRow>,
    /// What Steam says about it.
    pub steam: Option<SteamDetailsRow>,
}

impl Followed {
    /// The same after the game got `target`. `used` are the systems hosts of its servers run,
    /// which a game never loses. What a local value lost to goes to `lost`.
    #[must_use]
    pub fn after(
        &self,
        target: &LinkTarget,
        update: bool,
        prefer: Preference,
        used: Systems,
        at: &str,
        lost: &mut Vec<Difference>,
    ) -> Self {
        let entry = &target.checked;
        let next = Description::of(&entry.game, entry.version_check.is_some());
        let applied: Option<Description> = self
            .record
            .as_ref()
            .filter(|_| update)
            .and_then(|r| serde_json::from_str(&r.applied_info).ok());

        let mut game = self.game.clone();
        let old = applied.clone().unwrap_or_default();
        for (field, was, new) in [
            (&mut game.name, &old.name, &next.name),
            (
                &mut game.cover_image_url,
                &old.cover_image_url,
                &next.cover_image_url,
            ),
            (
                &mut game.header_image_url,
                &old.header_image_url,
                &next.header_image_url,
            ),
            (&mut game.store_url, &old.store_url, &next.store_url),
        ] {
            if field.is_empty() || (applied.is_some() && field == was) {
                field.clone_from(new);
            }
        }
        let info = &target.entry.game;
        let had = Systems::of(&game);
        game.supports_windows = info.supports_windows || used.windows;
        game.supports_linux = info.supports_linux || used.linux;
        // Those of a Steam game come from Steam and those of a release from its catalog, so nobody
        // chose them.
        let chosen = game.source_kind == GameSource::Manual.as_str();
        let released = released(&target.entry.id);
        let chosen = chosen && !released.as_ref().is_some_and(|r| r.systems == had);
        if !update && chosen && had.any() && Systems::of(&game) != had {
            lost.push(Difference {
                location: "game.systems".to_owned(),
                message: "the systems of the entry apply".to_owned(),
            });
        }
        if target.entry.steam_app_id.is_some() {
            game.steam_app_id = target.entry.steam_app_id;
        }
        let before = Sources {
            entry: self.record.as_ref().and_then(Texts::of_entry),
            steam: self.steam.clone(),
        };
        let now = before.with_entry(Texts {
            description: next.description.clone(),
            developers: next.developers.clone(),
            publishers: next.publishers.clone(),
            genres: next.genres.clone(),
        });
        before.follow(&now, &mut game, prefer);
        if game != self.game {
            at.clone_into(&mut game.updated_at);
        }

        let check = match (&entry.version_check, &self.check) {
            (Some(setup), None) => Some(setup.to_row(&game.id, None, at)),
            (Some(setup), Some(row)) => {
                let released = released.as_ref().and_then(|r| r.check.as_ref());
                let known = same_check(row, &setup.allowed_download_hosts, &setup.config)
                    || released
                        .is_some_and(|c| same_check(row, &c.allowed_download_hosts, &c.config));
                if !update && !known {
                    lost.push(Difference {
                        location: "game.version_check".to_owned(),
                        message: "the version check of the entry applies".to_owned(),
                    });
                }
                let setup = CheckSetup {
                    enabled: row.enabled,
                    auto_fetch: row.auto_fetch && setup.auto_fetch,
                    ..setup.clone()
                };
                let mut next = setup.to_row(&game.id, row.configured_by.as_deref(), at);
                next.last_checked_at.clone_from(&row.last_checked_at);
                next.last_error.clone_from(&row.last_error);
                Some(next)
            }
            // The entry took its check back, so nothing may be fetched from there any more.
            (None, Some(row)) if applied.is_some_and(|l| l.version_check) => {
                Some(VersionCheckRow {
                    enabled: false,
                    auto_fetch: false,
                    updated_at: at.to_owned(),
                    ..row.clone()
                })
            }
            (None, row) => row.clone(),
        };
        let record = GameCatalogRow {
            game_id: game.id.clone(),
            applied_digest: target.digest.clone(),
            applied_info: serde_json::to_string(&next).unwrap_or_default(),
            paths_revision: i64::from(target.entry.paths_revision),
            min_woven_version: target.min_woven.to_string(),
            applied_at: Some(at.to_owned()),
            held_details: "[]".to_owned(),
            ..GameCatalogRow::default()
        };
        Self {
            game,
            check,
            record: Some(record),
            steam: self.steam.clone(),
        }
    }
}

/// Whether `row` fetches `config` from `hosts`; whether it runs is a local choice.
pub fn same_check(row: &VersionCheckRow, hosts: &[String], config: &VersionCheckConfig) -> bool {
    CheckSetup::from_row(row)
        .is_ok_and(|own| own.config == *config && own.allowed_download_hosts == hosts)
}
