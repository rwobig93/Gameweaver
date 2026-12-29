//! Install discovery under `/api/v1/games/{id}/discovery`: the executable and configuration
//! suggestions found in an installed server's directory, and accepting them into the game's
//! default profile, the scanned server's own profile or a shared one.
//!
//! Everything needs the global `game.manage`, because it edits the catalog; a scan of one
//! server also needs `server.view` on it. A scan is read-only on the host. Nothing is applied
//! without a person: accepting names the suggestions to take and the default profile's
//! version, and the new definition passes the same rules as any profile edit. Suggested
//! executables are never run by this feature.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::DbError;
use gw_db::repo::discovery_reports::{
    DiscoveryReportRepo, DiscoveryReportRow, STATE_ACCEPTED, STATE_DISMISSED, STATE_PENDING,
    SqlDiscoveryReportRepo,
};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::repo::profiles::{KIND_DEFAULT, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_gamedef::{ContentType, Definition, Os};
use gw_protocol::command::CommandKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{now, timestamp};
use crate::catalog::discovery::{
    ApplyError, Choices, ConfigChoice, LaunchChoice, ProgramChoice, Scanned, analyze, apply,
    as_overlay, files_of, launch_missing_for, missing_programs, os_of,
};
use crate::catalog::profiles::{
    ProfileLayers, ProfileRules, authorize_overlay, game_linked, stored_overlay,
};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Policy, Routes, Scope, Verb};
use crate::servers::service::{PatchOutcome, ServerPatch};
use crate::woven::commands::{CommandActor, NewCommand};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(overview, scan, preview, accept, dismiss))]
pub(super) struct Doc;

/// Reports listed per game.
const REPORTS_LISTED: i64 = 20;

/// Routes of the install discovery.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/games/{id}/discovery",
            overview,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/discovery/scan",
            scan,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/discovery/{report_id}/preview",
            preview,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/discovery/{report_id}/accept",
            accept,
            Policy::Global(Verb::GameManage),
        )
        .post(
            "/v1/games/{id}/discovery/{report_id}/dismiss",
            dismiss,
            Policy::Global(Verb::GameManage),
        )
}

/// A suggested launch executable.
#[derive(Debug, Serialize, ToSchema)]
pub struct ExecutableView {
    /// Path relative to the server directory.
    path: String,
    /// 1 to 100.
    confidence: u8,
    /// Why it ranks where it does.
    reasons: Vec<String>,
    /// The interpreter the launch step needs (`bash`) for a script; null for a program.
    #[schema(required = true)]
    interpreter: Option<String>,
    /// A launch step key to start from.
    suggested_key: String,
}

/// A suggested configuration file.
#[derive(Debug, Serialize, ToSchema)]
pub struct ConfigView {
    /// Path relative to the server directory.
    path: String,
    /// Size in bytes.
    size_bytes: u64,
    /// The format the host detected: `ini`, `json`, `xml`, `properties` or `text`.
    format: String,
    /// The content type the resource would get: `raw`, `ini`, `json` or `xml`.
    content: String,
    /// 1 to 100.
    confidence: u8,
    /// A resource key to start from.
    suggested_key: String,
}

/// A launch step whose program the scan did not find.
#[derive(Debug, Serialize, ToSchema)]
pub struct MissingProgramView {
    /// The launch step's key.
    step: String,
    /// The program it names.
    path: String,
}

/// One discovery report.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReportView {
    /// Report id.
    id: String,
    /// The scanned server; null once it was deleted.
    #[schema(required = true)]
    server_id: Option<String>,
    /// `linux` or `windows`: the host the scan ran on.
    host_os: String,
    /// `pending`, `accepted` or `dismissed`.
    state: String,
    /// When the report was stored.
    created_at: String,
    /// When it was decided.
    #[schema(required = true)]
    resolved_at: Option<String>,
    /// The scan had more candidates than one report carries.
    truncated: bool,
    /// Files the host left out (untrusted owner, unreadable, invalid name).
    skipped: i64,
    /// Candidate files in the scan.
    file_count: usize,
    /// Executable suggestions, best first; empty for a decided report.
    executables: Vec<ExecutableView>,
    /// Configuration suggestions, best first; empty for a decided report.
    configs: Vec<ConfigView>,
    /// Launch steps of the scanned server whose program is not among its files; one of the
    /// executables can replace it. Empty for a decided and for a truncated report.
    missing_programs: Vec<MissingProgramView>,
}

/// What discovery knows about a game.
#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoveryOverview {
    /// The game.
    game_id: String,
    /// The default profile that accepting changes; null when the game has none.
    #[schema(required = true)]
    default_profile_id: Option<String>,
    /// Its version; send it back when accepting.
    #[schema(required = true)]
    default_profile_version: Option<i64>,
    /// The operating systems the game supports and its default profile has no launch step
    /// for: servers on them need setup before they can start.
    launch_missing_for: Vec<String>,
    /// Reports, newest first.
    reports: Vec<ReportView>,
}

fn name_of(content: ContentType) -> &'static str {
    match content {
        ContentType::Ini => "ini",
        ContentType::Json => "json",
        ContentType::Xml => "xml",
        _ => "raw",
    }
}

fn content_of(name: &str) -> Option<ContentType> {
    match name {
        "raw" => Some(ContentType::Raw),
        "ini" => Some(ContentType::Ini),
        "json" => Some(ContentType::Json),
        "xml" => Some(ContentType::Xml),
        _ => None,
    }
}

fn format_name(format: gw_protocol::discovery::DiscoveredFormat) -> String {
    serde_json::to_value(format)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn interpreter_name(interpreter: gw_gamedef::Interpreter) -> String {
    serde_json::to_value(interpreter)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The launch steps of the server `row` is about, or else of `default`, without a program.
async fn missing_of(
    state: &AppState,
    row: &DiscoveryReportRow,
    default: Option<&Definition>,
) -> Result<Vec<MissingProgramView>, ApiError> {
    let (true, false, Some(os)) = (
        row.state == STATE_PENDING,
        row.truncated,
        os_of(&row.host_os),
    ) else {
        return Ok(Vec::new());
    };
    let mut own = None;
    if let (Some(id), Some(servers)) = (&row.server_id, &state.servers) {
        match SqlGameServerRepo::new(state.db()?.clone()).get(id).await {
            Ok(server) => {
                own = servers
                    .effective_config(&server)
                    .await
                    .ok()
                    .map(|effective| effective.resolved.to_definition());
            }
            Err(DbError::NotFound) => {}
            Err(e) => return Err(ApiError::internal(e)),
        }
    }
    let Some(definition) = own.as_ref().or(default) else {
        return Ok(Vec::new());
    };
    let scanned = Scanned {
        files: files_of(row),
        os,
    };
    Ok(missing_programs(definition, &scanned)
        .into_iter()
        .map(|m| MissingProgramView {
            step: m.step,
            path: m.path,
        })
        .collect())
}

fn report_view(
    game: &GameRow,
    row: &DiscoveryReportRow,
    missing_programs: Vec<MissingProgramView>,
) -> ReportView {
    let files = files_of(row);
    let pending = row.state == STATE_PENDING;
    let suggestions = match (pending, os_of(&row.host_os)) {
        (true, Some(os)) => analyze(&game.name, &files, os),
        _ => crate::catalog::discovery::Suggestions::default(),
    };
    ReportView {
        id: row.id.clone(),
        server_id: row.server_id.clone(),
        host_os: row.host_os.clone(),
        state: row.state.clone(),
        created_at: row.created_at.clone(),
        resolved_at: row.resolved_at.clone(),
        truncated: row.truncated,
        skipped: row.skipped,
        file_count: files.len(),
        executables: suggestions
            .executables
            .into_iter()
            .map(|e| ExecutableView {
                path: e.path,
                confidence: e.confidence,
                reasons: e.reasons.into_iter().map(str::to_owned).collect(),
                interpreter: e.interpreter.map(interpreter_name),
                suggested_key: e.suggested_key,
            })
            .collect(),
        configs: suggestions
            .configs
            .into_iter()
            .map(|c| ConfigView {
                path: c.path,
                size_bytes: c.size_bytes,
                format: format_name(c.format),
                content: name_of(c.content).to_owned(),
                confidence: c.confidence,
                suggested_key: c.suggested_key,
            })
            .collect(),
        missing_programs,
    }
}

async fn find_game(state: &AppState, id: &str) -> Result<GameRow, ApiError> {
    match SqlGameRepo::new(state.db()?.clone()).get(id).await {
        Ok(row) => Ok(row),
        Err(DbError::NotFound) => Err(ApiError::not_found("no such game")),
        Err(e) => Err(ApiError::internal(e)),
    }
}

async fn default_profile(state: &AppState, game_id: &str) -> Result<Option<ProfileRow>, ApiError> {
    SqlProfileRepo::new(state.db()?.clone())
        .default_for_game(game_id)
        .await
        .map_err(ApiError::internal)
}

async fn find_report(
    state: &AppState,
    game: &GameRow,
    report_id: &str,
) -> Result<DiscoveryReportRow, ApiError> {
    match SqlDiscoveryReportRepo::new(state.db()?.clone())
        .get(report_id)
        .await
        .map_err(ApiError::internal)?
    {
        Some(row) if row.game_id == game.id => Ok(row),
        _ => Err(ApiError::not_found("no such report")),
    }
}

/// Discovery reports and suggestions of a game, newest report first. Needs `game.manage`.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/discovery",
    operation_id = "game_discovery",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The reports and what the game still needs", body = DiscoveryOverview),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn overview(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DiscoveryOverview>, ApiError> {
    let game = find_game(&state, &id).await?;
    let default = default_profile(&state, &game.id).await?;
    let definition = default
        .as_ref()
        .map(|row| Definition::from_json(&row.definition_json))
        .transpose()
        .map_err(|e| ApiError::internal(anyhow::anyhow!("stored default profile: {e}")))?;
    let missing = definition
        .as_ref()
        .map_or_default(|d| launch_missing_for(d, game.supports_windows, game.supports_linux));
    let rows = SqlDiscoveryReportRepo::new(state.db()?.clone())
        .for_game(&game.id, None, REPORTS_LISTED)
        .await
        .map_err(ApiError::internal)?;
    let mut reports = Vec::with_capacity(rows.len());
    for row in &rows {
        let missing = missing_of(&state, row, definition.as_ref()).await?;
        reports.push(report_view(&game, row, missing));
    }
    Ok(Json(DiscoveryOverview {
        game_id: game.id.clone(),
        default_profile_id: default.as_ref().map(|p| p.id.clone()),
        default_profile_version: default.as_ref().map(|p| p.version),
        launch_missing_for: missing.into_iter().map(str::to_owned).collect(),
        reports,
    }))
}

/// Which server to scan.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanRequest {
    /// An installed server of the game.
    server_id: String,
}

/// A queued scan.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScanQueued {
    /// The command; its result becomes a pending report.
    command_id: String,
}

/// Scan an installed server's directory for executables and configuration files. The scan
/// reads names, sizes and the first bytes of small configuration files and runs nothing; the
/// result appears as a pending report. Needs `game.manage` and `server.view` on the server.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/discovery/scan",
    operation_id = "game_discovery_scan",
    tag = "games",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = ScanRequest,
    responses(
        (status = 202, description = "The scan is queued", body = ScanQueued),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn scan(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<ScanRequest>,
) -> Result<(StatusCode, Json<ScanQueued>), ApiError> {
    let game = find_game(&state, &id).await?;
    let service = state.servers()?;
    let server = service
        .authorized(&authz, &body.server_id, &[Verb::ServerView])
        .await?;
    if server.game_id != game.id {
        return Err(ApiError::Validation(
            "server_id: the server does not run this game".into(),
        ));
    }
    if server.delete_requested_at.is_some()
        || server.actual_state == gw_db::repo::game_servers::STATE_NOT_INSTALLED
    {
        return Err(ApiError::Conflict(
            "the server is not installed or is being deleted".into(),
        ));
    }
    let server_id = Uuid::parse_str(&server.id).map_err(ApiError::internal)?;
    let queued = state
        .woven()?
        .commands()
        .enqueue(NewCommand::new(
            server.host_id.clone(),
            CommandKind::DiscoveryScan { server_id },
            CommandActor::of(&authz),
        ))
        .await
        .map_err(ApiError::internal)?;
    state.auth.audit(
        AuditEvent::new("discovery.scan", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "scanned server {} of {} for profile suggestions",
                crate::audit::summary::label(&server.name),
                crate::audit::summary::label(&game.name)
            )),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(ScanQueued {
            command_id: queued.id,
        }),
    ))
}

/// A launch step to add.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchBody {
    /// A suggested executable of the report.
    path: String,
    /// The launch step's key.
    key: String,
    /// Launch arguments, one per argv element; templates such as `{{gw.game_port}}`.
    #[serde(default)]
    args: Vec<String>,
}

/// A found program to put in the place of a missing one.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgramBody {
    /// The launch step, one of the report's `missing_programs`.
    step: String,
    /// A suggested executable of the report.
    path: String,
}

/// A configuration resource to add.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigBody {
    /// A suggested configuration file of the report.
    path: String,
    /// The resource's key.
    key: String,
    /// `raw`, `ini`, `json` or `xml`; the suggestion's type when absent.
    #[serde(default)]
    content: Option<String>,
}

/// The suggestions to take from a report.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChoicesBody {
    /// The launch step to add.
    #[serde(default)]
    launch: Option<LaunchBody>,
    /// The program to put in the place of a missing one.
    #[serde(default)]
    program: Option<ProgramBody>,
    /// The configuration resources to add.
    #[serde(default)]
    configs: Vec<ConfigBody>,
    /// The shared profile to add them to. When absent they go to the default profile, or for a
    /// game that follows a catalog to the own profile of the scanned server.
    #[serde(default)]
    shared_profile_id: Option<String>,
    /// The version of the profile from the preview; required to accept.
    #[serde(default)]
    expected_version: Option<i64>,
}

impl ChoicesBody {
    fn choices(&self) -> Result<Choices, ApiError> {
        let configs = self
            .configs
            .iter()
            .map(|c| {
                let content = match &c.content {
                    Some(name) => Some(content_of(name).ok_or_else(|| {
                        ApiError::Validation(format!(
                            "content: `{name}` is not one of raw, ini, json, xml"
                        ))
                    })?),
                    None => None,
                };
                Ok(ConfigChoice {
                    path: c.path.clone(),
                    key: c.key.clone(),
                    content,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        Ok(Choices {
            launch: self.launch.as_ref().map(|l| LaunchChoice {
                path: l.path.clone(),
                key: l.key.clone(),
                args: l.args.clone(),
            }),
            program: self.program.as_ref().map(|p| ProgramChoice {
                step: p.step.clone(),
                path: p.path.clone(),
            }),
            configs,
        })
    }
}

/// A launch step the choices add.
#[derive(Debug, Serialize, ToSchema)]
pub struct LaunchDiff {
    /// Step key.
    key: String,
    /// The OS the step is for.
    os: String,
    /// The executable.
    executable: String,
    /// `bash` for a script; null for a program.
    #[schema(required = true)]
    interpreter: Option<String>,
    /// The arguments.
    args: Vec<String>,
}

/// A resource the choices add.
#[derive(Debug, Serialize, ToSchema)]
pub struct ResourceDiff {
    /// Resource key.
    key: String,
    /// The file.
    path: String,
    /// Its content type.
    content: String,
}

/// A launch step that gets another program.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProgramDiff {
    /// Step key.
    step: String,
    /// The program that is missing.
    before: String,
    /// The one to start instead.
    after: String,
}

/// What accepting would add to a profile.
#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoveryDiff {
    /// The profile that changes.
    profile_id: String,
    /// Its kind: `default`, `shared` or `server`.
    profile_kind: String,
    /// Its current version.
    profile_version: i64,
    /// The launch step to add.
    #[schema(required = true)]
    launch: Option<LaunchDiff>,
    /// The program to replace.
    #[schema(required = true)]
    program: Option<ProgramDiff>,
    /// The resources to add.
    resources: Vec<ResourceDiff>,
}

fn apply_error(error: ApplyError) -> ApiError {
    match error {
        ApplyError::LaunchExists | ApplyError::Conflict(_) => ApiError::Conflict(error.to_string()),
        other => ApiError::Validation(other.to_string()),
    }
}

/// The report, the profile that takes the choices and what `body` makes of it.
struct Planned {
    game: GameRow,
    report: DiscoveryReportRow,
    target: ProfileRow,
    /// The server whose own profile `target` is.
    server: Option<GameServerRow>,
    /// The definition `target` resolves to now and with the choices.
    before: Definition,
    next: Definition,
    /// The new document of `target`.
    document: Value,
    os: Os,
}

/// The profile that takes the choices, the server it belongs to and the layers it stands on.
async fn target_of(
    state: &AppState,
    authz: &Authz,
    game: &GameRow,
    report: &DiscoveryReportRow,
    default: ProfileRow,
    shared_profile_id: Option<&str>,
) -> Result<(ProfileRow, Option<GameServerRow>), ApiError> {
    let servers = state.servers()?;
    if let Some(id) = shared_profile_id {
        let shared = servers.shared_profile(authz, &game.id, id).await?;
        authz.authorize(Verb::ProfileEdit, Some(&Scope::profile(shared.id.clone())))?;
        return Ok((shared, None));
    }
    let games = SqlGameRepo::new(state.db()?.clone());
    let manager = games.manager(&game.id).await.map_err(ApiError::internal)?;
    if !manager.is_linked() {
        return Ok((default, None));
    }
    let server_id = report.server_id.as_deref().ok_or_else(|| ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: "game_linked",
        message: "the game follows a catalog and the scanned server is gone; choose a shared \
                  profile"
            .into(),
    })?;
    let server = servers
        .authorized(authz, server_id, &[Verb::ServerEdit])
        .await?;
    let own = SqlProfileRepo::new(state.db()?.clone())
        .get(&server.override_profile_id)
        .await
        .map_err(ApiError::internal)?;
    Ok((own, Some(server)))
}

async fn plan(
    state: &AppState,
    authz: &Authz,
    id: &str,
    report_id: &str,
    body: &ChoicesBody,
) -> Result<Planned, ApiError> {
    let game = find_game(state, id).await?;
    let report = find_report(state, &game, report_id).await?;
    if report.state != STATE_PENDING {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "report_decided",
            message: format!("the report was already {}", report.state),
        });
    }
    let os = os_of(&report.host_os)
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("report with an unknown OS")))?;
    let default = default_profile(state, &game.id).await?.ok_or_else(|| {
        ApiError::Conflict("the game has no default profile; create it first".into())
    })?;
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let base = ProfileLayers::parse(&default, None)?;
    let (target, server) = target_of(
        state,
        authz,
        &game,
        &report,
        default,
        body.shared_profile_id.as_deref(),
    )
    .await?;
    let stored = match target.kind.as_str() {
        KIND_DEFAULT => None,
        _ => Some(stored_overlay(&target)?),
    };
    let current = match (&stored, &server) {
        (None, _) => base.game_default.clone(),
        (Some(_), Some(server)) => {
            let effective = state.servers()?.effective_config(server).await?;
            effective.resolved.to_definition()
        }
        (Some(shared), None) => base.effective(shared).resolved.to_definition(),
    };
    let scanned = Scanned {
        files: files_of(&report),
        os,
    };
    let next = apply(&current, &game.name, &scanned, &body.choices()?).map_err(apply_error)?;
    let whole = serde_json::to_value(&next).map_err(ApiError::internal)?;
    rules.check_default(&whole)?;
    let document = match &stored {
        None => whole,
        Some(stored) => {
            let overlay = as_overlay(stored, &current, &next).map_err(apply_error)?;
            authorize_overlay(authz, &overlay, Some(stored))?;
            let document = serde_json::to_value(&overlay).map_err(ApiError::internal)?;
            rules.parse_overlay(&document)?;
            document
        }
    };
    Ok(Planned {
        game,
        report,
        target,
        server,
        before: current,
        next,
        document,
        os,
    })
}

fn diff_of(planned: &Planned) -> DiscoveryDiff {
    let before = &planned.before;
    let launch = planned
        .next
        .launch
        .iter()
        .skip(before.launch.len())
        .map(|s| LaunchDiff {
            key: s.key.clone(),
            os: crate::catalog::discovery::os_name(planned.os).to_owned(),
            executable: s.executable.clone(),
            interpreter: s.interpreter.map(interpreter_name),
            args: s.args.iter().map(|a| a.as_str().to_owned()).collect(),
        })
        .next();
    let program = before
        .launch
        .iter()
        .zip(&planned.next.launch)
        .find(|(was, is)| was.executable != is.executable)
        .map(|(was, is)| ProgramDiff {
            step: is.key.clone(),
            before: was.executable.clone(),
            after: is.executable.clone(),
        });
    DiscoveryDiff {
        program,
        profile_id: planned.target.id.clone(),
        profile_kind: planned.target.kind.clone(),
        profile_version: planned.target.version,
        launch,
        resources: planned
            .next
            .resources
            .iter()
            .skip(before.resources.len())
            .map(|r| ResourceDiff {
                key: r.key.clone(),
                path: r.path_for(planned.os).unwrap_or_default().to_owned(),
                content: name_of(r.content).to_owned(),
            })
            .collect(),
    }
}

/// Show what accepting the chosen suggestions would add, and to which profile, without changing
/// anything. Needs what accepting needs.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/discovery/{report_id}/preview",
    operation_id = "game_discovery_preview",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("report_id" = String, Path, description = "Report id"),
    ),
    request_body = ChoicesBody,
    responses(
        (status = 200, description = "The additions", body = DiscoveryDiff),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn preview(
    State(state): State<AppState>,
    authz: Authz,
    Path((id, report_id)): Path<(String, String)>,
    JsonBody(body): JsonBody<ChoicesBody>,
) -> Result<Json<DiscoveryDiff>, ApiError> {
    let planned = plan(&state, &authz, &id, &report_id, &body).await?;
    Ok(Json(diff_of(&planned)))
}

/// The profile after an acceptance.
#[derive(Debug, Serialize, ToSchema)]
pub struct Accepted {
    /// The profile that changed.
    profile_id: String,
    /// Its new version.
    profile_version: i64,
}

/// Add the chosen suggestions to a profile and mark the report accepted. They go to the
/// `shared_profile_id` when given, else to the game's default profile, or for a game that
/// follows a catalog to the scanned server's own profile. Send the profile's version as
/// `expected_version`; a stale version gets 412 `version_conflict`. Needs `game.manage`; for a
/// shared or a server's profile also the right to edit it and `settings.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/discovery/{report_id}/accept",
    operation_id = "game_discovery_accept",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("report_id" = String, Path, description = "Report id"),
    ),
    request_body = ChoicesBody,
    responses(
        (status = 200, description = "The profile was changed", body = Accepted),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 412, description = "The profile changed since the given version (`version_conflict`)", body = super::openapi::ApiErrorBody),
    ),
)]
async fn accept(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, report_id)): Path<(String, String)>,
    JsonBody(body): JsonBody<ChoicesBody>,
) -> Result<Json<Accepted>, ApiError> {
    let Some(expected) = body.expected_version else {
        return Err(ApiError::Validation(
            "expected_version: send the profile's version from the preview".into(),
        ));
    };
    let planned = plan(&state, &authz, &id, &report_id, &body).await?;
    let conflict = || ApiError::Coded {
        status: StatusCode::PRECONDITION_FAILED,
        code: "version_conflict",
        message: "the profile changed since it was read".into(),
    };
    if planned.target.version != expected {
        return Err(conflict());
    }
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let at = timestamp(now());
    let db = state.db()?.clone();
    if let Some(server) = &planned.server {
        let patch = ServerPatch {
            override_document: Some(planned.document.clone()),
            ..ServerPatch::default()
        };
        let outcome = state
            .servers()?
            .update(&authz, server, patch, server.version, rules, ip.addr)
            .await?;
        if matches!(outcome, PatchOutcome::Stale(_)) {
            return Err(conflict());
        }
    } else {
        let mut next = planned.target.clone();
        if next.kind == KIND_DEFAULT {
            let checked = rules.check_default(&planned.document)?;
            (next.definition_json, next.schema_version) = (checked.json, checked.schema_version);
        } else {
            let overlay = rules.parse_overlay(&planned.document)?;
            next.definition_json = serde_json::to_string(&overlay).map_err(ApiError::internal)?;
            next.schema_version = i64::from(overlay.schema_version);
        }
        next.updated_at.clone_from(&at);
        let write = SqlProfileRepo::new(db.clone());
        db.tx(move |tx| Box::pin(async move { write.update_in(tx, &next, expected).await }))
            .await
            .map_err(|e| match e {
                DbError::VersionConflict => conflict(),
                DbError::NotFound => ApiError::not_found("no such profile"),
                DbError::GameLinked => game_linked(),
                other => ApiError::internal(other),
            })?;
    }
    SqlDiscoveryReportRepo::new(db)
        .resolve(&planned.report.id, STATE_ACCEPTED, authz.account_id(), &at)
        .await
        .map_err(ApiError::internal)?;
    state.auth.audit(
        AuditEvent::new("discovery.accept", audit_actor(&authz))
            .target("profile", &planned.target.id)
            .ip(ip.addr)
            .summary(format!(
                "added discovered resources to a {} profile of {}",
                planned.target.kind,
                crate::audit::summary::label(&planned.game.name)
            )),
    );
    Ok(Json(Accepted {
        profile_id: planned.target.id,
        profile_version: expected + 1,
    }))
}

/// Dismiss a pending report; nothing changes in the default profile. Needs `game.manage`.
#[utoipa::path(
    post,
    path = "/api/v1/games/{id}/discovery/{report_id}/dismiss",
    operation_id = "game_discovery_dismiss",
    tag = "games",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Game id"),
        ("report_id" = String, Path, description = "Report id"),
    ),
    responses(
        (status = 204, description = "The report is dismissed"),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn dismiss(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, report_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let game = find_game(&state, &id).await?;
    let report = find_report(&state, &game, &report_id).await?;
    let done = SqlDiscoveryReportRepo::new(state.db()?.clone())
        .resolve(
            &report.id,
            STATE_DISMISSED,
            authz.account_id(),
            &timestamp(now()),
        )
        .await
        .map_err(ApiError::internal)?;
    if !done {
        return Err(ApiError::Coded {
            status: StatusCode::CONFLICT,
            code: "report_decided",
            message: format!("the report was already {}", report.state),
        });
    }
    state.auth.audit(
        AuditEvent::new("discovery.dismiss", audit_actor(&authz))
            .target("game", &game.id)
            .ip(ip.addr)
            .summary(format!(
                "dismissed a discovery report of {}",
                crate::audit::summary::label(&game.name)
            )),
    );
    Ok(StatusCode::NO_CONTENT)
}
