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
//!
//! Some patches reach the host with the definition only and still do not count: options, extra
//! arguments and the primary step, a new resource and the stall timeout. They wait for the next
//! install or update as well, but no configuration file goes with them, so the files are not
//! held back and a server that has such a patch does not ask for an update.
//!
//! An install or update that did not succeed leaves it open which definition the host has. The
//! server cannot be started then until another one succeeds. The paths of the definitions are
//! kept next to the hash, because a backup has to find the files where the host has them.

use std::collections::BTreeSet;

use axum::http::StatusCode;
use gw_db::repo::commands::{self as states, CommandRepo};
use gw_db::repo::game_servers::{
    DESIRED_RUNNING, Delivery, GameServerRepo, GameServerRow, HOST_PROFILE_UNKNOWN, HeldPath,
    HostProfile, SentProfile,
};
use gw_gamedef::backup::BackupSpec;
use gw_gamedef::{Definition, Layer, Os, Resolved, StepDefinition};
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

/// The paths of `definition` on `os`.
pub fn paths_on(definition: &Definition, os: Os) -> Vec<HeldPath> {
    let included = BackupSpec::resources(definition.backup.as_ref(), definition);
    definition
        .resources
        .iter()
        .filter_map(|resource| {
            Some(HeldPath {
                key: resource.key.clone(),
                path: resource.path_for(os)?.to_owned(),
                backup: included.iter().any(|r| r.key == resource.key),
            })
        })
        .collect()
}

/// The paths of a host whose definition is older than the record of them: no overlay could
/// change a path then, so they are the ones of the game default.
pub fn paths_before_records(
    game_default: &Definition,
    resolved: &Resolved,
    os: Os,
) -> Vec<HeldPath> {
    let mut definition = resolved.to_definition();
    for resource in &mut definition.resources {
        if let Some(inherited) = game_default.resource(&resource.key) {
            resource.path_windows.clone_from(&inherited.path_windows);
            resource.path_linux.clone_from(&inherited.path_linux);
        }
    }
    paths_on(&definition, os)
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

    /// Every path the host may use for the files of the server on `os`.
    pub fn held(&self, os: Os) -> Vec<HeldPath> {
        self.host.held().unwrap_or_else(|| self.assumed(os))
    }

    fn assumed(&self, os: Os) -> Vec<HeldPath> {
        paths_before_records(&self.game_default, &self.effective.resolved, os)
    }

    /// The record of handing the current definition to the host of `row`, which runs `os`.
    pub(super) fn to_send(&self, row: &GameServerRow, os: Os) -> SentProfile {
        SentProfile {
            hash: self.hash.clone(),
            paths: paths_on(&self.effective.resolved.to_definition(), os),
            assumed: if ServerService::has_files(row) {
                self.assumed(os)
            } else {
                Vec::new()
            },
        }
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

    /// Record what the host holds once `command`, which carries a definition, has ended. Answers
    /// whether it is still open.
    pub(super) async fn settle_profile(&self, command: &str) -> Result<bool, ApiError> {
        let row = self
            .commands()
            .repo()
            .get(command)
            .await
            .map_err(ApiError::internal)?;
        let delivery = match &row {
            Some(row) if states::OPEN.contains(&row.state.as_str()) => return Ok(true),
            Some(row) if row.state == states::SUCCEEDED => Delivery::Succeeded,
            Some(row) if row.started_at.is_none() => Delivery::Unsent,
            Some(row) if row.state == states::EXPIRED => Delivery::Expired,
            _ => Delivery::Failed,
        };
        self.repo()
            .profile_settled(command, delivery)
            .await
            .map_err(ApiError::internal)?;
        Ok(false)
    }

    /// The configuration to send before a start, or `None` when the host keeps the whole old
    /// profile. A start is refused when it is not known which definition the host has, and when
    /// the host never got a configuration and so has no old profile to start with.
    pub(super) async fn config_for_start(
        &self,
        row: &GameServerRow,
    ) -> Result<Option<EffectiveConfig>, ApiError> {
        let mut state = self.host_state(row).await?;
        if !state.update_needed() {
            return Ok(Some(state.effective));
        }
        // The results may be stored and not looked at yet.
        if state.in_transit()
            && let Some(command) = &state.host.sent_profile_command_id
        {
            if self.settle_profile(command).await? {
                return Err(coded(
                    StatusCode::CONFLICT,
                    "profile_update_running",
                    "an install or update is bringing the server's new profile to its host; start \
                     the server when it is finished",
                ));
            }
            state = self.host_state(row).await?;
            if !state.update_needed() {
                return Ok(Some(state.effective));
            }
        }
        if state.host.host_profile_hash == HOST_PROFILE_UNKNOWN {
            return Err(coded(
                StatusCode::CONFLICT,
                "profile_update_needed",
                "the last install or update did not succeed, so the host may have the old or the \
                 new way to start the server; run the update again, then start the server",
            ));
        }
        if !state.host.host_configured {
            self.repo()
                .note_configured(None)
                .await
                .map_err(ApiError::internal)?;
            state = self.host_state(row).await?;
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
    /// it again right after the update, before the new configuration arrives. Without files there
    /// is nothing to start again.
    pub(super) fn check_replaceable(
        row: &GameServerRow,
        state: &HostState,
    ) -> Result<(), ApiError> {
        if Self::has_files(row) && state.update_needed() && row.desired_state == DESIRED_RUNNING {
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
    fn patches_the_server_sends_on_their_own_do_not_count() {
        for overlay in [
            json!({ "schema_version": 1 }),
            // With `config_apply`.
            json!({ "schema_version": 1, "resources": [{
                "key": "cfg", "items": [{ "category": "S", "key": "K", "value": "w" }]
            }] }),
            json!({ "schema_version": 1, "resources": [{
                "key": "new", "define": { "kind": "config_file", "content": "raw", "path_linux": "n" }
            }] }),
            // With each stop and each backup.
            json!({ "schema_version": 2, "stop": { "graceful_timeout_secs": 9 },
                "backup": { "exclude_globs": ["logs/**"] } }),
        ] {
            assert_eq!(hash(&overlay), "", "{overlay}");
        }
    }

    /// The host gets these with the next install or update and starts without them until then,
    /// but no configuration file belongs to them.
    #[test]
    fn patches_that_no_file_goes_with_wait_without_holding_the_files_back() {
        for patch in [
            json!({ "launch": [{ "step": "server", "options": { "log": true } }] }),
            json!({ "launch": [{ "step": "server", "extra_args": ["-x"] }] }),
            json!({ "launch": [{ "step": "server", "primary": true }] }),
            json!({ "readiness": { "stall_timeout_secs": 60 } }),
        ] {
            let mut overlay = patch;
            overlay["schema_version"] = json!(1);
            assert_eq!(hash(&overlay), "", "{overlay}");
        }
    }

    #[test]
    fn a_host_without_a_record_has_the_paths_of_the_game() {
        let overlay = ProfileOverlay::from_json(
            &json!({ "schema_version": 2, "resources": [
                { "key": "cfg", "path_linux": "b.ini" },
                { "key": "new", "define": {
                    "kind": "log_file", "content": "ignore", "path_linux": "n.log"
                } }
            ] })
            .to_string(),
        )
        .expect("overlay");
        let resolved = resolve(&default(), None, &overlay);
        let shown = |paths: Vec<HeldPath>| {
            paths
                .into_iter()
                .map(|p| format!("{} {} {}", p.key, p.path, p.backup))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown(paths_on(&resolved.to_definition(), Os::Linux)),
            ["cfg b.ini true", "new n.log false"]
        );
        assert_eq!(
            shown(paths_before_records(&default(), &resolved, Os::Linux)),
            ["cfg a.ini true", "new n.log false"]
        );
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
