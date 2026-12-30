//! Install plans of manual games, sent inside `server_install` and `server_update`.
//!
//! The plan names the game's current file (id, SHA-256, size), how Woven places it (a binary
//! at the path the launch step runs, or an archive extracted into the server directory), the
//! resolved definition Woven stores with the server, and the recorded license acceptance.
//!
//! A game whose definition renders `{{gw.eula_accepted}}` has a license the user must accept
//! (the Minecraft EULA). Such a server is never installed without an acceptance recorded on it
//! (who and when): queueing refuses with `acceptance_required`, and Woven checks again.
//!
//! Vendor URLs are not planned: the version check's auto-fetch downloads vendor files into the
//! file store under the game's `allowed_download_hosts` and verifies them there, so hosts
//! always install a file the server has verified.

use axum::http::StatusCode;
use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::games::GameRow;
use gw_gamedef::placeholders::{Placeholder, Template};
use gw_gamedef::{Definition, Os};
use gw_protocol::install::{
    Acceptance, Artifact, ArtifactSource, HashKind, Layout, ManualInstallPlan,
};
use gw_protocol::limits::Validate;
use uuid::Uuid;

use crate::catalog::discovery::os_name;
use crate::catalog::profiles::EffectiveConfig;
use crate::catalog::source::GameSource;
use crate::error::ApiError;

/// Error code: the game's license was not accepted for the server.
pub const ACCEPTANCE_REQUIRED: &str = "acceptance_required";
/// Error code: the manual game has no current file to install.
pub const NO_GAME_FILE: &str = "no_game_file";
/// Error code: the definition does not say where a single-file artifact goes.
pub const INSTALL_TARGET_UNKNOWN: &str = "install_target_unknown";
/// Error code: the effective definition has validation issues.
pub const DEFINITION_INVALID: &str = "definition_invalid";
/// Who an acceptance names when the accepting account was deleted since.
const REMOVED_ACCOUNT: &str = "removed-account";

fn coded(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code,
        message: message.into(),
    }
}

/// Whether `game` installs through a manual plan.
pub fn is_manual(game: &GameRow) -> bool {
    GameSource::parse(&game.source_kind) == Some(GameSource::Manual)
}

/// Every template of `definition`: config item values and launch arguments and environment.
pub(crate) fn templates(definition: &Definition) -> impl Iterator<Item = &Template> {
    let items = definition
        .resources
        .iter()
        .flat_map(|r| r.items.iter().map(|i| &i.value));
    let launch = definition.launch.iter().flat_map(|step| {
        step.interpreter_args
            .iter()
            .chain(&step.args)
            .chain(step.env.values())
            .chain(&step.extra_args)
            .chain(step.options.iter().flat_map(|o| &o.args))
    });
    items.chain(launch)
}

/// Whether the game has a license the user must accept: its definition renders the acceptance.
pub fn requires_acceptance(definition: &Definition) -> bool {
    templates(definition).any(|t| t.placeholders().any(|p| p == Placeholder::EulaAccepted))
}

/// The acceptance recorded on `row`, if any.
pub fn acceptance_of(row: &GameServerRow) -> Option<Acceptance> {
    let at = row.eula_accepted_at.clone()?;
    let by = row
        .eula_accepted_by
        .clone()
        .unwrap_or_else(|| REMOVED_ACCOUNT.to_owned());
    Some(Acceptance { by, at })
}

/// Where a single-file artifact goes: the executable of the one launch step that runs on `os`.
pub fn binary_target(definition: &Definition, os: Os) -> Result<String, ApiError> {
    let mut targets: Vec<&str> = definition
        .launch
        .iter()
        .filter(|step| step.os.is_none_or(|only| only == os))
        .map(|step| step.executable.as_str())
        .collect();
    targets.sort_unstable();
    targets.dedup();
    match targets.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => Err(coded(
            INSTALL_TARGET_UNKNOWN,
            "the game definition has no launch step for the host's operating system, so the file has nowhere to go",
        )),
        _ => Err(coded(
            INSTALL_TARGET_UNKNOWN,
            "the game definition launches more than one executable; upload an archive instead of a single file",
        )),
    }
}

/// The current file of a game for a host that runs `os`: the one for that system, else the one
/// for all.
fn current_file(files: Vec<GameFileRow>, os: Os) -> Result<GameFileRow, ApiError> {
    let (mut own, mut all, mut others) = (None, None, false);
    for file in files.into_iter().filter(|f| f.is_current) {
        if file.os == os_name(os) {
            own = Some(file);
        } else if file.os.is_empty() {
            all = Some(file);
        } else {
            others = true;
        }
    }
    own.or(all).ok_or_else(|| {
        let missing = if others {
            format!("the game has no current file for {} hosts", os_name(os))
        } else {
            "the game has no current file".to_owned()
        };
        coded(
            NO_GAME_FILE,
            format!("{missing}; upload one or let its version check fetch one first"),
        )
    })
}

/// The plan for installing `game` on `row`'s host (`os`) with the effective configuration
/// `effective`; `None` for a game that is not manual. Refuses before anything is queued when
/// the license is not accepted, the game has no file or the definition cannot be used.
pub async fn manual_plan(
    db: &Db,
    game: &GameRow,
    row: &GameServerRow,
    os: Os,
    effective: &EffectiveConfig,
) -> Result<Option<ManualInstallPlan>, ApiError> {
    if !is_manual(game) {
        return Ok(None);
    }
    if let Some(issue) = effective.issues.first() {
        return Err(coded(
            DEFINITION_INVALID,
            format!(
                "the server's game definition has {} validation issue(s), first: {issue}",
                effective.issues.len()
            ),
        ));
    }
    let definition = effective.resolved.to_definition();
    let requires = requires_acceptance(&definition);
    let acceptance = acceptance_of(row);
    if requires && acceptance.is_none() {
        return Err(coded(
            ACCEPTANCE_REQUIRED,
            "the game has a license that must be accepted for this server first (eula_accepted)",
        ));
    }
    let files = SqlGameFileRepo::new(db.clone())
        .list(&game.id)
        .await
        .map_err(ApiError::internal)?;
    let file = current_file(files, os)?;
    let max_bytes = u64::try_from(file.size)
        .ok()
        .filter(|size| *size > 0)
        .ok_or_else(|| coded(NO_GAME_FILE, "the game's current file is empty"))?;
    let layout = match file.format.as_str() {
        "binary" => Layout::Binary {
            path: binary_target(&definition, os)?,
        },
        "zip" | "tar_gz" | "tar_xz" => Layout::Archive {
            strip_components: 0,
            max_extracted_bytes: None,
        },
        other => {
            return Err(ApiError::internal(anyhow::anyhow!(
                "game file {} has the unknown format {other}",
                file.id
            )));
        }
    };
    let plan = ManualInstallPlan {
        version: file.version.clone(),
        artifact: Artifact {
            source: ArtifactSource::ServerFile {
                file_id: Uuid::parse_str(&file.id).map_err(ApiError::internal)?,
            },
            hash_kind: HashKind::Sha256,
            hash: file.sha256.clone(),
            max_bytes,
        },
        layout,
        requires_acceptance: requires,
        acceptance: if requires { acceptance } else { None },
        discovery: None,
        stop_first: true,
        definition: serde_json::to_value(&definition).map_err(ApiError::internal)?,
    };
    plan.validate().map_err(|e| {
        coded(
            DEFINITION_INVALID,
            format!("the install plan cannot be sent: {e}"),
        )
    })?;
    Ok(Some(plan))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(value: serde_json::Value) -> Definition {
        serde_json::from_value(value).unwrap_or_else(|_| Definition::empty())
    }

    #[test]
    fn a_host_gets_the_file_of_its_system_before_the_one_for_all() {
        let file = |os: &str, version: &str, is_current| GameFileRow {
            id: gw_db::new_id(),
            game_id: "g".into(),
            version: version.into(),
            os: os.into(),
            filename: "a.zip".into(),
            format: "zip".into(),
            size: 1,
            sha256: String::new(),
            storage_path: String::new(),
            uploaded_by: None,
            created_at: String::new(),
            is_current,
            notes: String::new(),
        };
        let pick = |files: &[GameFileRow], os| current_file(files.to_vec(), os).map(|f| f.version);
        let mut files = vec![
            file("linux", "3", false),
            file("linux", "2", true),
            file("", "1", true),
        ];
        assert_eq!(pick(&files, Os::Linux).ok().as_deref(), Some("2"));
        assert_eq!(pick(&files, Os::Windows).ok().as_deref(), Some("1"));
        files.pop();
        let error = pick(&files, Os::Windows).err().map(|e| e.to_string());
        assert!(error.is_some_and(|e| e.contains("no current file for windows hosts")));
        assert!(pick(&[], Os::Linux).is_err());
    }

    #[test]
    fn acceptance_follows_the_eula_placeholder() {
        let plain = definition(serde_json::json!({
            "schema_version": 1,
            "launch": [{ "key": "s", "executable": "server.jar", "interpreter": "java" }]
        }));
        assert!(!requires_acceptance(&plain));
        let eula = definition(serde_json::json!({
            "schema_version": 1,
            "resources": [{
                "key": "eula", "kind": "config_file", "content": "raw",
                "path_linux": "eula.txt", "path_windows": "eula.txt",
                "items": [{ "path": "content", "value": "eula={{gw.eula_accepted}}" }]
            }]
        }));
        assert!(requires_acceptance(&eula));
    }

    #[test]
    fn a_binary_goes_where_the_one_launch_step_runs() {
        let def = definition(serde_json::json!({
            "schema_version": 1,
            "launch": [
                { "key": "l", "os": "linux", "executable": "bin/server" },
                { "key": "w", "os": "windows", "executable": "bin/server.exe" }
            ]
        }));
        assert_eq!(
            binary_target(&def, Os::Linux).ok().as_deref(),
            Some("bin/server")
        );
        assert_eq!(
            binary_target(&def, Os::Windows).ok().as_deref(),
            Some("bin/server.exe")
        );
        assert!(binary_target(&Definition::empty(), Os::Linux).is_err());
        let two = definition(serde_json::json!({
            "schema_version": 1,
            "launch": [
                { "key": "a", "executable": "a" },
                { "key": "b", "executable": "b" }
            ]
        }));
        assert!(binary_target(&two, Os::Linux).is_err());
    }
}
