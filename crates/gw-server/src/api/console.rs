//! A game server's console under `/api/v1/servers/{id}`: recent output, console input and
//! RCON commands.
//!
//! Reading needs `server.console.read`; input and RCON need `server.console.write` on the
//! server, its host or globally. Callers who cannot see the server get 404. Live output is
//! on the WebSocket topic `console:{id}`; this module returns what the server keeps in memory
//! (the last 2,000 lines) so a client can fill a view and resume after a gap.
//!
//! A server whose game definition has several launch steps keeps one console per step: the
//! optional `step` (a launch step key) selects it for reading and input; without it, or with
//! the primary step's key, the primary step's console is used. Another step's live output is
//! on `console:{id}:{step}`. A step the server does not run is 404.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{ApiErrorBody, BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::servers::console::{self, Snapshot};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(read, input, rcon))]
pub(super) struct Doc;

const READ: &[Verb] = &[Verb::ServerConsoleRead];
const WRITE: &[Verb] = &[Verb::ServerConsoleWrite];

/// Routes of the console.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers/{id}/console", read, Policy::Scoped(READ))
        .post("/v1/servers/{id}/console", input, Policy::Scoped(WRITE))
        .post("/v1/servers/{id}/rcon", rcon, Policy::Scoped(WRITE))
}

/// Where to start reading the buffer.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ReadQuery {
    /// Return the lines after this line number; without it, the whole buffer.
    since_seq: Option<u64>,
    /// Launch step key; without it, the primary step.
    step: Option<String>,
}

/// One console line. The text is untrusted game output with control characters removed
/// except colour sequences; render it as text.
#[derive(Debug, Serialize, ToSchema)]
struct LineView {
    /// Line number; numbers keep growing across launches and restart with the epoch.
    seq: u64,
    /// Capture time in milliseconds since the Unix epoch.
    at: i64,
    /// `stdout`, `stderr` or `input`.
    stream: String,
    /// The text.
    text: String,
}

/// Lines lost on the way from the game.
#[derive(Debug, Serialize, ToSchema)]
struct GapView {
    /// Number of the last line before the gap (0 before the first).
    after_seq: u64,
    /// How many lines were lost, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    lost: Option<u64>,
}

/// The console buffer from a line number on.
#[derive(Debug, Serialize, ToSchema)]
struct ConsoleView {
    /// Identifies this server run; line numbers and `topic_seq` restart when it changes.
    epoch: String,
    /// The WebSocket topic carrying new lines.
    topic: String,
    /// The topic's latest event number when this was read: subscribe with it as `since_seq`
    /// (and `epoch`) to continue without a hole.
    topic_seq: u64,
    /// Number of the newest line, 0 when there is none.
    last_seq: u64,
    /// Lines after `since_seq` were already dropped from the buffer.
    truncated: bool,
    /// Lines, oldest first.
    lines: Vec<LineView>,
    /// Gaps, oldest first.
    gaps: Vec<GapView>,
}

impl ConsoleView {
    fn new(epoch: &str, topic: String, snapshot: Snapshot) -> Self {
        Self {
            epoch: epoch.to_owned(),
            topic,
            topic_seq: snapshot.topic_seq,
            last_seq: snapshot.last_seq,
            truncated: snapshot.truncated,
            lines: snapshot
                .lines
                .into_iter()
                .map(|l| LineView {
                    seq: l.seq,
                    at: l.line.at,
                    stream: serde_json::to_value(l.line.stream)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    text: l.line.text,
                })
                .collect(),
            gaps: snapshot
                .gaps
                .into_iter()
                .map(|g| GapView {
                    after_seq: g.after_seq,
                    lost: g.lost,
                })
                .collect(),
        }
    }
}

/// Recent console output of the server: the lines after `since_seq` that are still in
/// memory. Needs `server.console.read`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/console",
    operation_id = "servers_console_read",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), ReadQuery),
    responses(
        (status = 200, description = "The buffer", body = ConsoleView),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn read(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<ReadQuery>,
) -> Result<Json<ConsoleView>, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, READ).await?;
    let step = console::console_step(servers, &row, query.step.as_deref()).await?;
    let snapshot =
        servers
            .console
            .step_snapshot(&state.events, &row.id, step.as_deref(), query.since_seq);
    Ok(Json(ConsoleView::new(
        state.events.epoch(),
        console::step_topic(&row.id, step.as_deref())
            .key()
            .to_owned(),
        snapshot,
    )))
}

/// A line for the console input.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct InputBody {
    /// One line of at most 1 KiB, without line breaks or control characters.
    line: String,
    /// Launch step key whose console input gets the line; without it, the primary step.
    #[serde(default)]
    step: Option<String>,
}

/// A queued console input.
#[derive(Debug, Serialize, ToSchema)]
struct InputAccepted {
    /// The activity that carries it to the host.
    activity_id: String,
}

/// Send a line to the game's console input, or to another launch step's with `step`. The line
/// is audited with values that look like passwords or tokens redacted. Needs
/// `server.console.write`; the server must be running on a connected host. Input for another
/// step is 409 `unsupported_on_host` when the host's Woven cannot route it.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/console",
    operation_id = "servers_console_input",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = InputBody,
    responses(
        (status = 202, description = "Queued for the host", body = InputAccepted),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn input(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<InputBody>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let step = console::console_step(servers, &row, body.step.as_deref()).await?;
    let activity = console::send_step_input(
        &state,
        servers,
        &authz,
        &row,
        step.as_deref(),
        &body.line,
        ip.addr,
    )
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(InputAccepted {
            activity_id: activity.id,
        }),
    )
        .into_response())
}

/// An RCON command.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct RconBody {
    /// One line of at most 1 KiB, without line breaks or control characters.
    command: String,
}

/// The game's reply to an RCON command.
#[derive(Debug, Serialize, ToSchema)]
struct RconView {
    /// The activity that carried the command.
    activity_id: String,
    /// The reply, untrusted and cleaned of control characters; render it as text.
    output: String,
    /// The reply was longer than 64 KiB and was cut.
    truncated: bool,
}

/// Run a command over the game's RCON and return the reply. Woven connects to the RCON port
/// on the host's loopback interface with the server's RCON password. The command is audited
/// with values that look like passwords or tokens redacted. Needs `server.console.write`; the
/// server must be running on a connected host. 502 when the game refused or failed the
/// command (`rcon_auth_failed`, `rcon_unreachable`, `rcon_not_configured`, ...), 504 when no
/// reply came in time.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/rcon",
    operation_id = "servers_rcon",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = RconBody,
    responses(
        (status = 200, description = "The reply", body = RconView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
        (status = 502, description = "The command failed on the host", body = ApiErrorBody),
        (status = 504, description = "No reply in time", body = ApiErrorBody),
    ),
)]
async fn rcon(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<RconBody>,
) -> Result<Json<RconView>, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, WRITE).await?;
    let outcome = console::run_rcon(&state, servers, &authz, &row, &body.command, ip.addr).await?;
    Ok(Json(RconView {
        activity_id: outcome.activity_id,
        output: outcome.text,
        truncated: outcome.truncated,
    }))
}
