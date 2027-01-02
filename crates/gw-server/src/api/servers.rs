//! Game servers under `/api/v1/servers`: create, list, read, change, delete, actions,
//! write-only passwords, favorites, ownership and the effective configuration.
//!
//! Every route needs a verb on the server (or its host, or globally): `server.view` to read,
//! `server.edit` to change settings, passwords, install, update and roll back, `server.start`,
//! `server.stop` (both for restart) and `server.delete`. Callers who cannot see a server get
//! 404. Creating needs `server.create` granted on the host, or held globally with `host.view`
//! on the host. Actions answer 202 with the id of the activity that carries them out.
//! `GET` returns the version as an `ETag`; `PATCH` needs it back as `If-Match` or
//! `expected_version`, answers 412 `version_conflict` with the current server when it is
//! stale and 428 when neither is sent. Passwords are never returned.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use gw_db::repo::game_servers::{
    ACTUAL_STATES, GameServerQuery, GameServerRepo, GameServerRow, GameServerSort,
    SqlGameServerRepo,
};
use gw_gamedef::{Placeholder, TextRule, ValueSpec};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::list::{ListDoc, ListPage, ListQuery, ListSpec, SortDir};
use super::openapi::{ApiErrorBody, BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use super::permission_summary::PermissionSummary;
use super::profiles::IssueView;
use crate::app::AppState;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::auth::tokens::require_session;
use crate::catalog::profiles::ProfileRules;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};
use crate::servers::ServerService;
use crate::servers::create::CreateRequest;
use crate::servers::limits::ServerLimits;
use crate::servers::ownership::ServerTransfer;
use crate::servers::required_values::field_of;
use crate::servers::service::{
    DeleteOutcome, PasswordChange, PasswordKind, PatchOutcome, ServerAction, ServerPatch,
    clean_name, scope_of,
};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    list,
    create,
    get_one,
    patch,
    delete,
    install,
    update,
    rollback,
    start,
    stop,
    restart,
    kill,
    set_secret,
    reveal_secret,
    favorite,
    unfavorite,
    transfer_owner,
    effective_config,
    permissions
))]
pub(super) struct Doc;

const VIEW: &[Verb] = &[Verb::ServerView];
pub(super) const EDIT: &[Verb] = &[Verb::ServerEdit];

/// Routes of the game servers.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/servers", list, Policy::Scoped(VIEW))
        .post("/v1/servers", create, Policy::Scoped(&[Verb::ServerCreate]))
        .get("/v1/servers/{id}", get_one, Policy::Scoped(VIEW))
        .patch("/v1/servers/{id}", patch, Policy::Scoped(EDIT))
        .delete(
            "/v1/servers/{id}",
            delete,
            Policy::Scoped(&[Verb::ServerDelete]),
        )
        .post("/v1/servers/{id}/install", install, Policy::Scoped(EDIT))
        .post("/v1/servers/{id}/update", update, Policy::Scoped(EDIT))
        .post("/v1/servers/{id}/rollback", rollback, Policy::Scoped(EDIT))
        .post(
            "/v1/servers/{id}/start",
            start,
            Policy::Scoped(&[Verb::ServerStart]),
        )
        .post(
            "/v1/servers/{id}/stop",
            stop,
            Policy::Scoped(&[Verb::ServerStop]),
        )
        .post(
            "/v1/servers/{id}/restart",
            restart,
            Policy::Scoped(&[Verb::ServerStart, Verb::ServerStop]),
        )
        .post(
            "/v1/servers/{id}/kill",
            kill,
            Policy::Scoped(&[Verb::ServerStop]),
        )
        .put(
            "/v1/servers/{id}/secrets/{kind}",
            set_secret,
            Policy::Scoped(EDIT),
        )
        .post(
            "/v1/servers/{id}/secrets/{kind}/reveal",
            reveal_secret,
            Policy::Scoped(EDIT),
        )
        .post("/v1/servers/{id}/favorite", favorite, Policy::Scoped(VIEW))
        .delete(
            "/v1/servers/{id}/favorite",
            unfavorite,
            Policy::Scoped(VIEW),
        )
        .post(
            "/v1/servers/{id}/owner",
            transfer_owner,
            Policy::Scoped(VIEW),
        )
        .get(
            "/v1/servers/{id}/effective-config",
            effective_config,
            Policy::Scoped(VIEW),
        )
        .get(
            "/v1/servers/{id}/permissions",
            permissions,
            Policy::Scoped(VIEW),
        )
}

struct ServerList;

impl ListSpec for ServerList {
    const SORT_FIELDS: &'static [&'static str] = &["name", "created_at", "updated_at", "state"];
    const DEFAULT_SORT: &'static str = "name";
    const FILTER_KEYS: &'static [&'static str] =
        &["game_id", "host_id", "state", "owned", "favorite"];
}

/// Ports of a server; null while unassigned.
#[derive(Debug, Serialize, ToSchema)]
pub struct PortsView {
    /// Game port.
    #[schema(required = true)]
    game: Option<i64>,
    /// Peer port.
    #[schema(required = true)]
    peer: Option<i64>,
    /// Query port.
    #[schema(required = true)]
    query: Option<i64>,
    /// RCON port.
    #[schema(required = true)]
    rcon: Option<i64>,
}

/// A game server. Passwords are never included; only whether each is set.
#[derive(Debug, Serialize, ToSchema)]
#[allow(clippy::struct_excessive_bools)] // independent flags, exposed as is
pub struct ServerView {
    /// Server id.
    id: String,
    /// Name.
    name: String,
    /// The owning account; null once that account is gone.
    #[schema(required = true)]
    owner_id: Option<String>,
    /// The host it runs on.
    host_id: String,
    /// The game it runs.
    game_id: String,
    /// Its own override profile.
    override_profile_id: String,
    /// The shared profile it inherits from.
    #[schema(required = true)]
    shared_profile_id: Option<String>,
    /// `running` or `stopped`: what the server should be. A running server is started again
    /// after its host reboots.
    desired_state: String,
    /// Last state the host reported: `not_installed`, `installing`, `stopped`, `starting`,
    /// `running`, `stopping`, `updating`, `crashed` or `failed`.
    actual_state: String,
    /// Why it is in that state, such as `crash`, `host_reboot` or `user`.
    #[schema(required = true)]
    state_reason: Option<String>,
    /// When the actual state last changed.
    #[schema(required = true)]
    state_changed_at: Option<String>,
    /// Installed build or version.
    build_version: String,
    /// The build or version an update installs: of the current file for the system of the host,
    /// or the newest one of a Steam game. Null while there is none and in lists; filled in by the
    /// answers about one server.
    #[schema(required = true)]
    available_version: Option<String>,
    /// Revision of the configuration the host should have.
    config_revision: i64,
    /// Ports.
    ports: PortsView,
    /// Whether a join password is set.
    password_set: bool,
    /// Whether an admin password is set.
    admin_password_set: bool,
    /// Whether an RCON password is set.
    rcon_password_set: bool,
    /// Whether a token of the company behind the game is set.
    game_token_set: bool,
    /// The passwords Gameweaver made up, which can be shown again: `password`,
    /// `admin_password` or `rcon_password`. Filled in by the answers about one server; empty in
    /// lists.
    generated_passwords: Vec<&'static str>,
    /// What the game needs to start and the server lacks: a kind of secret, `max_players`,
    /// `memory_min_mb` or `memory_max_mb`. Filled in by the answers about one server; empty in
    /// lists.
    missing_values: Vec<&'static str>,
    /// The named values of the game that nobody chose and it does not start without. Filled in by
    /// the answers about one server; empty in lists.
    missing_variables: Vec<VariableView>,
    /// What the game says about its passwords, token and limits. Holds `game_token` when the game
    /// takes one. Filled in by the answers about one server; empty in lists.
    value_help: Vec<ValueHelp>,
    /// Launch steps that are down while the primary step runs, in start order. Filled in by
    /// the answers about one server; empty in lists.
    degraded_steps: Vec<String>,
    /// The license agreement of the game. While `eula_accepted_at` is null the server is neither
    /// installed, updated nor started. Null when the game has none and in lists; filled in by the
    /// answers about one server.
    #[schema(required = true)]
    license: Option<LicenseView>,
    /// Hidden from lists of users without a grant on it.
    is_private: bool,
    /// When the game's EULA was accepted.
    #[schema(required = true)]
    eula_accepted_at: Option<String>,
    /// Who accepted it.
    #[schema(required = true)]
    eula_accepted_by: Option<String>,
    /// Player limit; null while not set.
    #[schema(required = true)]
    max_players: Option<i64>,
    /// Minimum memory in megabytes; null while not set.
    #[schema(required = true)]
    memory_min_mb: Option<i64>,
    /// Maximum memory in megabytes; null while not set.
    #[schema(required = true)]
    memory_max_mb: Option<i64>,
    /// The server is being deleted.
    deleting: bool,
    /// The caller marked it as a favorite.
    favorite: bool,
    /// Version for `If-Match`; also the `ETag` of the server.
    version: i64,
    /// Creation time.
    created_at: String,
    /// Last change of its settings or desired state.
    updated_at: String,
}

/// The license agreement of a game.
#[derive(Debug, Serialize, ToSchema)]
pub struct LicenseView {
    /// Where it is published, when the game says so.
    #[schema(required = true)]
    url: Option<String>,
}

/// A named value of the game.
#[derive(Debug, Serialize, ToSchema)]
pub struct VariableView {
    /// Its name in the definition.
    name: String,
    /// What to call it.
    label: String,
}

/// The text a game takes as a name or password.
#[derive(Debug, Serialize, ToSchema)]
pub struct TextRuleView {
    /// Most characters.
    #[schema(required = true)]
    max_length: Option<u16>,
    /// When set, only the letters A to Z, digits and these characters.
    #[schema(required = true)]
    letters_digits_and: Option<String>,
    /// Characters it does not take.
    #[schema(required = true)]
    without: Option<String>,
    /// The rule in words.
    text: String,
}

impl TextRuleView {
    pub(super) fn new(rule: TextRule) -> Self {
        Self {
            text: rule.to_string(),
            max_length: rule.max_length,
            letters_digits_and: rule.letters_digits_and,
            without: rule.without,
        }
    }
}

/// What the game says about one value of a server.
#[derive(Debug, Serialize, ToSchema)]
pub struct ValueHelp {
    /// `server_name`, `password`, `admin_password`, `rcon_password`, `game_token`,
    /// `max_players`, `memory_min_mb` or `memory_max_mb`.
    name: &'static str,
    /// What the company behind the game calls it.
    #[schema(required = true)]
    label: Option<String>,
    /// The game does not start without it.
    required: bool,
    /// The limit the game gets while none is set.
    #[schema(required = true)]
    default: Option<u32>,
    /// What it is for and where to get it.
    #[schema(required = true)]
    help: Option<String>,
    /// The official page about it, an `https` address.
    #[schema(required = true)]
    url: Option<String>,
    /// The text the game takes; without one, whatever Gameweaver takes.
    #[schema(required = true)]
    rule: Option<TextRuleView>,
}

impl ValueHelp {
    pub(super) fn new((value, spec): (Placeholder, ValueSpec)) -> Self {
        Self {
            name: field_of(value),
            label: spec.label,
            required: spec.required,
            default: spec.default,
            help: spec.help,
            url: spec.url,
            rule: spec.rule.map(TextRuleView::new),
        }
    }
}

impl ServerView {
    fn new(row: GameServerRow, favorite: bool) -> Self {
        Self {
            ports: PortsView {
                game: row.game_port,
                peer: row.peer_port,
                query: row.query_port,
                rcon: row.rcon_port,
            },
            password_set: row.password_secret_id.is_some(),
            admin_password_set: row.admin_password_secret_id.is_some(),
            rcon_password_set: row.rcon_password_secret_id.is_some(),
            game_token_set: row.game_token_secret_id.is_some(),
            deleting: row.delete_requested_at.is_some(),
            generated_passwords: Vec::new(),
            missing_values: Vec::new(),
            missing_variables: Vec::new(),
            value_help: Vec::new(),
            degraded_steps: Vec::new(),
            license: None,
            favorite,
            id: row.id,
            name: row.name,
            owner_id: row.owner_id,
            host_id: row.host_id,
            game_id: row.game_id,
            override_profile_id: row.override_profile_id,
            shared_profile_id: row.shared_profile_id,
            desired_state: row.desired_state,
            actual_state: row.actual_state,
            state_reason: row.state_reason,
            state_changed_at: row.state_changed_at,
            build_version: row.build_version,
            available_version: None,
            config_revision: row.config_revision,
            is_private: row.is_private,
            eula_accepted_at: row.eula_accepted_at,
            eula_accepted_by: row.eula_accepted_by,
            max_players: row.max_players,
            memory_min_mb: row.memory_min_mb,
            memory_max_mb: row.memory_max_mb,
            version: row.version,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

fn etag(version: i64) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{version}\"")).unwrap_or(HeaderValue::from_static("\"0\""))
}

async fn is_favorite(state: &AppState, authz: &Authz, id: &str) -> Result<bool, ApiError> {
    Ok(state.servers()?.favorites_of(authz).await?.contains(id))
}

pub(super) async fn with_etag(
    state: &AppState,
    authz: &Authz,
    status: StatusCode,
    row: GameServerRow,
) -> Result<Response, ApiError> {
    let version = row.version;
    let favorite = is_favorite(state, authz, &row.id).await?;
    let degraded = SqlGameServerRepo::new(state.db()?.clone())
        .degraded_steps(&row.id)
        .await
        .map_err(ApiError::internal)?;
    let servers = state.servers()?;
    let needs = servers.value_needs(&row).await?;
    let generated = servers.generated_passwords(&row).await?;
    let available = servers.available_version(&row).await?;
    let license = servers.license(&row).await?;
    let mut view = ServerView::new(row, favorite);
    view.available_version = available;
    view.degraded_steps = degraded;
    view.license = license.map(|license| LicenseView { url: license.url });
    view.missing_values = needs.missing.into_iter().map(field_of).collect();
    view.missing_variables = needs
        .missing_variables
        .into_iter()
        .map(|variable| VariableView {
            name: variable.name,
            label: variable.label,
        })
        .collect();
    view.value_help = needs.told.into_iter().map(ValueHelp::new).collect();
    view.generated_passwords = generated.into_iter().map(PasswordKind::as_str).collect();
    let mut response = (status, Json(view)).into_response();
    response.headers_mut().insert(ETAG, etag(version));
    Ok(response)
}

/// Body of the 412 `version_conflict` answer.
#[derive(Debug, Serialize, ToSchema)]
pub struct ServerConflict {
    /// `version_conflict`.
    code: &'static str,
    /// What happened.
    message: &'static str,
    /// The server as it is now.
    current: ServerView,
}

pub(super) async fn stale(
    state: &AppState,
    authz: &Authz,
    current: GameServerRow,
) -> Result<Response, ApiError> {
    let version = current.version;
    let favorite = is_favorite(state, authz, &current.id).await?;
    let mut response = (
        StatusCode::PRECONDITION_FAILED,
        Json(ServerConflict {
            code: "version_conflict",
            message: "the server changed since it was read; the current server is attached",
            current: ServerView::new(current, favorite),
        }),
    )
        .into_response();
    response.headers_mut().insert(ETAG, etag(version));
    Ok(response)
}

/// The actual states named by `filter[state]`, at most one entry per known state.
fn state_list(value: &str) -> Result<Vec<String>, ApiError> {
    let states: Vec<&str> = value.split(',').collect();
    if states.len() > ACTUAL_STATES.len() || !states.iter().all(|s| ACTUAL_STATES.contains(s)) {
        return Err(ApiError::Validation(format!(
            "filter[state]: must be one or more of {}, separated by commas",
            ACTUAL_STATES.join(", ")
        )));
    }
    Ok(states.into_iter().map(str::to_owned).collect())
}

/// Game servers the caller can see.
///
/// Filters: `filter[game_id]`, `filter[host_id]`, `filter[state]` (the actual state, or several
/// separated by commas), `filter[owned]=true` (servers the caller owns) and `filter[favorite]=true` (the caller's
/// favorites). `q` matches the name. Sort by `name` (default), `created_at`, `updated_at`
/// or `state`. Private servers appear only to callers with a grant on them or their host.
#[utoipa::path(
    get,
    path = "/api/v1/servers",
    operation_id = "servers_list",
    tag = "servers",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of servers", body = ListPage<ServerView>),
        BadRequest,
        Unauthorized,
    ),
)]
async fn list(
    State(state): State<AppState>,
    authz: Authz,
    query: ListQuery<ServerList>,
) -> Result<Json<ListPage<ServerView>>, ApiError> {
    let params = query.into_params();
    let flag = |key: &str| -> Result<bool, ApiError> {
        match params.filters.get(key).map(String::as_str) {
            None | Some("false") => Ok(false),
            Some("true") => Ok(true),
            Some(_) => Err(ApiError::Validation(format!(
                "filter[{key}]: must be true or false"
            ))),
        }
    };
    let (owned, favorite) = (flag("owned")?, flag("favorite")?);
    let actual_states: Vec<String> = match params.filters.get("state") {
        Some(value) => state_list(value)?,
        None => Vec::new(),
    };
    let account = authz.account_id().map(str::to_owned);
    let query = GameServerQuery {
        q: params.q.clone(),
        game_id: params.filters.get("game_id").cloned(),
        host_id: params.filters.get("host_id").cloned(),
        actual_states,
        owner_id: if owned {
            Some(account.clone().unwrap_or_default())
        } else {
            None
        },
        favorite_of: if favorite {
            Some(account.unwrap_or_default())
        } else {
            None
        },
        sort: match params.sort {
            "created_at" => GameServerSort::CreatedAt,
            "updated_at" => GameServerSort::UpdatedAt,
            "state" => GameServerSort::State,
            _ => GameServerSort::Name,
        },
        descending: params.dir == SortDir::Desc,
    };
    let servers = state.servers()?;
    let favorites: BTreeSet<String> = servers.favorites_of(&authz).await?;
    let visible = servers.visible(&authz, &query).await?;
    let total = visible.len() as u64;
    let page = visible
        .into_iter()
        .skip(usize::try_from(params.offset()).unwrap_or(usize::MAX))
        .take(usize::try_from(params.limit()).unwrap_or(usize::MAX))
        .map(|row| {
            let favorite = favorites.contains(&row.id);
            ServerView::new(row, favorite)
        })
        .collect();
    Ok(Json(params.page_of(page, total)))
}

/// A server to create.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CreateServer {
    /// Name, 1 to 64 characters.
    name: String,
    /// The host it goes on.
    host_id: String,
    /// The game it runs; it must support the host's operating system.
    game_id: String,
    /// A shared profile of the game to inherit from.
    #[serde(default)]
    shared_profile_id: Option<String>,
    /// Hide it from lists of users without a grant on it.
    #[serde(default)]
    is_private: bool,
    /// The creator accepts the game's EULA.
    #[serde(default)]
    eula_accepted: bool,
    /// Player limit, 1 to 100000; required when the game's definition uses it.
    #[serde(default)]
    max_players: Option<i64>,
    /// Minimum memory in megabytes, 64 to 1048576; required when the definition uses it.
    #[serde(default)]
    memory_min_mb: Option<i64>,
    /// Maximum memory in megabytes, 64 to 1048576, not above the host's memory; required
    /// when the definition uses it.
    #[serde(default)]
    memory_max_mb: Option<i64>,
    /// Join password, write-only.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    password: Option<SecretString>,
    /// Admin password, write-only.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    admin_password: Option<SecretString>,
    /// RCON password, write-only; a random one is generated when absent.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    rcon_password: Option<SecretString>,
    /// Token of the company behind the game, write-only; only for a game that takes one.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    game_token: Option<SecretString>,
    /// Values of the game's variables by name; the required ones have to be here unless the
    /// shared profile sets them. They are not secret and become part of the override.
    #[serde(default)]
    variables: std::collections::BTreeMap<String, String>,
}

/// A queued create.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreateAccepted {
    /// The new server.
    server: ServerView,
    /// The install activity.
    activity_id: String,
}

/// Create a server and queue its install. Needs `server.create` granted on the host, or held
/// globally together with `host.view` on the host. The caller owns the server. An
/// `Idempotency-Key` header is passed to the create hooks.
#[utoipa::path(
    post,
    path = "/api/v1/servers",
    operation_id = "servers_create",
    tag = "servers",
    security(("session_cookie" = [])),
    request_body = CreateServer,
    params(("Idempotency-Key" = Option<String>, Header, description = "Repeats of a request with the same key answer with the first result")),
    responses(
        (status = 202, description = "The server, with its install activity", body = CreateAccepted),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn create(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    headers: HeaderMap,
    JsonBody(body): JsonBody<CreateServer>,
) -> Result<Response, ApiError> {
    let key = match headers.get("idempotency-key") {
        Some(value) => {
            let text = value
                .to_str()
                .ok()
                .map(str::trim)
                .filter(|t| {
                    !t.is_empty() && t.len() <= 128 && t.bytes().all(|b| b.is_ascii_graphic())
                })
                .ok_or_else(|| {
                    ApiError::Validation(
                        "Idempotency-Key: 1 to 128 visible ASCII characters".into(),
                    )
                })?;
            Some(text.to_owned())
        }
        None => None,
    };
    let request = CreateRequest {
        name: clean_name(&body.name)?,
        host_id: body.host_id,
        game_id: body.game_id,
        shared_profile_id: body.shared_profile_id,
        is_private: body.is_private,
        eula_accepted: body.eula_accepted,
        limits: ServerLimits {
            max_players: body.max_players,
            memory_min_mb: body.memory_min_mb,
            memory_max_mb: body.memory_max_mb,
        },
        variables: body.variables,
    };
    let passwords = [
        (PasswordKind::Password, body.password),
        (PasswordKind::AdminPassword, body.admin_password),
        (PasswordKind::RconPassword, body.rcon_password),
        (PasswordKind::GameToken, body.game_token),
    ]
    .into_iter()
    .filter_map(|(kind, value)| value.map(|v| (kind, v)))
    .collect();
    let outcome = state
        .servers()?
        .create(&authz, request, passwords, key, ip.addr)
        .await?;
    let favorite = is_favorite(&state, &authz, &outcome.server.id).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(CreateAccepted {
            server: ServerView::new(outcome.server, favorite),
            activity_id: outcome.activity_id,
        }),
    )
        .into_response())
}

/// One server. The `ETag` header holds its version. Needs `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}",
    operation_id = "servers_get",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The server", body = ServerView),
        Unauthorized,
        NotFound,
    ),
)]
async fn get_one(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let row = state.servers()?.authorized(&authz, &id, VIEW).await?;
    with_etag(&state, &authz, StatusCode::OK, row).await
}

#[allow(clippy::option_option)] // absent keeps the shared profile, null removes it
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Settings to change; absent fields stay.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct PatchServer {
    /// New name.
    #[serde(default)]
    name: Option<String>,
    /// New shared profile of the server's game; null removes it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, nullable)]
    #[allow(clippy::option_option)]
    shared_profile_id: Option<Option<String>>,
    /// New override overlay of the server, replacing the old one; see
    /// `docs/dev/game-definitions.md`.
    #[serde(default, rename = "override")]
    #[schema(value_type = Option<Object>)]
    override_document: Option<Value>,
    /// New private flag.
    #[serde(default)]
    is_private: Option<bool>,
    /// `true` accepts the game's EULA.
    #[serde(default)]
    eula_accepted: Option<bool>,
    /// New player limit, 1 to 100000; null clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>, nullable)]
    #[allow(clippy::option_option)]
    max_players: Option<Option<i64>>,
    /// New minimum memory in megabytes, 64 to 1048576; null clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>, nullable)]
    #[allow(clippy::option_option)]
    memory_min_mb: Option<Option<i64>>,
    /// New maximum memory in megabytes, 64 to 1048576, not above the host's memory; null clears
    /// it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>, nullable)]
    #[allow(clippy::option_option)]
    memory_max_mb: Option<Option<i64>>,
    /// The version the change is based on, when no `If-Match` header is sent.
    #[serde(default)]
    expected_version: Option<i64>,
}

/// The version named by `If-Match`, which carries the `ETag` of the server.
fn if_match(headers: &HeaderMap) -> Result<Option<i64>, ApiError> {
    let Some(value) = headers.get(IF_MATCH) else {
        return Ok(None);
    };
    let bad = || ApiError::Validation("If-Match: send the ETag of the server".into());
    let text = value.to_str().map_err(|_| bad())?.trim();
    let text = text.strip_prefix("W/").unwrap_or(text);
    text.trim_matches('"').parse().map(Some).map_err(|_| bad())
}

pub(super) fn expected_version(headers: &HeaderMap, body: Option<i64>) -> Result<i64, ApiError> {
    match (if_match(headers)?, body) {
        (Some(a), Some(b)) if a != b => Err(ApiError::Validation(
            "If-Match and expected_version name different versions".into(),
        )),
        (Some(version), _) | (None, Some(version)) => Ok(version),
        (None, None) => Err(ApiError::Coded {
            status: StatusCode::PRECONDITION_REQUIRED,
            code: "precondition_required",
            message: "send the server's version as If-Match or expected_version".into(),
        }),
    }
}

/// Change a server's settings. Send the version you read as `If-Match` or
/// `expected_version`. Ports change through the port routes. Needs `server.edit`; an override
/// with free-form extra arguments or new resources also needs `settings.manage`.
#[utoipa::path(
    patch,
    path = "/api/v1/servers/{id}",
    operation_id = "servers_patch",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = PatchServer,
    responses(
        (status = 200, description = "The server after the change", body = ServerView),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        (status = 412, description = "The server changed since the given version (`version_conflict`)", body = ServerConflict),
        (status = 428, description = "Neither `If-Match` nor `expected_version` was sent (`precondition_required`)", body = ApiErrorBody),
    ),
)]
async fn patch(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    headers: HeaderMap,
    JsonBody(body): JsonBody<PatchServer>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, EDIT).await?;
    let expected = expected_version(&headers, body.expected_version)?;
    if body.name.is_none()
        && body.shared_profile_id.is_none()
        && body.override_document.is_none()
        && body.is_private.is_none()
        && body.eula_accepted.is_none()
        && body.max_players.is_none()
        && body.memory_min_mb.is_none()
        && body.memory_max_mb.is_none()
    {
        return Err(ApiError::Validation(
            "send at least one of name, shared_profile_id, override, is_private, eula_accepted, max_players, memory_min_mb and memory_max_mb"
                .into(),
        ));
    }
    let rules = ProfileRules::from_settings(state.settings()?)?;
    let change = ServerPatch {
        name: body.name,
        shared_profile_id: body.shared_profile_id,
        override_document: body.override_document,
        is_private: body.is_private,
        eula_accepted: body.eula_accepted,
        max_players: body.max_players,
        memory_min_mb: body.memory_min_mb,
        memory_max_mb: body.memory_max_mb,
    };
    match servers
        .update(&authz, &row, change, expected, rules, ip.addr)
        .await?
    {
        PatchOutcome::Saved(row) => with_etag(&state, &authz, StatusCode::OK, row).await,
        PatchOutcome::Stale(current) => stale(&state, &authz, current).await,
    }
}

/// Options of a delete.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct DeleteQuery {
    /// Also delete the server's backups; they are kept by default.
    #[serde(default)]
    delete_backups: bool,
}

/// A queued action.
#[derive(Debug, Serialize, ToSchema)]
pub struct ActionAccepted {
    /// The activity that carries it out.
    activity_id: String,
}

fn accepted(activity_id: String) -> Response {
    (StatusCode::ACCEPTED, Json(ActionAccepted { activity_id })).into_response()
}

/// Delete a server: it is stopped and uninstalled on its host, then removed. Backups are kept
/// unless `delete_backups=true`. A server on a disabled host is removed at once (204).
/// Needs `server.delete`.
#[utoipa::path(
    delete,
    path = "/api/v1/servers/{id}",
    operation_id = "servers_delete",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), DeleteQuery),
    responses(
        (status = 202, description = "The uninstall activity; the server goes when it succeeds", body = ActionAccepted),
        (status = 204, description = "The server is removed"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn delete(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers
        .authorized(&authz, &id, &[Verb::ServerDelete])
        .await?;
    match servers
        .delete(&authz, &row, query.delete_backups, ip.addr)
        .await?
    {
        DeleteOutcome::Pending { activity_id } => Ok(accepted(activity_id)),
        DeleteOutcome::Removed => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn run(
    state: &AppState,
    authz: &Authz,
    id: &str,
    action: ServerAction,
    ip: ClientIp,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(authz, id, VIEW).await?;
    let activity = servers.act(authz, &row, action, ip.addr).await?;
    Ok(accepted(activity.id))
}

/// Install the game files. Needs `server.edit`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/install",
    operation_id = "servers_install",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The install activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn install(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    run(&state, &authz, &id, ServerAction::Install, ip).await
}

/// Options of an update.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct UpdateQuery {
    /// Verify existing files while updating.
    #[serde(default)]
    validate: bool,
}

/// Update the game files. Needs `server.edit`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/update",
    operation_id = "servers_update",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id"), UpdateQuery),
    responses(
        (status = 202, description = "The update activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn update(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    Query(query): Query<UpdateQuery>,
) -> Result<Response, ApiError> {
    let action = ServerAction::Update {
        validate: query.validate,
    };
    run(&state, &authz, &id, action, ip).await
}

/// Put back the files the last install or update of a manual game replaced; the server must
/// be stopped. Needs `server.edit`. 409 `rollback_unsupported` for a Steam game.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/rollback",
    operation_id = "servers_rollback",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The rollback activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn rollback(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    run(&state, &authz, &id, ServerAction::Rollback, ip).await
}

/// Start the server; it should run from now on, also after its host reboots. Needs
/// `server.start`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/start",
    operation_id = "servers_start",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The start activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn start(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    run(&state, &authz, &id, ServerAction::Start, ip).await
}

/// Stop the server gracefully; it should not run. Needs `server.stop`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/stop",
    operation_id = "servers_stop",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The stop activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn stop(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    run(&state, &authz, &id, ServerAction::Stop, ip).await
}

/// Stop and start the server; it should run. Needs `server.start` and `server.stop`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/restart",
    operation_id = "servers_restart",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The restart activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn restart(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    run(&state, &authz, &id, ServerAction::Restart, ip).await
}

/// Kill the server's processes at once; it should not run. A kill cannot be canceled once
/// queued. Needs `server.stop`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/kill",
    operation_id = "servers_kill",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 202, description = "The kill activity", body = ActionAccepted),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn kill(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    run(&state, &authz, &id, ServerAction::Kill, ip).await
}

/// What to do with a password.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct SecretBody {
    /// The password, 1 to 128 characters without control characters and not starting with
    /// `-` or `@`, or the token, up to 1024 bytes without spaces; null clears it.
    #[schema(value_type = Option<String>)]
    value: Option<SecretString>,
    /// Make a random password up instead; `value` stays out.
    #[serde(default)]
    generate: bool,
}

/// Set, generate or clear a secret of the server: `password`, `admin_password`,
/// `rcon_password` or `game_token`, which cannot be generated. The value is sealed. 400 when the
/// game needs a secret that would be cleared. Needs `server.edit`.
#[utoipa::path(
    put,
    path = "/api/v1/servers/{id}/secrets/{kind}",
    operation_id = "servers_set_secret",
    tag = "servers",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("kind" = String, Path, description = "`password`, `admin_password`, `rcon_password` or `game_token`"),
    ),
    request_body = SecretBody,
    responses(
        (status = 204, description = "Saved"),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn set_secret(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, kind)): Path<(String, String)>,
    JsonBody(body): JsonBody<SecretBody>,
) -> Result<StatusCode, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, EDIT).await?;
    let kind = password_kind(&kind)?;
    let change = match (body.value, body.generate) {
        (Some(_), true) => {
            return Err(ApiError::Validation(
                "generate: leave value out to generate a password".into(),
            ));
        }
        (None, true) => PasswordChange::Generate,
        (Some(value), false) => PasswordChange::Set(value),
        (None, false) => PasswordChange::Clear,
    };
    servers
        .set_password(&authz, &row, kind, change, ip.addr)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A generated password.
#[derive(Serialize, ToSchema)]
struct RevealedSecret {
    /// The password.
    value: String,
}

/// Show a password that Gameweaver generated for the server. 409 `password_not_shown` for one
/// that a person set, which is never shown, and for one that is not set. Needs `server.edit`, a
/// browser session and, with a second factor, a fresh verification (`auth.stepup.secrets`). The
/// audit log records who looked, without the value.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/secrets/{kind}/reveal",
    operation_id = "servers_reveal_secret",
    tag = "servers",
    security(("session_cookie" = [])),
    params(
        ("id" = String, Path, description = "Server id"),
        ("kind" = String, Path, description = "`password`, `admin_password`, `rcon_password` or `game_token`"),
    ),
    responses(
        (status = 200, description = "The password", body = RevealedSecret),
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn reveal_secret(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path((id, kind)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, EDIT).await?;
    let kind = password_kind(&kind)?;
    require_session(&authz)?;
    require_fresh_mfa(&state, &authz, OperationGroup::Secrets).await?;
    let value = servers.reveal_password(&authz, &row, kind, ip.addr).await?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(RevealedSecret {
            value: value.expose_secret().to_owned(),
        }),
    )
        .into_response())
}

fn password_kind(text: &str) -> Result<PasswordKind, ApiError> {
    PasswordKind::parse(text).ok_or_else(|| {
        ApiError::not_found(
            "no such secret; use password, admin_password, rcon_password or game_token",
        )
    })
}

/// Mark the server as a favorite of the caller. Needs `server.view`.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/favorite",
    operation_id = "servers_favorite",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 204, description = "Marked"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn favorite(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, VIEW).await?;
    servers.set_favorite(&authz, &row, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove the server from the caller's favorites. Needs `server.view`.
#[utoipa::path(
    delete,
    path = "/api/v1/servers/{id}/favorite",
    operation_id = "servers_unfavorite",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 204, description = "Unmarked"),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn unfavorite(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, VIEW).await?;
    servers.set_favorite(&authz, &row, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The new owner.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NewOwner {
    /// A user account.
    user_id: String,
}

/// Transfer ownership of the server. Only its owner or an Admin may; the new owner gets the
/// Admin level on it and the previous owner loses theirs. What the server cost moves along
/// when `currency.transfer_moves_cost` is on. Naming the current owner changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/servers/{id}/owner",
    operation_id = "servers_transfer_owner",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    request_body = NewOwner,
    responses(
        (status = 204, description = "Transferred"),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
        Conflict,
    ),
)]
async fn transfer_owner(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<NewOwner>,
) -> Result<StatusCode, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, VIEW).await?;
    ServerTransfer::check(&state, &authz, row, &body.user_id, ip.addr)
        .await?
        .commit()
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The effective configuration of a server.
#[derive(Debug, Serialize, ToSchema)]
pub struct EffectiveConfigView {
    /// The server.
    server_id: String,
    /// Its game.
    game_id: String,
    /// The shared profile applied, if any.
    #[schema(required = true)]
    shared_profile_id: Option<String>,
    /// The resolved definition with a `provenance` of `game_default`, `shared_profile` or
    /// `server_override` on every resource, item, launch option and the stall timeout.
    /// Values are templates; passwords stay as `{{gw.password}}` style placeholders.
    #[schema(value_type = Object)]
    resolved: Value,
    /// Problems with the overlays or the resolved definition; empty when it is valid.
    issues: Vec<IssueView>,
    /// Config items that stand in each other's way, so the next config apply may refuse one of
    /// them, or that are never written. Unlike an issue they stop nothing.
    warnings: Vec<IssueView>,
    /// The host does not get the current profile with a start, so the server still runs with its
    /// previous one as a whole. Update the server to apply it. An update that is refused with
    /// `woven_too_old` waits for an update of the host's Woven.
    update_needed: bool,
    /// The profile changed how the server starts, and the next start applies it.
    applies_at_start: bool,
}

/// The server's effective configuration: the game default, its shared profile and its
/// override, with the layer each value came from. Never contains password values. Needs
/// `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/effective-config",
    operation_id = "servers_effective_config",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The effective configuration", body = EffectiveConfigView),
        Unauthorized,
        NotFound,
        Conflict,
    ),
)]
async fn effective_config(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<EffectiveConfigView>, ApiError> {
    let servers = state.servers()?;
    let row = servers.authorized(&authz, &id, VIEW).await?;
    let state = servers.host_state(&row).await?;
    let behind = ServerService::has_files(&row) && state.is_held();
    let at_start = state.applies_at_start();
    let (update_needed, applies_at_start) = (behind && !at_start, behind && at_start);
    let effective = state.effective;
    Ok(Json(EffectiveConfigView {
        update_needed,
        applies_at_start,
        warnings: effective
            .warnings
            .into_iter()
            .map(IssueView::from)
            .collect(),
        server_id: row.id,
        game_id: row.game_id,
        shared_profile_id: row.shared_profile_id,
        resolved: serde_json::to_value(&effective.resolved).map_err(ApiError::internal)?,
        issues: effective.issues.into_iter().map(IssueView::from).collect(),
    }))
}

/// The verbs the caller holds on one server, so the UI offers only what will work. Needs
/// `server.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/{id}/permissions",
    operation_id = "servers_permissions",
    tag = "servers",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Server id")),
    responses(
        (status = 200, description = "The caller's permissions on the server", body = PermissionSummary),
        Unauthorized,
        NotFound,
    ),
)]
async fn permissions(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<PermissionSummary>, ApiError> {
    let row = state.servers()?.authorized(&authz, &id, VIEW).await?;
    Ok(Json(PermissionSummary::of(&authz, &scope_of(&row))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(
            IF_MATCH,
            HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static("")),
        );
        map
    }

    #[test]
    fn a_version_is_required_and_must_agree() {
        assert!(matches!(
            expected_version(&HeaderMap::new(), None),
            Err(ApiError::Coded {
                status: StatusCode::PRECONDITION_REQUIRED,
                ..
            })
        ));
        assert_eq!(expected_version(&headers("\"4\""), None).ok(), Some(4));
        assert_eq!(expected_version(&headers("W/\"4\""), Some(4)).ok(), Some(4));
        assert!(expected_version(&headers("\"1\""), Some(2)).is_err());
    }

    #[test]
    fn a_null_shared_profile_is_told_apart_from_an_absent_one() {
        let absent: PatchServer = serde_json::from_value(serde_json::json!({ "name": "x" }))
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(absent.shared_profile_id, None);
        let cleared: PatchServer =
            serde_json::from_value(serde_json::json!({ "shared_profile_id": null }))
                .unwrap_or_else(|_| unreachable!());
        assert_eq!(cleared.shared_profile_id, Some(None));
    }
}
