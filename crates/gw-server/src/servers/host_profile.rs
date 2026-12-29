//! What a host holds of a server's profile.
//!
//! Woven gets the resolved definition with an install or update and starts the game from the
//! copy it stored; configuration files and launch values are sent on their own. When a layer
//! changes the program, arguments, environment, launch steps, file paths, stop, readiness or
//! query, sending only the files would start the server with half of the change. So the server
//! remembers a hash of these parts of the definition it last handed over. While the current
//! profile has another one, the host keeps the whole old profile: no configuration and no
//! launch values are sent until an install or update brought the new definition.
//!
//! A profile without such parts has the empty hash and nothing here applies to it.

use std::collections::BTreeSet;

use axum::http::StatusCode;
use gw_db::repo::game_servers::{DESIRED_RUNNING, GameServerRepo, GameServerRow, HostProfile};
use gw_gamedef::{Definition, Layer, Resolved, StepDefinition};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::ServerService;
use super::service::coded;
use crate::auth::hex;
use crate::catalog::profiles::{EffectiveConfig, ProfileLayers};
use crate::error::ApiError;

/// Hash of the parts of `resolved` that layers above `game_default` changed and that reach the
/// host with the definition only; empty when there are none.
pub fn process_hash(game_default: &Definition, resolved: &Resolved) -> String {
    let base = Layer::GameDefault;
    let mut parts: Vec<Value> = Vec::new();
    for res in &resolved.resources {
        // A resource a layer defines is not a changed path of an inherited one.
        for (path, by) in [
            (&res.path_windows, res.path_windows_provenance),
            (&res.path_linux, res.path_linux_provenance),
        ] {
            if by != res.provenance {
                parts.push(json!(["path", res.key, path]));
            }
        }
    }
    for step in &resolved.launch {
        let key = &step.step.key;
        if step.provenance != base {
            let mut define = StepDefinition::of(&step.step);
            for option in &mut define.options {
                option.enabled = false;
            }
            parts.push(json!(["step", key, define]));
            continue;
        }
        if step.program_provenance != base {
            parts.push(json!([
                "program",
                key,
                step.step.executable,
                step.step.interpreter,
                step.step.interpreter_args
            ]));
        }
        if step.args_provenance != base {
            parts.push(json!(["args", key, step.step.args]));
        }
        let inherited = game_default.launch.iter().find(|s| s.key == *key);
        let names: BTreeSet<&String> = inherited
            .iter()
            .flat_map(|s| s.env.keys())
            .chain(step.step.env.keys())
            .collect();
        for name in names {
            let value = step.step.env.get(name);
            if value != inherited.and_then(|s| s.env.get(name)) {
                parts.push(json!(["env", key, name, value]));
            }
        }
    }
    let mut removed: Vec<&String> = resolved.step_removals.iter().map(|r| &r.step).collect();
    removed.sort();
    for step in removed {
        parts.push(json!(["removed", step]));
    }
    if resolved.stop_method_provenance != base {
        parts.push(json!(["stop", resolved.stop.method, resolved.stop.command]));
    }
    if resolved.readiness_checks_provenance != base {
        parts.push(json!(["readiness", resolved.readiness.checks]));
    }
    if resolved.query_provenance != base {
        parts.push(json!(["query", resolved.query]));
    }
    if parts.is_empty() {
        return String::new();
    }
    hex(&Sha256::digest(Value::Array(parts).to_string()))
}

impl ProfileLayers {
    /// [`process_hash`] of a configuration resolved from these layers.
    pub fn process_hash(&self, effective: &EffectiveConfig) -> String {
        process_hash(&self.game_default, &effective.resolved)
    }
}

/// How the profile of a server and what its host holds compare.
#[derive(Debug, Clone)]
pub struct HostState {
    /// The definition of the game.
    pub game_default: Definition,
    /// The current effective configuration.
    pub effective: EffectiveConfig,
    /// Its hash.
    pub hash: String,
    /// What the host holds.
    pub host: HostProfile,
}

impl HostState {
    /// Whether the host waits for an install or update to get the current profile.
    pub fn update_needed(&self) -> bool {
        self.hash != self.host.host_profile_hash || (self.in_transit() && !self.sent_is_current())
    }

    /// An install or update that is not finished may change what the host holds.
    fn in_transit(&self) -> bool {
        self.host.sent_profile_command_id.is_some()
            && self.host.sent_profile_hash != self.host.host_profile_hash
    }

    fn sent_is_current(&self) -> bool {
        self.host.sent_profile_hash == self.hash
    }
}

impl ServerService {
    /// The effective configuration of `row` and what its host holds of it.
    pub async fn host_state(&self, row: &GameServerRow) -> Result<HostState, ApiError> {
        let (layers, effective) = self.layered_config(row).await?;
        self.host_state_of(row, &layers, effective).await
    }

    /// [`Self::host_state`] for a configuration that is not stored yet.
    pub(super) async fn host_state_of(
        &self,
        row: &GameServerRow,
        layers: &ProfileLayers,
        effective: EffectiveConfig,
    ) -> Result<HostState, ApiError> {
        Ok(HostState {
            game_default: layers.game_default.clone(),
            hash: layers.process_hash(&effective),
            effective,
            host: self
                .repo()
                .host_profile(&row.id)
                .await
                .map_err(ApiError::internal)?,
        })
    }

    /// The configuration to send before a start, or `None` when the host keeps the whole old
    /// profile. A host that never got a configuration has no old profile to start with.
    pub(super) async fn config_for_start(
        &self,
        row: &GameServerRow,
    ) -> Result<Option<EffectiveConfig>, ApiError> {
        let state = self.host_state(row).await?;
        if !state.update_needed() {
            return Ok(Some(state.effective));
        }
        if state.in_transit() {
            return Err(coded(
                StatusCode::CONFLICT,
                "profile_update_running",
                "an install or update is bringing the server's new profile to its host; start the \
                 server when it is finished",
            ));
        }
        if !state.host.host_configured {
            return Err(coded(
                StatusCode::CONFLICT,
                "profile_update_needed",
                "the server's profile changed how it starts since the install; update the server, \
                 then start it",
            ));
        }
        tracing::info!(
            server = %row.id,
            "the profile changed how the server starts; it runs with the previous profile until \
             its next update"
        );
        Ok(None)
    }

    /// Refuse to replace the definition below a server that should be running: its host starts
    /// it again right after the update, before the new configuration arrives.
    pub(super) fn check_replaceable(
        row: &GameServerRow,
        state: &HostState,
    ) -> Result<(), ApiError> {
        if state.update_needed() && row.desired_state == DESIRED_RUNNING {
            return Err(coded(
                StatusCode::CONFLICT,
                "stop_before_update",
                "the server's profile changed how it starts; stop the server before this update",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use gw_gamedef::{ProfileOverlay, resolve};

    use super::*;

    fn default() -> Definition {
        Definition::from_json(
            &json!({
                "schema_version": 1,
                "resources": [{
                    "key": "cfg", "kind": "config_file", "content": "ini", "path_linux": "a.ini",
                    "items": [{ "category": "S", "key": "K", "value": "v" }]
                }],
                "launch": [{
                    "key": "server", "executable": "bin/server", "args": ["-a"],
                    "env": { "KEEP": "1", "DROP": "1" },
                    "options": [{ "key": "log", "args": ["-log"] }]
                }],
                "ports": { "ports": [{ "role": "game", "protocol": "udp" }] }
            })
            .to_string(),
        )
        .expect("definition")
    }

    fn hash(overlay: &Value) -> String {
        let overlay = ProfileOverlay::from_json(&overlay.to_string()).expect("overlay");
        process_hash(&default(), &resolve(&default(), None, &overlay))
    }

    #[test]
    fn patches_the_host_gets_on_its_own_do_not_count() {
        for overlay in [
            json!({ "schema_version": 1 }),
            json!({ "schema_version": 1, "resources": [{
                "key": "cfg", "items": [{ "category": "S", "key": "K", "value": "w" }]
            }] }),
            json!({ "schema_version": 1, "resources": [{
                "key": "new", "define": { "kind": "config_file", "content": "raw", "path_linux": "n" }
            }] }),
            json!({ "schema_version": 1, "launch": [{
                "step": "server", "options": { "log": true }, "extra_args": ["-x"], "primary": true
            }], "readiness": { "stall_timeout_secs": 60 } }),
            json!({ "schema_version": 2, "stop": { "graceful_timeout_secs": 9 },
                "backup": { "exclude_globs": ["logs/**"] } }),
        ] {
            assert_eq!(hash(&overlay), "", "{overlay}");
        }
    }

    #[test]
    fn every_part_of_the_definition_counts() {
        let mut seen = BTreeSet::new();
        for overlay in [
            json!({ "resources": [{ "key": "cfg", "path_linux": "b.ini" }] }),
            json!({ "launch": [{ "step": "server", "program": { "executable": "bin/x" } }] }),
            json!({ "launch": [{ "step": "server", "args": ["-b"] }] }),
            json!({ "launch": [{ "step": "server", "env": { "DROP": null } }] }),
            json!({ "launch": [{ "step": "server", "env": { "KEEP": "2" } }] }),
            json!({ "launch": [{ "step": "server", "remove": true }] }),
            json!({ "launch": [{ "step": "new", "define": { "executable": "bin/y" } }] }),
            json!({ "stop": { "method": "stdin", "command": "quit" } }),
            json!({ "readiness": { "checks": [{ "type": "port", "role": "game" }] } }),
            json!({ "query": { "protocol": "a2s", "port_role": "game" } }),
        ] {
            let mut overlay = overlay;
            overlay["schema_version"] = json!(2);
            let hash = hash(&overlay);
            assert!(!hash.is_empty(), "{overlay}");
            assert!(seen.insert(hash), "{overlay}");
        }
    }
}
