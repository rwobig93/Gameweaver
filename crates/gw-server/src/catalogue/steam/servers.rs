//! The list of dedicated servers on Steam that this release ships.
//!
//! Steam has no public list of its apps any more, so the list is part of the source tree
//! (`catalogue/steam/servers.json`) and compiled in. Maintainers refresh it with
//! `scripts/update-steam-servers.mjs`; the server never fetches it. An entry is one server app: a
//! game whose Linux and Windows servers are separate apps has two.

use std::collections::HashSet;
use std::sync::Arc;

use serde::Deserialize;

use super::client::clean_text;
use crate::catalogue::systems::Systems;

const SHIPPED: &str = include_str!("../../../catalogue/steam/servers.json");
const SCHEMA_VERSION: u32 = 2;
/// Most entries a list may hold; every entry costs the first sync two requests.
const MAX_ENTRIES: usize = 5000;
/// Longest name in a list.
const MAX_NAME: usize = 128;
/// App ids are unsigned 32-bit numbers.
const MAX_APP_ID: i64 = u32::MAX as i64;

/// A dedicated server app and the game it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnownServer {
    /// Steam app id of the dedicated server.
    pub server_app_id: i64,
    /// Name of the server app.
    pub server_name: String,
    /// Steam app id of the game; the server app itself when the game's own app is hosted.
    pub game_app_id: i64,
    /// Name of the game.
    pub game_name: String,
    /// The systems the server runs on.
    pub systems: Systems,
    /// Name of the entry when it is not the game's, because the game has several.
    #[serde(default)]
    pub name: Option<String>,
}

impl KnownServer {
    /// Name of the catalogue entry.
    pub fn title(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.game_name)
    }
}

/// Why a list was refused.
#[derive(Debug, thiserror::Error)]
#[error("the built-in list of Steam servers is unusable: {0}")]
pub struct ServerListError(String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    servers: Vec<KnownServer>,
}

/// A checked list: ascending server ids, clean names, and no name twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerList(Arc<[KnownServer]>);

impl ServerList {
    /// The list compiled into this server.
    pub fn shipped() -> Result<Self, ServerListError> {
        Self::parse(SHIPPED)
    }

    /// Read and check a list.
    pub fn parse(text: &str) -> Result<Self, ServerListError> {
        let document: Document =
            serde_json::from_str(text).map_err(|e| ServerListError(e.to_string()))?;
        if document.schema_version != SCHEMA_VERSION {
            return Err(ServerListError(format!(
                "schema version {} is unknown",
                document.schema_version
            )));
        }
        let servers = document.servers;
        if servers.is_empty() || servers.len() > MAX_ENTRIES {
            return Err(ServerListError(format!(
                "it holds {} entries",
                servers.len()
            )));
        }
        if !servers.is_sorted_by(|a, b| a.server_app_id < b.server_app_id) {
            return Err(ServerListError(
                "the server ids are not unique and ascending".to_owned(),
            ));
        }
        let server_ids: HashSet<i64> = servers.iter().map(|s| s.server_app_id).collect();
        let mut titles = HashSet::new();
        for entry in &servers {
            let valid_id = |id: i64| (1..=MAX_APP_ID).contains(&id);
            let clean = |name: &str| !name.is_empty() && clean_text(name, MAX_NAME, false) == name;
            if !valid_id(entry.server_app_id)
                || !valid_id(entry.game_app_id)
                || !clean(&entry.server_name)
                || !clean(&entry.game_name)
                || !clean(entry.title())
                || (entry.game_app_id != entry.server_app_id
                    && server_ids.contains(&entry.game_app_id))
                || !titles.insert(entry.title().to_lowercase())
            {
                return Err(ServerListError(format!(
                    "the entry of app {} is not valid",
                    entry.server_app_id
                )));
            }
        }
        Ok(Self(servers.into()))
    }

    /// The entries, ascending by server app id.
    pub fn entries(&self) -> &[KnownServer] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::super::matcher::Matcher;
    use super::*;
    use serde_json::{Value, json};

    fn entry(server: i64, game: i64) -> Value {
        json!({ "server_app_id": server, "server_name": "Foo Dedicated Server",
            "game_app_id": game, "game_name": format!("Foo {game}"), "systems": ["linux"] })
    }

    fn parse(servers: &[Value]) -> Result<ServerList, ServerListError> {
        ServerList::parse(&json!({ "schema_version": 2, "servers": servers }).to_string())
    }

    #[test]
    fn the_shipped_list_is_valid_and_holds_well_known_servers() {
        let list = ServerList::shipped().unwrap();
        let (windows, linux, both) = ((true, false), (false, true), (true, true));
        for (server, game, name, systems) in [
            (730, 730, "Counter-Strike 2", both),
            (215_350, 1250, "Killing Floor (Windows)", windows),
            (215_360, 1250, "Killing Floor (Linux)", linux),
            (223_350, 221_100, "DayZ", both),
            (233_780, 107_410, "Arma 3", both),
            (258_550, 252_490, "Rust", both),
            (896_660, 892_970, "Valheim", both),
            (2_278_520, 1_203_620, "Enshrouded", windows),
            (2_394_010, 1_623_730, "Palworld", both),
        ] {
            let entry = list
                .entries()
                .iter()
                .find(|e| e.server_app_id == server)
                .unwrap_or_else(|| panic!("{name} is missing"));
            assert_eq!((entry.game_app_id, entry.title()), (game, name));
            assert_eq!(
                (entry.systems.windows, entry.systems.linux),
                systems,
                "{name}"
            );
        }
        // Without patterns the sync leaves out nothing the list ships.
        let matcher = Matcher::default();
        assert!(list.entries().iter().all(|e| matcher.accepts(e)));
    }

    #[test]
    fn a_game_may_have_several_servers_and_host_itself() {
        let named = |server: i64, system: &str| {
            let mut entry = entry(server, 2);
            entry["systems"] = json!([system]);
            entry["name"] = json!(format!("Foo ({system})"));
            entry
        };
        let list = parse(&[entry(1, 1), named(3, "linux"), named(4, "windows")]).unwrap();
        let titles: Vec<&str> = list.entries().iter().map(KnownServer::title).collect();
        assert_eq!(titles, ["Foo 1", "Foo (linux)", "Foo (windows)"]);
    }

    #[test]
    fn a_damaged_list_is_refused() {
        assert!(parse(&[entry(1, 2), entry(3, 4)]).is_ok());
        let named = |key: &str, value: &str| {
            let mut entry = entry(1, 2);
            entry[key] = json!(value);
            entry
        };
        for (what, servers) in [
            ("empty", vec![]),
            ("repeated server", vec![entry(1, 2), entry(1, 4)]),
            ("unsorted", vec![entry(3, 4), entry(1, 2)]),
            ("repeated name", vec![entry(1, 2), entry(3, 2)]),
            (
                "no system",
                vec![{
                    let mut entry = entry(1, 2);
                    entry["systems"] = json!([]);
                    entry
                }],
            ),
            ("no entry name", vec![named("name", "")]),
            ("no positive id", vec![entry(0, 2)]),
            ("negative game", vec![entry(1, -2)]),
            ("id too large", vec![entry(1, i64::from(u32::MAX) + 1)]),
            ("a server as game", vec![entry(1, 3), entry(3, 4)]),
            ("empty name", vec![named("game_name", "")]),
            (
                "control character",
                vec![named("server_name", "Foo\u{7} Dedicated Server")],
            ),
            ("spaces around", vec![named("game_name", " Foo")]),
            (
                "long name",
                vec![named("game_name", &"x".repeat(MAX_NAME + 1))],
            ),
            ("unknown field", vec![named("url", "https://example.test")]),
        ] {
            assert!(parse(&servers).is_err(), "{what}");
        }
        let many: Vec<Value> = (0..=5000).map(|i| entry(i * 2 + 1, i * 2 + 2)).collect();
        assert!(parse(&many).is_err());
        assert!(ServerList::parse("{}").is_err());
        assert!(ServerList::parse("not json").is_err());
        assert!(ServerList::parse(r#"{"schema_version":1,"servers":[]}"#).is_err());
    }
}
