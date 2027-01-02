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
//! A Woven that announces [`capability::START_PROFILE`] gets the definition, the files and the
//! values together with every start instead, and applies all of them or none. There the current
//! profile waits for the next start only, and it does not matter what the host holds.
//!
//! A profile that needs a newer Woven than the host has does not reach that host at all, not even
//! when only configuration files changed: the host keeps its whole old profile until it was
//! updated. Without an old one the start is refused.
//!
//! The hash of the patches says nothing about a change of the game default, which a catalog
//! update makes. So the server also remembers a hash of how the whole definition starts, stops
//! and checks the game ([`definition_hash`]). Once that is known, it and the paths decide.
//!
//! A definition that takes the files of a manual game from another folder of the archive fits the
//! files on the host only after an update, on every Woven. Until then the host keeps its whole old
//! profile. Woven keeps files and definition together, so a failed update leaves both old ones.
//!
//! An install or update that did not succeed leaves it open which definition the host has. An
//! older Woven cannot start the server then until another one succeeds. The paths of the definitions are
//! kept next to the hash, because a backup has to find the files where the host has them.

use std::collections::BTreeSet;

use axum::http::StatusCode;
use gw_db::DbError;
use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use gw_db::repo::commands::{self as states, CommandRepo, CommandRow};
use gw_db::repo::game_servers::{
    DESIRED_RUNNING, Delivery, GameServerRepo, GameServerRow, HOST_PROFILE_UNKNOWN, HeldPath,
    HostProfile, SentProfile,
};
use gw_db::repo::hosts::{HostRow, HostTelemetryRepo, SqlHostRepo};
use gw_gamedef::backup::BackupSpec;
use gw_gamedef::{Definition, Layer, Os, Resolved, StepDefinition, StopSignal, StopSpec};
use gw_protocol::command::StartProfile;
use gw_protocol::envelope::capability;
use gw_protocol::event::ResultData;
use gw_protocol::limits::{MAX_FRAME_BYTES, Validate};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::ServerService;
use super::config::host_os;
use super::install_plan;
use super::service::coded;
use crate::auth::hex;
use crate::catalog::collection::satisfies;
use crate::catalog::entry::{TAR_XZ_WOVEN_VERSION, woven_for};
use crate::catalog::manual::files::FileFormat;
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
            // Only when there is one, so the hash of every other program stays what it was.
            if let Some(dir) = &step.step.working_dir {
                parts.push(json!(["working_dir", key, dir]));
            }
        }
        if step.args_provenance != base {
            parts.push(json!(["args", key, step.step.args]));
        }
        if step.stop_provenance != base
            && let Some(stop) = &step.step.stop
        {
            parts.push(json!(["step_stop", key, stop]));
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
    for (name, variable) in &resolved.variables {
        if variable.provenance != base {
            parts.push(json!(["variable", name, variable.value]));
        }
    }
    if resolved.stop_method_provenance != base {
        parts.push(json!(["stop", resolved.stop.method, resolved.stop.command]));
        parts.extend(stop_before(&resolved.stop));
        if resolved.stop.signal != StopSignal::default() {
            parts.push(json!(["stop_signal", resolved.stop.signal]));
        }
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

/// The commands before the stop command, as a part of a hash. Only when there are any, so every
/// other hash stays what it was.
fn stop_before(stop: &StopSpec) -> Option<Value> {
    let any = !stop.before.is_empty();
    any.then(|| json!(["stop_before", stop.before, stop.wait_secs]))
}

/// Hash of how `resolved` starts, stops and checks the game, whatever layer says so. It leaves
/// out what [`process_hash`] leaves out.
pub fn definition_hash(resolved: &Resolved) -> String {
    let steps: Vec<Value> = resolved
        .launch
        .iter()
        .map(|step| {
            let mut define = StepDefinition::of(&step.step);
            for option in &mut define.options {
                option.enabled = false;
            }
            json!([step.step.key, define])
        })
        .collect();
    let mut parts = vec![
        json!(steps),
        json!(resolved.stop.method),
        json!(resolved.stop.command),
        json!(resolved.readiness.checks),
        json!(resolved.query),
    ];
    // Only when there are any, so the hash of every other definition stays what it was.
    // Help texts change nothing on the host.
    let needed: Vec<_> = resolved
        .values
        .iter()
        .filter(|(_, spec)| spec.required || spec.default.is_some())
        .map(|(value, spec)| json!([value, spec.required, spec.default]))
        .collect();
    if !needed.is_empty() {
        parts.push(json!(needed));
    }
    if resolved.stop.signal != StopSignal::default() {
        parts.push(json!(["stop_signal", resolved.stop.signal]));
    }
    parts.extend(stop_before(&resolved.stop));
    if let Some(folder) = &resolved.profile_folder {
        parts.push(json!(["profile_folder", folder]));
    }
    if resolved.steam_client {
        parts.push(json!("steam_client"));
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

/// Room for the rest of the message that carries a start.
const FRAME_RESERVE: usize = 16 * 1024;
/// The code of a start that failed before anything of its profile was in place.
const PROFILE_NOT_APPLIED: &str = "profile_not_applied";

/// A whole profile for a start and the record of handing it over.
#[derive(Debug)]
pub(super) struct Bundle {
    /// What the host gets.
    pub(super) profile: Box<StartProfile>,
    /// What to remember.
    pub(super) sent: SentProfile,
}

/// What a start brings to the host.
#[derive(Debug)]
pub(super) enum StartWith {
    /// The whole profile, inside the start.
    Whole(Bundle),
    /// The files and launch values of this configuration, sent before the start.
    Parts(Box<EffectiveConfig>),
    /// Nothing: the host keeps its older profile whole.
    Held,
}

/// Whether the Woven of `host` is older than `wanted`. A host that never connected has no
/// version to compare.
pub(super) fn is_older(host: &HostRow, wanted: &semver::Version) -> bool {
    semver::Version::parse(&host.woven_version).is_ok_and(|own| !satisfies(&own, wanted))
}

pub(super) fn woven_too_old(host: &HostRow, wanted: &semver::Version, what: &str) -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "woven_too_old",
        format!(
            "{what} needs Woven {wanted} or newer and the host has {}; update the host first",
            host.woven_version
        ),
    )
}

fn is_start(kind: &str) -> bool {
    matches!(kind, "server_start" | "server_restart")
}

/// The folder of the archive that `definition` takes the files of a server on `os` from; empty for
/// the whole archive, and for games without one.
pub(super) fn archive_folder_on(definition: &Definition, manual: bool, os: Option<Os>) -> String {
    let folders = definition.archive_folder.as_ref().filter(|_| manual);
    let folder = folders.zip(os).and_then(|(f, os)| f.for_os(os));
    folder.unwrap_or_default().to_owned()
}

/// How the files on the host lie next to what the definition expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Files {
    /// They fit, or there are none.
    Fit,
    /// They come from another folder of the archive.
    Older,
    /// They may come from either.
    Unknown,
}

fn update_running() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "profile_update_running",
        "an install or update is bringing the server's new profile to its host; start the server \
         when it is finished",
    )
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
    /// Its [`definition_hash`].
    pub definition: String,
    /// What the host holds.
    pub host: HostProfile,
    /// The system the host runs, once it reported one.
    pub os: Option<Os>,
    /// The host takes the whole profile with a start, and its Woven can run the definition.
    pub starts_whole: bool,
    /// The folder of the archive the definition takes the files from.
    pub archive_folder: String,
    /// The host has files of the server.
    pub has_files: bool,
    /// The Woven version that the profile needs, when the host has an older one.
    pub woven_wanted: Option<semver::Version>,
}

impl HostState {
    /// Nothing of the current profile may be sent on its own: the host holds an older one, or its
    /// Woven cannot run this one.
    pub fn is_held(&self) -> bool {
        self.update_needed() || self.woven_wanted.is_some()
    }

    /// Whether the host holds an older profile: it waits for the next start when it takes the
    /// whole profile with one, else for an install or update.
    pub fn update_needed(&self) -> bool {
        self.differs() || (self.in_transit() && !self.sent_is_current())
    }

    /// The next start brings all of the current profile.
    pub fn applies_at_start(&self) -> bool {
        self.starts_whole && self.files() == Files::Fit
    }

    fn files(&self) -> Files {
        match self.host.archive_folder() {
            _ if !self.has_files => Files::Fit,
            Some(folder) if folder == self.archive_folder => Files::Fit,
            Some(_) => Files::Older,
            None => Files::Unknown,
        }
    }

    fn differs(&self) -> bool {
        if self.files() != Files::Fit {
            return true;
        }
        if self.host.host_definition_hash.is_empty() {
            return self.hash != self.host.host_profile_hash;
        }
        self.host.host_definition_hash != self.definition || self.paths_differ()
    }

    /// The host uses another path for a resource the profile still has. Files of a new resource
    /// come with the configuration, and those of a removed one stay where they are.
    fn paths_differ(&self) -> bool {
        let (Some(os), Some(held)) = (self.os, self.host.held()) else {
            return false;
        };
        let current = paths_on(&self.effective.resolved.to_definition(), os);
        held.iter()
            .any(|h| current.iter().any(|c| c.key == h.key && c.path != h.path))
    }

    /// An install, update or start that is not finished may change what the host holds.
    fn in_transit(&self) -> bool {
        let host = &self.host;
        host.sent_profile_command_id.is_some()
            && (host.sent_profile_hash != host.host_profile_hash
                || host.sent_definition_hash != host.host_definition_hash
                || host.sent_profile_paths != host.host_profile_paths
                || host.sent_archive_folder != host.host_archive_folder)
    }

    fn sent_is_current(&self) -> bool {
        let sent = &self.host.sent_definition_hash;
        if self.host.sent_archive_folder != self.archive_folder {
            false
        } else if sent.is_empty() {
            self.host.sent_profile_hash == self.hash
        } else {
            *sent == self.definition
        }
    }

    /// It is not known which definition the host holds.
    fn unknown(&self) -> bool {
        self.host.host_profile_hash == HOST_PROFILE_UNKNOWN
            || self.host.host_definition_hash == HOST_PROFILE_UNKNOWN
            || self.files() == Files::Unknown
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
            definition: self.definition.clone(),
            paths: paths_on(&self.effective.resolved.to_definition(), os),
            assumed: if ServerService::has_files(row) {
                self.assumed(os)
            } else {
                Vec::new()
            },
            archive_folder: self.archive_folder.clone(),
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
        let host = self.host(&row.host_id).await?;
        let manual = install_plan::is_manual(&self.game(&row.game_id).await?);
        let takes_profiles = self
            .announces(&row.host_id, capability::START_PROFILE)
            .await?;
        let definition = effective.resolved.to_definition();
        let wanted = self.woven_wanted(&row.game_id, &definition, &host).await?;
        Ok(HostState {
            os: host_os(&host.os),
            starts_whole: takes_profiles && wanted.is_none(),
            archive_folder: archive_folder_on(&definition, manual, host_os(&host.os)),
            has_files: Self::has_files(row),
            woven_wanted: wanted,
            game_default: layers.game_default.clone(),
            hash: layers.process_hash(&effective),
            definition: definition_hash(&effective.resolved),
            effective,
            host: self
                .repo()
                .host_profile(&row.id)
                .await
                .map_err(ApiError::internal)?,
        })
    }

    /// Whether the Woven of `host` announced `name` when it last connected.
    pub(super) async fn announces(&self, host: &str, name: &str) -> Result<bool, ApiError> {
        let telemetry = SqlHostRepo::new(self.db.clone())
            .telemetry(host)
            .await
            .map_err(ApiError::internal)?;
        Ok(serde_json::from_str::<Vec<String>>(&telemetry.capabilities)
            .is_ok_and(|all| all.iter().any(|c| c == name)))
    }

    /// The Woven version that `definition` and the entry of `game` need when `host` has an older
    /// one.
    async fn woven_wanted(
        &self,
        game: &str,
        definition: &Definition,
        host: &HostRow,
    ) -> Result<Option<semver::Version>, ApiError> {
        let record = SqlCatalogRepo::new(self.db.clone())
            .game(game)
            .await
            .map_err(ApiError::internal)?;
        let listed = record.and_then(|r| semver::Version::parse(&r.min_woven_version).ok());
        let used = woven_for(definition);
        let wanted = listed.map_or_else(|| used.clone(), |listed| listed.max(used.clone()));
        Ok(is_older(host, &wanted).then_some(wanted))
    }

    /// Refuse to install a game on a host whose Woven cannot run it with `definition`.
    pub(super) async fn check_woven(
        &self,
        game: &str,
        definition: &Definition,
        host: &HostRow,
    ) -> Result<(), ApiError> {
        match self.woven_wanted(game, definition, host).await? {
            None => Ok(()),
            Some(wanted) => Err(woven_too_old(host, &wanted, "the game")),
        }
    }

    /// Refuse a file in an archive format that the Woven of `host` cannot unpack, before the
    /// server is stopped for it.
    pub async fn check_format(&self, host: &str, format: &str) -> Result<(), ApiError> {
        let wanted = semver::Version::parse(TAR_XZ_WOVEN_VERSION).map_err(ApiError::internal)?;
        if FileFormat::parse(format) != Some(FileFormat::TarXz) {
            return Ok(());
        }
        let host = self.host(host).await?;
        if is_older(&host, &wanted) {
            return Err(woven_too_old(&host, &wanted, "a tar.xz archive"));
        }
        Ok(())
    }

    /// Everything a start of `row` needs, with the record of handing it over. `None` when the
    /// host cannot take it whole: its Woven is too old, the profile has problems or it does not
    /// fit into one message.
    async fn start_profile(
        &self,
        row: &GameServerRow,
        state: &HostState,
    ) -> Result<Option<Bundle>, ApiError> {
        let Some(os) = state.os.filter(|_| state.starts_whole) else {
            return Ok(None);
        };
        if !state.effective.issues.is_empty() {
            return Ok(None);
        }
        let profile = StartProfile {
            definition: serde_json::to_value(state.effective.resolved.to_definition())
                .map_err(ApiError::internal)?,
            files: self.config_files(row, &state.effective).await?,
            values: self.launch_values_of(row).await?,
        };
        let size = serde_json::to_vec(&profile).map_or(usize::MAX, |bytes| bytes.len());
        if size > MAX_FRAME_BYTES - FRAME_RESERVE || profile.validate().is_err() {
            tracing::warn!(
                server = %row.id,
                size,
                "the profile does not fit into a start and is sent in the older way"
            );
            return Ok(None);
        }
        Ok(Some(Bundle {
            profile: Box::new(profile),
            sent: state.to_send(row, os),
        }))
    }

    /// What a start or restart of `row` has to bring along. A start is refused while an install
    /// or update is bringing another definition.
    pub(super) async fn profile_for_start(
        &self,
        row: &GameServerRow,
    ) -> Result<StartWith, ApiError> {
        let mut state = self.host_state(row).await?;
        if state.starts_whole {
            if state.in_transit()
                && let Some(command) = &state.host.sent_profile_command_id
            {
                match self.settle_profile(command).await? {
                    // The definition of a start that follows needs the files of the update.
                    Some(open)
                        if !is_start(&open.kind)
                            && (!state.sent_is_current() || state.files() != Files::Fit) =>
                    {
                        return Err(update_running());
                    }
                    Some(_) => {}
                    None => state = self.host_state(row).await?,
                }
            }
            match state.files() {
                Files::Fit => {
                    if let Some(bundle) = self.start_profile(row, &state).await? {
                        return Ok(StartWith::Whole(bundle));
                    }
                }
                Files::Older if state.host.host_configured => {
                    tracing::info!(
                        server = %row.id,
                        "the files of the server come from another folder of the archive than its \
                         profile says; it runs with the previous profile until its next update"
                    );
                    return Ok(StartWith::Held);
                }
                Files::Older | Files::Unknown => {}
            }
        }
        Ok(match self.config_for_start(row).await? {
            Some(effective) => StartWith::Parts(Box::new(effective)),
            None => StartWith::Held,
        })
    }

    /// The start that has to follow an update of a running server whose profile changed, or
    /// `None` when none has to. The host would start the server right after the update, with the
    /// configuration of the old profile.
    pub(super) async fn start_after_update(
        &self,
        row: &GameServerRow,
    ) -> Result<Option<Bundle>, ApiError> {
        if !Self::has_files(row) || row.desired_state != DESIRED_RUNNING {
            return Ok(None);
        }
        match self.host_state(row).await {
            Ok(state) if state.update_needed() && state.applies_at_start() => {
                self.start_profile(row, &state).await
            }
            // A Steam game needs no definition for its update.
            Ok(_) | Err(ApiError::Coded { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Record what the host holds once `command`, which carries a definition, has ended. Answers
    /// the command while it is still open.
    pub(super) async fn settle_profile(
        &self,
        command: &str,
    ) -> Result<Option<CommandRow>, ApiError> {
        let row = self
            .commands()
            .repo()
            .get(command)
            .await
            .map_err(ApiError::internal)?;
        let delivery = match &row {
            Some(row) if states::OPEN.contains(&row.state.as_str()) => {
                return Ok(Some(row.clone()));
            }
            Some(row) if is_start(&row.kind) && row.state == states::SUCCEEDED => {
                // The host says so when it took the profile; a server that was running kept its.
                let held = row
                    .result_json
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<ResultData>(text).ok());
                if held == Some(ResultData::ProfileHeld) {
                    Delivery::Started
                } else {
                    Delivery::Unsent
                }
            }
            Some(row) if row.state == states::SUCCEEDED => Delivery::Succeeded,
            Some(row) if row.started_at.is_none() => Delivery::Unsent,
            Some(row) if row.error_code.as_deref() == Some(PROFILE_NOT_APPLIED) => Delivery::Unsent,
            Some(row) if row.state == states::EXPIRED => Delivery::Expired,
            _ => Delivery::Failed,
        };
        self.repo()
            .profile_settled(command, delivery)
            .await
            .map_err(ApiError::internal)?;
        // The host may still wait for a start that did not come.
        if let Some(row) = row
            && is_start(&row.kind)
            && delivery != Delivery::Started
        {
            self.desired_changed(&row.host_id).await;
        }
        Ok(None)
    }

    /// Tell the host not to wait for `command` any longer when it is a start that did not succeed.
    /// [`Self::settle_profile`] does so only for the last command that carries a definition, and an
    /// update asked for while the start was queued takes that place.
    pub(super) async fn start_given_up(&self, command: &str) -> Result<(), DbError> {
        if let Some(row) = self.commands().repo().get(command).await?
            && is_start(&row.kind)
        {
            self.desired_changed(&row.host_id).await;
        }
        Ok(())
    }

    /// The configuration to send before a start, or `None` when the host keeps the whole old
    /// profile. A start is refused when it is not known which definition the host has, and when
    /// the host never got a configuration and so has no old profile to start with. An older Woven
    /// has to be updated first then.
    pub(super) async fn config_for_start(
        &self,
        row: &GameServerRow,
    ) -> Result<Option<EffectiveConfig>, ApiError> {
        let mut state = self.host_state(row).await?;
        if !state.is_held() {
            return Ok(Some(state.effective));
        }
        // The results may be stored and not looked at yet.
        if state.in_transit()
            && let Some(command) = &state.host.sent_profile_command_id
        {
            if self.settle_profile(command).await?.is_some() {
                return Err(update_running());
            }
            state = self.host_state(row).await?;
            if !state.is_held() {
                return Ok(Some(state.effective));
            }
        }
        let too_old = async |state: &HostState| -> Result<(), ApiError> {
            match &state.woven_wanted {
                None => Ok(()),
                Some(wanted) => Err(woven_too_old(
                    &self.host(&row.host_id).await?,
                    wanted,
                    "the game",
                )),
            }
        };
        if state.unknown() {
            too_old(&state).await?;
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
            too_old(&state).await?;
            return Err(coded(
                StatusCode::CONFLICT,
                "profile_update_needed",
                "the server's profile changed how it starts since the install; update the server, \
                 then start it",
            ));
        }
        tracing::info!(
            server = %row.id,
            woven_wanted = state.woven_wanted.as_ref().map(ToString::to_string),
            "the host cannot take the changed profile yet; the server runs with the previous one \
             until it, or an older Woven, is updated"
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
    fn the_stop_signal_of_the_game_counts_and_the_usual_one_does_not() {
        let hash = |stop: Value| {
            let mut game = json!(default());
            game["stop"] = stop;
            let game = Definition::from_json(&game.to_string()).expect("definition");
            definition_hash(&resolve(&game, None, &ProfileOverlay::default()))
        };
        let usual = hash(json!({ "method": "signal" }));
        assert_eq!(
            hash(json!({ "method": "signal", "signal": "sigterm" })),
            usual
        );
        assert_ne!(
            hash(json!({ "method": "signal", "signal": "sigint" })),
            usual
        );
    }

    #[test]
    fn the_stop_of_a_step_and_the_commands_before_a_stop_count_once_there_are_any() {
        let hash = |before: &[&str], step: Option<&str>| {
            let mut game = json!(default());
            game["stop"] = json!({ "method": "stdin", "command": "quit", "before": before });
            if let Some(command) = step {
                game["launch"][0]["stop"] = json!({ "method": "stdin", "command": command });
            }
            let game = Definition::from_json(&game.to_string()).expect("definition");
            definition_hash(&resolve(&game, None, &ProfileOverlay::default()))
        };
        let hashes = [
            hash(&[], None),
            hash(&["save"], None),
            hash(&["save", "flush"], None),
            hash(&[], Some("down")),
            hash(&[], Some("away")),
        ];
        assert_eq!(hashes.iter().collect::<BTreeSet<_>>().len(), hashes.len());
    }

    #[test]
    fn every_part_of_the_step_before_the_first_start_counts() {
        let hash = |first: Value| {
            let mut game = json!(default());
            game["launch"][0]["first_start"] = first;
            let game = Definition::from_json(&game.to_string()).expect("definition");
            definition_hash(&resolve(&game, None, &ProfileOverlay::default()))
        };
        let hashes = [
            hash(Value::Null),
            hash(json!({ "creates": "a/b.zip" })),
            hash(json!({ "creates": "a/c.zip" })),
            hash(json!({ "creates": "a/b.zip", "timeout_secs": 5 })),
            hash(json!({ "creates": "a/b.zip", "unless": "a/*.zip" })),
            hash(json!({ "creates": "a/b.zip", "unless": "a/*" })),
        ];
        assert_eq!(hashes.iter().collect::<BTreeSet<_>>().len(), hashes.len());
    }

    #[test]
    fn the_user_profile_of_the_game_counts_once_there_is_one() {
        let hash = |folder: Option<&str>| {
            let mut game = json!(default());
            if let Some(folder) = folder {
                game["profile_folder"] = json!({ "linux": folder });
            }
            let game = Definition::from_json(&game.to_string()).expect("definition");
            definition_hash(&resolve(&game, None, &ProfileOverlay::default()))
        };
        assert_ne!(hash(None), hash(Some("a")));
        assert_ne!(hash(Some("a")), hash(Some("b")));
    }

    #[test]
    fn every_part_of_the_definition_counts() {
        let mut seen = BTreeSet::new();
        for overlay in [
            json!({ "resources": [{ "key": "cfg", "path_linux": "b.ini" }] }),
            json!({ "launch": [{ "step": "server", "program": { "executable": "bin/x" } }] }),
            json!({ "launch": [{ "step": "server", "program": {
                "executable": "bin/x", "working_dir": "bin"
            } }] }),
            json!({ "launch": [{ "step": "server", "args": ["-b"] }] }),
            json!({ "launch": [{ "step": "server", "env": { "DROP": null } }] }),
            json!({ "launch": [{ "step": "server", "env": { "KEEP": "2" } }] }),
            json!({ "launch": [{ "step": "server", "remove": true }] }),
            json!({ "launch": [{ "step": "new", "define": { "executable": "bin/y" } }] }),
            json!({ "stop": { "method": "stdin", "command": "quit" } }),
            json!({ "stop": { "method": "stdin", "command": "quit", "before": ["save"] } }),
            json!({ "stop": {
                "method": "stdin", "command": "quit", "before": ["save"], "wait_secs": 3
            } }),
            json!({ "launch": [{ "step": "server", "stop": { "signal": "sigint" } }] }),
            json!({ "stop": { "method": "signal" } }),
            json!({ "stop": { "method": "signal", "signal": "sigint" } }),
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
