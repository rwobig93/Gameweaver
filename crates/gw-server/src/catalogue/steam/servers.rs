//! The list of Steam games with a dedicated server that this release ships.
//!
//! Steam has no public list of its apps any more, so the list is part of the source tree
//! (`catalogue/steam/servers.json`) and compiled in. Maintainers refresh it with
//! `scripts/update-steam-servers.mjs`; the server never fetches it.

use std::collections::HashSet;
use std::sync::Arc;

use serde::Deserialize;

use super::client::clean_text;

const SHIPPED: &str = include_str!("../../../catalogue/steam/servers.json");
const SCHEMA_VERSION: u32 = 1;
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
    /// Steam app id of the game.
    pub game_app_id: i64,
    /// Name of the game.
    pub game_name: String,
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

/// A checked list: ascending server ids, one server per game, clean names.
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
        let mut games = HashSet::new();
        for entry in &servers {
            let valid_id = |id: i64| (1..=MAX_APP_ID).contains(&id);
            let clean = |name: &str| !name.is_empty() && clean_text(name, MAX_NAME, false) == name;
            if !valid_id(entry.server_app_id)
                || !valid_id(entry.game_app_id)
                || !clean(&entry.server_name)
                || !clean(&entry.game_name)
                || server_ids.contains(&entry.game_app_id)
                || !games.insert(entry.game_app_id)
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
    use super::super::matcher::{MatchRules, Matcher};
    use super::*;
    use serde_json::{Value, json};

    fn entry(server: i64, game: i64) -> Value {
        json!({ "server_app_id": server, "server_name": "Foo Dedicated Server",
            "game_app_id": game, "game_name": "Foo" })
    }

    fn parse(servers: &[Value]) -> Result<ServerList, ServerListError> {
        ServerList::parse(&json!({ "schema_version": 1, "servers": servers }).to_string())
    }

    #[test]
    fn the_shipped_list_is_valid_and_holds_well_known_servers() {
        let list = ServerList::shipped().unwrap();
        for (server, game, name) in [
            (258_550, 252_490, "Rust"),
            (896_660, 892_970, "Valheim"),
            (2_278_520, 1_203_620, "Enshrouded"),
            (2_394_010, 1_623_730, "Palworld"),
        ] {
            let entry = list
                .entries()
                .iter()
                .find(|e| e.server_app_id == server)
                .unwrap_or_else(|| panic!("{name} is missing"));
            assert_eq!((entry.game_app_id, entry.game_name.as_str()), (game, name));
        }
        // With the default patterns the sync turns down nothing the list ships.
        let matcher = Matcher::new(MatchRules::default());
        for entry in list.entries() {
            assert!(matcher.accepts(entry), "{entry:?}");
        }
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
            ("repeated game", vec![entry(1, 2), entry(3, 2)]),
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
        assert!(ServerList::parse(r#"{"schema_version":2,"servers":[]}"#).is_err());
    }
}
