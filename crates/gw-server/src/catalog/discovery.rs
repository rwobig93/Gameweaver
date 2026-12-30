//! Install discovery: turn what a scan of a server's directory found into suggested profile
//! resources, and apply the ones a person accepts to the game's default profile.
//!
//! The host reports files; this module never trusts them further than a name and a size.
//! Executables are ranked from their names (the game's name, `server`, `dedicated`) and
//! installers, redistributables and crash reporters are left out. Configuration files get a
//! score from their place and name. Nothing is applied on its own: [`apply`] builds the new
//! default definition from the choices of an accepting account, and the profile rules
//! validate it like any other edit.
//!
//! [`start`] watches finished commands: a successful install of a server whose game has no
//! launch step for the host's OS, or one from a catalog entry nobody ran yet, queues a read-only scan, and a finished scan is stored as a
//! pending report.

use std::collections::BTreeSet;

use gw_db::Db;
use gw_db::repo::discovery_reports::{
    DiscoveryReportRepo, DiscoveryReportRow, STATE_PENDING, SqlDiscoveryReportRepo,
};
use gw_db::repo::game_servers::{GameServerRepo, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_gamedef::{
    ContentType, Definition, Interpreter, LaunchPatch, LaunchStep, Os, ProfileOverlay,
    ProgramPatch, Resource, ResourceFile, ResourcePatch, ResourceType, StepDefinition, Template,
    launch_order,
};
use gw_protocol::command::CommandKind;
use gw_protocol::discovery::{
    CONFIG_DIRS, DiscoveredFile, DiscoveredFormat, MAX_DISCOVERED_FILES, extension,
    is_config_candidate,
};
use gw_protocol::event::ResultData;
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use super::repo_sync::store::Selection;
use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::woven::commands::{CommandActor, Finished, NewCommand};

/// Most executable suggestions a report shows.
const MAX_EXECUTABLES: usize = 10;
/// Most configuration suggestions a report shows.
const MAX_CONFIGS: usize = 50;
/// Most launch arguments an accepted launch step carries.
const MAX_ARGS: usize = 16;
/// Most configuration resources one acceptance adds.
const MAX_ACCEPTED_CONFIGS: usize = 50;

/// Name parts that mark a file as an installer, redistributable, crash reporter or other
/// helper that is never the game server. Compared against the lower-case file stem without
/// punctuation.
const EXCLUDED: &[&str] = &[
    "setup",
    "install",
    "unins",
    "redist",
    "vcredist",
    "dxsetup",
    "directx",
    "dotnet",
    "dotnetfx",
    "ndp",
    "oalinst",
    "crashreport",
    "crashhandler",
    "crashpad",
    "crashsender",
    "bugreport",
    "updater",
    "easyanticheat",
    "battleye",
    "benchmark",
];

/// Extensions a Linux executable may carry; others (libraries, data) are not programs.
const LINUX_PROGRAM_EXTENSIONS: &[&str] = &["x86_64", "x86", "x64", "bin", "run", "64"];

/// File names that look like configuration by extension but are tooling or data.
const NOISE_CONFIG: &[&str] = &[
    "manifest",
    "package",
    "tsconfig",
    "appmanifest",
    "locale",
    "lang",
    "steam_api",
];

/// One suggested launch executable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExecutableSuggestion {
    /// Path relative to the server directory.
    pub path: String,
    /// 1 to 100.
    pub confidence: u8,
    /// Why it ranks where it does.
    pub reasons: Vec<&'static str>,
    /// The interpreter the launch step needs, when it is a script.
    pub interpreter: Option<Interpreter>,
    /// A resource or step key that is valid and likely unused.
    pub suggested_key: String,
}

/// One suggested configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigSuggestion {
    /// Path relative to the server directory.
    pub path: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Format the host detected.
    pub format: DiscoveredFormat,
    /// The content type the resource would get.
    pub content: ContentType,
    /// 1 to 100.
    pub confidence: u8,
    /// A resource key that is valid and likely unused.
    pub suggested_key: String,
}

/// What a report suggests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct Suggestions {
    /// Launch executables, best first.
    pub executables: Vec<ExecutableSuggestion>,
    /// Configuration files, best first.
    pub configs: Vec<ConfigSuggestion>,
}

fn clamp(score: i32) -> u8 {
    u8::try_from(score.clamp(1, 100)).unwrap_or(1)
}

/// The lower-case alphanumeric characters of `text`.
fn squash(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

fn key_of(prefix: &str, path: &str) -> String {
    let mut key = String::from(prefix);
    for c in path.chars() {
        if key.len() >= 60 {
            break;
        }
        if c.is_ascii_alphanumeric() {
            key.push(c.to_ascii_lowercase());
        } else if !key.ends_with('_') {
            key.push('_');
        }
    }
    key.trim_end_matches('_').to_owned()
}

/// Ranks `files` for a game called `game_name` on a host running `os`.
pub fn analyze(game_name: &str, files: &[DiscoveredFile], os: Os) -> Suggestions {
    Suggestions {
        executables: executables(game_name, files, os),
        configs: configs(files),
    }
}

fn executables(game_name: &str, files: &[DiscoveredFile], os: Os) -> Vec<ExecutableSuggestion> {
    let game = squash(game_name);
    let tokens: Vec<String> = game_name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|t| t.len() >= 4)
        .collect();
    let mut out: Vec<ExecutableSuggestion> = files
        .iter()
        .filter(|f| !f.path.contains('/'))
        .filter_map(|file| {
            let ext = extension(&file.path);
            let interpreter = match (os, ext.as_deref()) {
                (Os::Windows, Some("exe")) => None,
                (Os::Linux, Some("sh")) => Some(Interpreter::Bash),
                (Os::Linux, None) if file.executable => None,
                (Os::Linux, Some(e))
                    if file.executable && LINUX_PROGRAM_EXTENSIONS.contains(&e) =>
                {
                    None
                }
                _ => return None,
            };
            let name = squash(stem(&file.path));
            if name.is_empty() || EXCLUDED.iter().any(|bad| name.contains(bad)) {
                return None;
            }
            let mut score = 30;
            let mut reasons = Vec::new();
            if name.contains("server") {
                score += 30;
                reasons.push("name contains `server`");
            }
            if name.contains("dedicated") {
                score += 15;
                reasons.push("name contains `dedicated`");
            }
            if game.len() >= 3 && name.contains(&game) {
                score += 25;
                reasons.push("name contains the game's name");
            } else if tokens.iter().any(|t| name.contains(t.as_str())) {
                score += 15;
                reasons.push("name contains a word of the game's name");
            }
            if name.contains("launcher") {
                score -= 15;
                reasons.push("looks like a launcher");
            }
            if name.contains("editor") || (name.contains("client") && !name.contains("server")) {
                score -= 30;
                reasons.push("looks like a client or editor");
            }
            if interpreter.is_some()
                && ["start", "run", "launch"]
                    .iter()
                    .any(|p| name.starts_with(p))
            {
                score += 10;
                reasons.push("start script");
            }
            Some(ExecutableSuggestion {
                path: file.path.clone(),
                confidence: clamp(score),
                reasons,
                interpreter,
                suggested_key: "server".to_owned(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.confidence
            .cmp(&a.confidence)
            .then(a.path.len().cmp(&b.path.len()))
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(MAX_EXECUTABLES);
    out
}

fn content_for(format: DiscoveredFormat) -> Option<ContentType> {
    match format {
        DiscoveredFormat::Ini => Some(ContentType::Ini),
        DiscoveredFormat::Json => Some(ContentType::Json),
        DiscoveredFormat::Xml => Some(ContentType::Xml),
        DiscoveredFormat::Properties | DiscoveredFormat::Text => Some(ContentType::Raw),
        DiscoveredFormat::Binary => None,
    }
}

fn configs(files: &[DiscoveredFile]) -> Vec<ConfigSuggestion> {
    let mut out: Vec<ConfigSuggestion> = files
        .iter()
        .filter(|f| is_config_candidate(&f.path))
        .filter_map(|file| {
            let content = content_for(file.format)?;
            let name = squash(stem(&file.path));
            if NOISE_CONFIG.iter().any(|n| name.starts_with(n)) {
                return None;
            }
            let dirs: Vec<&str> = {
                let mut parts: Vec<&str> = file.path.split('/').collect();
                parts.pop();
                parts
            };
            let mut score = 40;
            if dirs
                .iter()
                .any(|d| CONFIG_DIRS.iter().any(|c| d.eq_ignore_ascii_case(c)))
            {
                score += 20;
            }
            if ["server", "game", "setting", "config"]
                .iter()
                .any(|w| name.contains(w))
            {
                score += 15;
            }
            let agrees = matches!(
                (extension(&file.path).as_deref(), file.format),
                (Some("ini" | "cfg"), DiscoveredFormat::Ini)
                    | (Some("json"), DiscoveredFormat::Json)
                    | (Some("xml"), DiscoveredFormat::Xml)
                    | (Some("properties"), DiscoveredFormat::Properties)
            );
            if agrees {
                score += 10;
            }
            let extra = i32::try_from(dirs.len().saturating_sub(1)).unwrap_or(i32::MAX);
            score -= extra.saturating_mul(5);
            Some(ConfigSuggestion {
                path: file.path.clone(),
                size_bytes: file.size_bytes,
                format: file.format,
                content,
                confidence: clamp(score),
                suggested_key: key_of("cfg_", &file.path),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.confidence
            .cmp(&a.confidence)
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(MAX_CONFIGS);
    out
}

/// A launch step an account accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchChoice {
    /// A suggested executable.
    pub path: String,
    /// The step's key.
    pub key: String,
    /// Arguments, each one argv element (templates).
    pub args: Vec<String>,
}

/// A found program an account puts in the place of a missing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramChoice {
    /// The launch step whose program is missing.
    pub step: String,
    /// A suggested executable.
    pub path: String,
}

/// A launch step whose program the scan did not find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingProgram {
    /// The step's key.
    pub step: String,
    /// The program it names.
    pub path: String,
}

/// The launch steps of `definition` whose program is not among the files of `scan`. The host
/// lists programs and shell scripts, so a step with another interpreter is not judged.
pub fn missing_programs(definition: &Definition, scan: &Scanned) -> Vec<MissingProgram> {
    definition
        .launch
        .iter()
        .filter(|s| s.os.is_none_or(|os| os == scan.os))
        .filter(|s| matches!(s.interpreter, None | Some(Interpreter::Bash)))
        .filter(|s| {
            !scan
                .files
                .iter()
                .any(|f| same_path(&f.path, &s.executable, scan.os))
        })
        .map(|s| MissingProgram {
            step: s.key.clone(),
            path: s.executable.clone(),
        })
        .collect()
}

fn same_path(a: &str, b: &str, os: Os) -> bool {
    match os {
        Os::Windows => a.eq_ignore_ascii_case(b),
        Os::Linux => a == b,
    }
}

/// A configuration resource an account accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChoice {
    /// A suggested configuration file.
    pub path: String,
    /// The resource's key.
    pub key: String,
    /// The content type; defaults to the suggested one.
    pub content: Option<ContentType>,
}

/// What an account accepts from a report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choices {
    /// The launch step to add.
    pub launch: Option<LaunchChoice>,
    /// The program to put in the place of a missing one.
    pub program: Option<ProgramChoice>,
    /// The configuration resources to add.
    pub configs: Vec<ConfigChoice>,
}

/// Why choices cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    /// Nothing was chosen.
    #[error("choose at least one suggestion")]
    Empty,
    /// A chosen path is not a suggestion of the report.
    #[error("`{0}` is not a suggestion of this report")]
    NotSuggested(String),
    /// The default profile already launches something on the report's OS.
    #[error("the default profile already has a launch step for this operating system")]
    LaunchExists,
    /// A key or path is used twice or already exists.
    #[error("{0}")]
    Conflict(String),
    /// A launch argument is not a valid template.
    #[error("launch argument {0} is not a valid template")]
    BadArgument(usize),
    /// A list is longer than allowed.
    #[error("too many {0}")]
    TooMany(&'static str),
}

/// A report's files with the OS they were scanned on.
#[derive(Debug, Clone)]
pub struct Scanned {
    /// The scan, as the host reported it.
    pub files: Vec<DiscoveredFile>,
    /// The host's OS.
    pub os: Os,
}

/// The default definition with `choices` added. Every chosen path must be a suggestion of the
/// scan, and nothing that exists is changed except a program that is missing: callers validate the result with the profile
/// rules before storing it.
pub fn apply(
    default: &Definition,
    game_name: &str,
    scan: &Scanned,
    choices: &Choices,
) -> Result<Definition, ApplyError> {
    if choices.launch.is_none() && choices.program.is_none() && choices.configs.is_empty() {
        return Err(ApplyError::Empty);
    }
    if choices.configs.len() > MAX_ACCEPTED_CONFIGS {
        return Err(ApplyError::TooMany("configuration files"));
    }
    let suggestions = analyze(game_name, &scan.files, scan.os);
    let mut next = default.clone();
    if let Some(choice) = &choices.launch {
        if default
            .launch
            .iter()
            .any(|s| s.os.is_none_or(|o| o == scan.os))
        {
            return Err(ApplyError::LaunchExists);
        }
        let Some(found) = suggestions
            .executables
            .iter()
            .find(|e| e.path == choice.path)
        else {
            return Err(ApplyError::NotSuggested(choice.path.clone()));
        };
        if choice.args.len() > MAX_ARGS {
            return Err(ApplyError::TooMany("launch arguments"));
        }
        if next.launch.iter().any(|s| s.key == choice.key) {
            return Err(ApplyError::Conflict(format!(
                "a launch step with the key `{}` exists",
                choice.key
            )));
        }
        let args = choice
            .args
            .iter()
            .enumerate()
            .map(|(i, a)| Template::parse(a.as_str()).map_err(|_| ApplyError::BadArgument(i)))
            .collect::<Result<Vec<_>, _>>()?;
        next.launch.push(LaunchStep {
            key: choice.key.clone(),
            os: Some(scan.os),
            executable: choice.path.clone(),
            working_dir: None,
            interpreter: found.interpreter,
            interpreter_args: Vec::new(),
            args,
            priority: 0,
            env: std::collections::BTreeMap::new(),
            options: Vec::new(),
            extra_args: Vec::new(),
            primary: None,
            stop: None,
            first_start: None,
        });
    }
    if let Some(choice) = &choices.program {
        let Some(found) = suggestions
            .executables
            .iter()
            .find(|e| e.path == choice.path)
        else {
            return Err(ApplyError::NotSuggested(choice.path.clone()));
        };
        if !missing_programs(default, scan)
            .iter()
            .any(|m| m.step == choice.step)
        {
            return Err(ApplyError::Conflict(format!(
                "the launch step `{}` misses no program",
                choice.step
            )));
        }
        for step in next.launch.iter_mut().filter(|s| s.key == choice.step) {
            step.executable.clone_from(&choice.path);
            step.interpreter = found.interpreter;
            step.interpreter_args.clear();
        }
    }
    let mut seen_paths = BTreeSet::new();
    for choice in &choices.configs {
        let Some(found) = suggestions.configs.iter().find(|c| c.path == choice.path) else {
            return Err(ApplyError::NotSuggested(choice.path.clone()));
        };
        let content = choice.content.unwrap_or(found.content);
        if !matches!(
            content,
            ContentType::Raw | ContentType::Ini | ContentType::Json | ContentType::Xml
        ) {
            return Err(ApplyError::Conflict(format!(
                "`{}` cannot be edited as that content type",
                choice.path
            )));
        }
        if !seen_paths.insert(choice.path.clone()) {
            return Err(ApplyError::Conflict(format!(
                "`{}` is chosen twice",
                choice.path
            )));
        }
        if next.resources.iter().any(|r| r.key == choice.key) {
            return Err(ApplyError::Conflict(format!(
                "a resource with the key `{}` exists",
                choice.key
            )));
        }
        let taken = next.resources.iter().any(|r| {
            r.path_for(scan.os)
                .is_some_and(|p| p.eq_ignore_ascii_case(&choice.path))
        });
        if taken {
            return Err(ApplyError::Conflict(format!(
                "`{}` is already a resource of the default profile",
                choice.path
            )));
        }
        let (windows, linux) = match scan.os {
            Os::Windows => (Some(choice.path.clone()), None),
            Os::Linux => (None, Some(choice.path.clone())),
        };
        next.resources.push(Resource {
            key: choice.key.clone(),
            kind: ResourceType::ConfigFile,
            content,
            path_windows: windows,
            path_linux: linux,
            load_existing: true,
            restart_required: false,
            items: Vec::new(),
        });
    }
    Ok(next)
}

/// `stored` with the parts `next` has behind those of `before`, the definition it resolves to,
/// and with the programs it replaced.
/// [`ApplyError::Conflict`] when the profile already patches one of their keys.
pub fn as_overlay(
    stored: &ProfileOverlay,
    before: &Definition,
    next: &Definition,
) -> Result<ProfileOverlay, ApplyError> {
    let taken =
        |key: &str| ApplyError::Conflict(format!("the profile already has a patch for `{key}`"));
    let mut overlay = stored.clone();
    for (was, is) in before.launch.iter().zip(&next.launch) {
        if (&was.executable, was.interpreter) == (&is.executable, is.interpreter) {
            continue;
        }
        let program = ProgramPatch {
            executable: is.executable.clone(),
            working_dir: is.working_dir.clone(),
            interpreter: is.interpreter,
            interpreter_args: is.interpreter_args.clone(),
        };
        match overlay.launch.iter_mut().find(|p| p.step == is.key) {
            Some(patch) => match &mut patch.define {
                Some(define) => {
                    define.executable = program.executable;
                    define.working_dir = program.working_dir;
                    define.interpreter = program.interpreter;
                    define.interpreter_args = program.interpreter_args;
                }
                None => patch.program = Some(program),
            },
            None => overlay.launch.push(LaunchPatch {
                step: is.key.clone(),
                program: Some(program),
                ..LaunchPatch::default()
            }),
        }
    }
    for step in next.launch.iter().skip(before.launch.len()) {
        if stored.launch.iter().any(|p| p.step == step.key) {
            return Err(taken(&step.key));
        }
        overlay.launch.push(LaunchPatch {
            step: step.key.clone(),
            define: Some(Box::new(StepDefinition::of(step))),
            ..LaunchPatch::default()
        });
    }
    for res in next.resources.iter().skip(before.resources.len()) {
        if stored.resources.iter().any(|p| p.key == res.key) {
            return Err(taken(&res.key));
        }
        overlay.resources.push(ResourcePatch {
            key: res.key.clone(),
            define: Some(ResourceFile {
                kind: res.kind,
                content: res.content,
                path_windows: res.path_windows.clone(),
                path_linux: res.path_linux.clone(),
                load_existing: res.load_existing,
                restart_required: res.restart_required,
            }),
            ..ResourcePatch::default()
        });
    }
    Ok(overlay.normalized())
}

/// The OSes of `supported` the definition has no applicable launch step for.
pub fn launch_missing_for(default: &Definition, windows: bool, linux: bool) -> Vec<&'static str> {
    [
        (Os::Windows, windows, "windows"),
        (Os::Linux, linux, "linux"),
    ]
    .into_iter()
    .filter(|(os, supported, _)| *supported && launch_order(default, *os).is_empty())
    .map(|(_, _, name)| name)
    .collect()
}

/// Parse the OS a report stores.
pub fn os_of(name: &str) -> Option<Os> {
    match name {
        "linux" => Some(Os::Linux),
        "windows" => Some(Os::Windows),
        _ => None,
    }
}

/// The wire and stored name of `os`.
pub fn os_name(os: Os) -> &'static str {
    match os {
        Os::Linux => "linux",
        Os::Windows => "windows",
    }
}

/// The report's files, parsed from storage; entries that no longer validate are dropped.
pub fn files_of(row: &DiscoveryReportRow) -> Vec<DiscoveredFile> {
    let mut files: Vec<DiscoveredFile> = serde_json::from_str(&row.files_json).unwrap_or_default();
    files.retain(|f| f.validate().is_ok());
    files.truncate(MAX_DISCOVERED_FILES);
    files
}

/// Store a scan the host reported for `server_id` as a pending report.
async fn store(
    db: &Db,
    server_id: &str,
    files: &[DiscoveredFile],
    truncated: bool,
    skipped: u32,
) -> anyhow::Result<()> {
    let server = SqlGameServerRepo::new(db.clone()).get(server_id).await?;
    let host = SqlHostRepo::new(db.clone()).get(&server.host_id).await?;
    let Some(os) = os_of(&host.os) else {
        return Ok(());
    };
    let row = DiscoveryReportRow {
        id: gw_db::new_id(),
        game_id: server.game_id,
        server_id: Some(server.id),
        host_os: os_name(os).to_owned(),
        files_json: serde_json::to_string(files)?,
        truncated,
        skipped: i64::from(skipped),
        state: STATE_PENDING.to_owned(),
        created_at: timestamp(now()),
        resolved_at: None,
        resolved_by: None,
    };
    SqlDiscoveryReportRepo::new(db.clone()).insert(&row).await?;
    Ok(())
}

async fn on_finished(state: &AppState, db: &Db, done: &Finished) -> anyhow::Result<()> {
    if done.state != gw_db::repo::commands::SUCCEEDED {
        return Ok(());
    }
    let Some(woven) = &state.woven else {
        return Ok(());
    };
    let Some(row) = woven.commands().get(&done.command_id).await? else {
        return Ok(());
    };
    let Some(server_id) = row.server_id.clone() else {
        return Ok(());
    };
    match row.kind.as_str() {
        "server_install" => queue_scan(state, db, &server_id).await,
        "discovery_scan" => {
            let data = match &done.data {
                Some(data) => Some(data.clone()),
                None => row
                    .result_json
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<ResultData>(json).ok()),
            };
            if let Some(ResultData::DiscoveryScan {
                files,
                truncated,
                skipped,
            }) = data
            {
                store(db, &server_id, &files, truncated, skipped).await?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Whether nobody ran the catalog entry `game` follows yet, so what it starts may not exist.
async fn is_untested(state: &AppState, db: &Db, game: &str) -> anyhow::Result<bool> {
    let manager = SqlGameRepo::new(db.clone()).manager(game).await?;
    if manager.managed_by != MANAGED_CATALOG {
        return Ok(false);
    }
    let catalog = state
        .catalog
        .current(&Selection::of(state.settings.as_deref()))
        .await?;
    Ok(manager
        .catalog_entry_id
        .and_then(|id| catalog.get(&id).map(|entry| !entry.tested()))
        .unwrap_or_default())
}

/// Queue a scan of `server_id` when its configuration has no launch step for the host's OS, or
/// one from a catalog entry nobody ran yet.
async fn queue_scan(state: &AppState, db: &Db, server_id: &str) -> anyhow::Result<()> {
    let server = SqlGameServerRepo::new(db.clone()).get(server_id).await?;
    let host = SqlHostRepo::new(db.clone()).get(&server.host_id).await?;
    let Some(os) = os_of(&host.os) else {
        return Ok(());
    };
    let Some(servers) = &state.servers else {
        return Ok(());
    };
    let Ok(effective) = servers.effective_config(&server).await else {
        return Ok(());
    };
    if effective
        .resolved
        .launch
        .iter()
        .any(|s| s.step.os.is_none_or(|o| o == os))
        && !is_untested(state, db, &server.game_id).await?
    {
        return Ok(());
    }
    let Some(woven) = &state.woven else {
        return Ok(());
    };
    woven
        .commands()
        .enqueue(NewCommand::new(
            server.host_id,
            CommandKind::DiscoveryScan {
                server_id: Uuid::parse_str(&server.id)?,
            },
            CommandActor::System("discovery"),
        ))
        .await?;
    Ok(())
}

/// Watch finished commands: scan a freshly installed server that has no launch step and
/// store the scans that finish. Needs the database and Woven attached.
pub fn start(state: &AppState) -> anyhow::Result<()> {
    let db = state
        .db
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no database is attached"))?;
    let woven = state
        .woven
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no Woven state is attached"))?;
    let mut finished = woven.commands().subscribe_finished();
    let (state, shutdown) = (state.clone(), state.shutdown.clone());
    drop(tokio::spawn(async move {
        loop {
            let done = tokio::select! {
                () = shutdown.cancelled() => return,
                next = finished.recv() => next,
            };
            match done {
                Ok(done) => {
                    if let Err(error) = on_finished(&state, &db, &done).await {
                        tracing::warn!(%error, "cannot handle an install discovery result");
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use gw_gamedef::{ProfileOverlay, resolve, validate_definition};

    use super::*;

    fn file(path: &str, format: DiscoveredFormat, executable: bool) -> DiscoveredFile {
        DiscoveredFile {
            path: path.to_owned(),
            size_bytes: 1024,
            format,
            executable,
        }
    }

    fn exe(path: &str) -> DiscoveredFile {
        file(path, DiscoveredFormat::Binary, false)
    }

    fn unix(path: &str) -> DiscoveredFile {
        file(path, DiscoveredFormat::Binary, true)
    }

    fn paths(found: &[ExecutableSuggestion]) -> Vec<&str> {
        found.iter().map(|e| e.path.as_str()).collect()
    }

    #[test]
    fn a_windows_unity_game_ranks_its_server_first() {
        let files = [
            exe("MyGame.exe"),
            exe("MyGameServer.exe"),
            exe("UnityCrashHandler64.exe"),
            exe("vcredist_x64.exe"),
            exe("setup.exe"),
            exe("dxsetup.exe"),
        ];
        let found = executables("My Game", &files, Os::Windows);
        assert_eq!(
            found.first().map(|e| e.path.as_str()),
            Some("MyGameServer.exe")
        );
        assert_eq!(paths(&found), ["MyGameServer.exe", "MyGame.exe"]);
    }

    #[test]
    fn a_linux_game_prefers_the_named_binary_over_scripts() {
        let files = [
            file("start.sh", DiscoveredFormat::Text, true),
            file("install.sh", DiscoveredFormat::Text, true),
            unix("valheim_server.x86_64"),
            unix("libsteam_api.so"),
            file("readme.txt", DiscoveredFormat::Text, false),
        ];
        let found = executables("Valheim", &files, Os::Linux);
        assert_eq!(
            found.first().map(|e| e.path.as_str()),
            Some("valheim_server.x86_64")
        );
        assert_eq!(paths(&found), ["valheim_server.x86_64", "start.sh"]);
        let script = found.iter().find(|e| e.path == "start.sh");
        assert_eq!(script.and_then(|e| e.interpreter), Some(Interpreter::Bash));
    }

    #[test]
    fn a_dedicated_server_binary_beats_the_game_client() {
        let files = [
            exe("SpaceEngineers.exe"),
            exe("SpaceEngineersDedicated.exe"),
            exe("DXSETUP.exe"),
            exe("dotNetFx48_Full_setup.exe"),
            exe("CrashReporter.exe"),
        ];
        let found = executables("Space Engineers", &files, Os::Windows);
        assert_eq!(
            paths(&found),
            ["SpaceEngineersDedicated.exe", "SpaceEngineers.exe"]
        );
    }

    #[test]
    fn nested_files_and_other_platforms_are_not_launch_candidates() {
        let files = [
            exe("bin/Server.exe"),
            file("run.sh", DiscoveredFormat::Text, true),
        ];
        assert_eq!(executables("Game", &files, Os::Windows).len(), 0);
        let linux = [exe("Server.exe")];
        assert_eq!(executables("Game", &linux, Os::Linux).len(), 0);
    }

    #[test]
    fn configs_rank_by_place_and_name_and_skip_binaries() {
        let files = [
            file("Config/server.ini", DiscoveredFormat::Ini, false),
            file("settings.json", DiscoveredFormat::Json, false),
            file("data/blob.json", DiscoveredFormat::Binary, false),
            file("package.json", DiscoveredFormat::Json, false),
            file("a/b/c/deep.cfg", DiscoveredFormat::Text, false),
        ];
        let found = configs(&files);
        let order: Vec<&str> = found.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(order.first().copied(), Some("Config/server.ini"));
        assert!(!order.contains(&"data/blob.json"));
        assert!(!order.contains(&"package.json"));
        assert!(!order.contains(&"a/b/c/deep.cfg"));
        assert_eq!(found[0].content, ContentType::Ini);
    }

    fn scanned(os: Os) -> Scanned {
        Scanned {
            files: vec![
                exe("GameServer.exe"),
                file("Config/server.ini", DiscoveredFormat::Ini, false),
            ],
            os,
        }
    }

    fn choices() -> Choices {
        Choices {
            launch: Some(LaunchChoice {
                path: "GameServer.exe".into(),
                key: "server".into(),
                args: vec!["-log".into(), "-port={{gw.game_port}}".into()],
            }),
            program: None,
            configs: vec![ConfigChoice {
                path: "Config/server.ini".into(),
                key: "cfg_server_ini".into(),
                content: None,
            }],
        }
    }

    #[test]
    fn accepted_suggestions_make_a_valid_definition() {
        let next = apply(
            &Definition::empty(),
            "Game",
            &scanned(Os::Windows),
            &choices(),
        )
        .expect("applies");
        validate_definition(&next).expect("valid");
        assert_eq!(next.launch.len(), 1);
        assert_eq!(next.launch[0].os, Some(Os::Windows));
        assert_eq!(next.resources.len(), 1);
        assert_eq!(
            next.resources[0].path_windows.as_deref(),
            Some("Config/server.ini")
        );
        assert_eq!(next.resources[0].path_linux, None);
        let resolved = resolve(&next, None, &ProfileOverlay::default());
        assert_eq!(resolved.to_definition().launch.len(), 1);
    }

    #[test]
    fn a_linux_script_gets_the_bash_interpreter() {
        let scan = Scanned {
            files: vec![file("start.sh", DiscoveredFormat::Text, true)],
            os: Os::Linux,
        };
        let pick = Choices {
            launch: Some(LaunchChoice {
                path: "start.sh".into(),
                key: "server".into(),
                args: Vec::new(),
            }),
            program: None,
            configs: Vec::new(),
        };
        let next = apply(&Definition::empty(), "Game", &scan, &pick).expect("applies");
        validate_definition(&next).expect("valid");
        assert_eq!(next.launch[0].interpreter, Some(Interpreter::Bash));
    }

    #[test]
    fn choices_outside_the_report_or_in_conflict_are_refused() {
        let scan = scanned(Os::Windows);
        let mut wrong = choices();
        wrong.launch = Some(LaunchChoice {
            path: "setup.exe".into(),
            key: "server".into(),
            args: Vec::new(),
        });
        assert_eq!(
            apply(&Definition::empty(), "Game", &scan, &wrong),
            Err(ApplyError::NotSuggested("setup.exe".into()))
        );
        let first = apply(&Definition::empty(), "Game", &scan, &choices()).expect("applies");
        assert_eq!(
            apply(&first, "Game", &scan, &choices()),
            Err(ApplyError::LaunchExists)
        );
        let mut configs_only = choices();
        configs_only.launch = None;
        assert!(matches!(
            apply(&first, "Game", &scan, &configs_only),
            Err(ApplyError::Conflict(_))
        ));
        assert_eq!(
            apply(&Definition::empty(), "Game", &scan, &Choices::default()),
            Err(ApplyError::Empty)
        );
        let mut bad_arg = choices();
        bad_arg.launch = Some(LaunchChoice {
            path: "GameServer.exe".into(),
            key: "server".into(),
            args: vec!["{{gw.nope}}".into()],
        });
        assert_eq!(
            apply(&Definition::empty(), "Game", &scan, &bad_arg),
            Err(ApplyError::BadArgument(0))
        );
    }

    #[test]
    fn missing_launch_is_reported_per_supported_os() {
        let empty = Definition::empty();
        assert_eq!(launch_missing_for(&empty, true, true), ["windows", "linux"]);
        assert_eq!(launch_missing_for(&empty, false, true), ["linux"]);
        let done = apply(&empty, "Game", &scanned(Os::Windows), &choices()).expect("applies");
        assert_eq!(launch_missing_for(&done, true, true), ["linux"]);
    }
}
