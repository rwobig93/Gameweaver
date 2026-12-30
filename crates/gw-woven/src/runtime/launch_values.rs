//! Launch values kept on the host: ports, server name, passwords, limits and the license flag
//! the server pushed with `launch_values_set`.
//!
//! One sealed record per server lives in `local_secrets` of `woven.db` under `launch/<server
//! id>`, so every value, not only the passwords, is encrypted at rest and a start by the
//! reconciler after a crash or a reboot needs no connection to the server.
//! [`StoredLaunchValues`] is the [`LaunchValueSource`] the native runtime starts servers with;
//! other features read a stored value through [`LaunchValueStore`] (see
//! [`StoredValues::rcon`] for the RCON endpoint).

use std::collections::BTreeMap;
use std::fmt;

use futures_util::future::BoxFuture;
use gw_gamedef::{Definition, PlaceholderValues, PortRole};
use gw_protocol::launch::{LAUNCH_VALUE_NAMES, LaunchValue, launch_values_hash};
use zeroize::{Zeroize, Zeroizing};

use super::launch::{LaunchValueSource, LaunchValues};
use crate::state::{SecretsRepo, ServerRecord, StateError, StateStore};

/// Prefix of the `local_secrets` name that holds a server's launch values.
pub const SECRET_PREFIX: &str = "launch/";

/// The `local_secrets` name of `server_id`'s launch values.
pub fn secret_name(server_id: &str) -> String {
    format!("{SECRET_PREFIX}{server_id}")
}

/// The launch values of one server. `Debug` shows names only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StoredValues {
    values: BTreeMap<String, String>,
}

impl Drop for StoredValues {
    fn drop(&mut self) {
        for value in self.values.values_mut() {
            value.zeroize();
        }
    }
}

impl fmt::Debug for StoredValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredValues")
            .field("names", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl StoredValues {
    /// The values of a `launch_values_set` command.
    pub fn from_wire(values: &[LaunchValue]) -> Self {
        Self {
            values: values
                .iter()
                .map(|v| (v.name.clone(), v.value.expose().clone()))
                .collect(),
        }
    }

    /// The value stored under `name` (one of [`LAUNCH_VALUE_NAMES`]).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// The port stored for `role`.
    pub fn port(&self, role: PortRole) -> Option<u16> {
        self.get(role.placeholder().name())
            .and_then(|text| text.parse().ok())
    }

    /// The RCON port and password, when both are stored: how other features reach a server's
    /// RCON endpoint.
    pub fn rcon(&self) -> Option<(u16, &str)> {
        Some((self.port(PortRole::Rcon)?, self.get("rcon_password")?))
    }

    /// The placeholder values and ports of a start in `install_dir`. A stored value that does
    /// not parse fails naming the value, never showing it.
    pub fn launch_values(&self, install_dir: &str) -> Result<LaunchValues, String> {
        // The server sends no token while none is set.
        let mut placeholders = PlaceholderValues::new().with_game_token("");
        let mut ports = BTreeMap::new();
        for (name, value) in &self.values {
            let bad = |what: &str| format!("the stored launch value `{name}` is not {what}");
            placeholders = match name.as_str() {
                "server_name" => placeholders.with_server_name(value),
                "password" => placeholders.with_password(value),
                "admin_password" => placeholders.with_admin_password(value),
                "rcon_password" => placeholders.with_rcon_password(value),
                "game_token" => placeholders.with_game_token(value),
                "memory_min" => placeholders.with_memory_min(value),
                "memory_max" => placeholders.with_memory_max(value),
                "max_players" => {
                    placeholders.with_max_players(value.parse().map_err(|_| bad("a number"))?)
                }
                "eula_accepted" => placeholders
                    .with_eula_accepted(value.parse().map_err(|_| bad("true or false"))?),
                "game_port" | "peer_port" | "query_port" | "rcon_port" => {
                    let role = match name.as_str() {
                        "game_port" => PortRole::Game,
                        "peer_port" => PortRole::Peer,
                        "query_port" => PortRole::Query,
                        _ => PortRole::Rcon,
                    };
                    let port: u16 = value.parse().map_err(|_| bad("a port number"))?;
                    ports.insert(role, port);
                    placeholders.with_port(role, port)
                }
                _ => placeholders,
            };
        }
        Ok(LaunchValues {
            placeholders: placeholders.with_install_dir(install_dir),
            ports,
            pushed: true,
        })
    }

    /// The hash of the set the server compares with its own (see
    /// [`gw_protocol::launch::launch_values_hash`]); it is derived from secrets and is only
    /// reported to the server.
    pub fn hash(&self) -> String {
        launch_values_hash(self.values.iter().map(|(n, v)| (n.as_str(), v.as_str())))
    }

    fn to_json(&self) -> Result<Zeroizing<Vec<u8>>, StateError> {
        serde_json::to_vec(&self.values)
            .map(Zeroizing::new)
            .map_err(|e| StateError::invalid("launch values", e.to_string()))
    }

    fn from_json(bytes: &[u8]) -> Result<Self, StateError> {
        let values: BTreeMap<String, String> = serde_json::from_slice(bytes)
            .map_err(|e| StateError::invalid("launch values", e.to_string()))?;
        if let Some(unknown) = values
            .keys()
            .find(|name| !LAUNCH_VALUE_NAMES.contains(&name.as_str()))
        {
            return Err(StateError::invalid(
                "launch values",
                format!("unknown value `{unknown}`"),
            ));
        }
        Ok(Self { values })
    }
}

/// Reads and writes the sealed launch values.
#[derive(Debug, Clone)]
pub struct LaunchValueStore {
    secrets: SecretsRepo,
}

impl LaunchValueStore {
    /// The store over Woven's local secrets.
    pub fn new(state: &StateStore) -> Self {
        Self {
            secrets: state.local_secrets.clone(),
        }
    }

    /// The values of `server_id`, or `None` when none were pushed.
    pub async fn get(&self, server_id: &str) -> Result<Option<StoredValues>, StateError> {
        let Some(bytes) = self.secrets.get(&secret_name(server_id)).await? else {
            return Ok(None);
        };
        StoredValues::from_json(&bytes).map(Some)
    }

    /// Replaces the values of `server_id`.
    pub async fn put(&self, server_id: &str, values: &StoredValues) -> Result<(), StateError> {
        let json = values.to_json()?;
        self.secrets.put(&secret_name(server_id), &json).await
    }

    /// Forgets the values of `server_id`.
    pub async fn remove(&self, server_id: &str) -> Result<(), StateError> {
        self.secrets.delete(&secret_name(server_id)).await
    }
}

/// The value source of the native runtime: the stored launch values, with the install
/// directory from the server record. A server whose values were never pushed gets the install
/// directory only, so a template needing another value fails the start naming it.
#[derive(Debug, Clone)]
pub struct StoredLaunchValues {
    store: LaunchValueStore,
}

impl StoredLaunchValues {
    /// The source over Woven's state.
    pub fn new(state: &StateStore) -> Self {
        Self {
            store: LaunchValueStore::new(state),
        }
    }
}

impl LaunchValueSource for StoredLaunchValues {
    fn values<'a>(
        &'a self,
        server: &'a ServerRecord,
        _definition: &'a Definition,
    ) -> BoxFuture<'a, Result<LaunchValues, String>> {
        Box::pin(async move {
            match self.store.get(&server.server_id).await {
                Ok(Some(stored)) => stored.launch_values(&server.install_dir),
                Ok(None) => Ok(LaunchValues::for_install_dir(&server.install_dir)),
                Err(error) => Err(format!("the stored launch values cannot be read: {error}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn wire() -> Vec<LaunchValue> {
        vec![
            LaunchValue::new("server_name", "Home"),
            LaunchValue::new("game_port", "27015"),
            LaunchValue::new("rcon_port", "27020"),
            LaunchValue::new("rcon_password", "pw-rcon"),
            LaunchValue::new("max_players", "16"),
            LaunchValue::new("eula_accepted", "true"),
        ]
    }

    #[test]
    fn values_become_placeholders_and_ports() {
        let stored = StoredValues::from_wire(&wire());
        let values = stored.launch_values("/srv/one").unwrap();
        assert_eq!(values.ports.get(&PortRole::Game), Some(&27015));
        assert_eq!(values.ports.get(&PortRole::Rcon), Some(&27020));
        assert_eq!(
            values.placeholders.get(gw_gamedef::Placeholder::ServerName),
            Some("Home")
        );
        assert_eq!(
            values.placeholders.get(gw_gamedef::Placeholder::InstallDir),
            Some("/srv/one")
        );
        // Without a token the server sends none, and a template that takes one gets empty text.
        assert_eq!(
            values.placeholders.get(gw_gamedef::Placeholder::GameToken),
            Some("")
        );
        let mut with_token = wire();
        with_token.push(LaunchValue::new("game_token", "tk"));
        let values = StoredValues::from_wire(&with_token)
            .launch_values("/srv/one")
            .unwrap();
        assert_eq!(
            values.placeholders.get(gw_gamedef::Placeholder::GameToken),
            Some("tk")
        );
        assert_eq!(stored.rcon(), Some((27020, "pw-rcon")));
        assert!(!format!("{stored:?}").contains("pw-rcon"));
    }

    #[test]
    fn a_stored_value_that_does_not_parse_is_named_without_its_text() {
        let stored = StoredValues::from_wire(&[LaunchValue::new("game_port", "70000x")]);
        let error = stored.launch_values("/srv/one").unwrap_err();
        assert!(error.contains("game_port"), "{error}");
        assert!(!error.contains("70000x"), "{error}");
    }

    #[test]
    fn the_hash_is_the_one_the_server_computes_and_follows_the_set() {
        let stored = StoredValues::from_wire(&wire());
        let expected = launch_values_hash(
            wire()
                .iter()
                .map(|v| (v.name.as_str(), v.value.expose().as_str())),
        );
        assert_eq!(stored.hash(), expected);
        let mut other = wire();
        other.pop();
        assert_ne!(StoredValues::from_wire(&other).hash(), expected);
        assert!(!format!("{stored:?}").contains(&expected));
    }

    #[test]
    fn a_pushed_set_is_told_from_an_install_directory_only() {
        assert!(
            StoredValues::from_wire(&[])
                .launch_values("/srv/one")
                .unwrap()
                .pushed
        );
        assert!(!LaunchValues::for_install_dir("/srv/one").pushed);
    }

    #[test]
    fn rcon_needs_both_port_and_password() {
        let stored = StoredValues::from_wire(&[LaunchValue::new("rcon_port", "27020")]);
        assert_eq!(stored.rcon(), None);
    }
}
