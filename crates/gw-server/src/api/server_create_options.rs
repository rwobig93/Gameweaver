//! `GET /api/v1/servers/create-options`: what the create-server wizard needs to know about a
//! game and, optionally, a host.
//!
//! The answer lists every host the caller can see with whether a server of the game can be
//! created there and, when not, why. With `host_id` it also previews the ports a new server
//! would get on that host. It lists the acceptances the game requires and the settings its
//! definition uses. It changes nothing, and the create itself checks everything again.

use axum::Json;
use axum::extract::{Query, State};
use gw_db::DbError;
use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_gamedef::{Definition, Placeholder, ProfileOverlay, Resolved, resolve};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::openapi::{BadRequest, NotFound, Unauthorized};
use super::servers::TextRuleView;
use crate::app::AppState;
use crate::catalog::profiles::ProfileLayers;
use crate::catalog::systems::Systems;
use crate::currency::Currency;
use crate::error::ApiError;
use crate::hosts::availability::{Free, Need, Reason, Standing, open_to};
use crate::rbac::{Authz, Policy, Routes, Scope, Verb};
use crate::servers::ServerService;
use crate::servers::license::License;
use crate::servers::ports::preview::{Preview, default_definition, preview};
use crate::servers::required_values::told;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(options))]
pub(super) struct Doc;

/// Routes of the create options.
pub fn routes() -> Routes {
    Routes::new().get(
        "/v1/servers/create-options",
        options,
        Policy::Scoped(&[Verb::ServerCreate]),
    )
}

/// Which game and host to describe.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[expect(
    clippy::struct_field_names,
    reason = "the names of the query parameters"
)]
struct OptionsQuery {
    /// The game of the new server.
    game_id: String,
    /// The host to preview ports on.
    #[serde(default)]
    host_id: Option<String>,
    /// The shared profile the new server will use; it can change the ports and settings.
    #[serde(default)]
    shared_profile_id: Option<String>,
}

/// A host and whether the game can be created on it.
#[derive(Debug, Serialize, ToSchema)]
struct HostOption {
    /// Host id.
    id: String,
    /// Host name.
    name: String,
    /// Operating system family reported by the host; empty before it first connected.
    os: String,
    /// `online`, `offline` or `disabled`.
    status: &'static str,
    /// Whether a server can be created here now.
    eligible: bool,
    /// Why not: `no_permission`, `disabled`, `os_unsupported`, `os_unknown`, `offline`,
    /// `no_free_ports`, `server_limit`, `user_limit`, `not_enough_ram`, `not_enough_disk` or
    /// `not_enough_cpu`.
    #[schema(required = true)]
    reason: Option<&'static str>,
    /// What a server costs the caller here in currency; 0 when the currency is off or the
    /// host is exempt.
    cost: i64,
    /// Whether the caller's balance covers `cost`; true when the currency is off.
    affordable: bool,
}

/// One port a new server would get.
#[derive(Debug, Serialize, ToSchema)]
struct PortOption {
    /// `game`, `peer`, `query` or `rcon`.
    role: &'static str,
    /// The port allocated now; another create may take it first.
    port: u16,
    /// `tcp`, `udp` or both.
    transports: Vec<&'static str>,
}

/// The port preview for the chosen host.
#[derive(Debug, Serialize, ToSchema)]
struct PortPreview {
    /// `ports`, `not_needed`, `no_ranges` or `exhausted`.
    state: &'static str,
    /// The ports for state `ports`; empty otherwise.
    ports: Vec<PortOption>,
}

/// Something the creator must accept before the server is installed.
#[derive(Debug, Serialize, ToSchema)]
struct AcceptanceOption {
    /// `eula`.
    kind: &'static str,
    /// Whether the create is refused without it.
    required: bool,
    /// Where it is published, when the game says so.
    #[schema(required = true)]
    url: Option<String>,
}

/// A value the game's definition needs from the creator.
#[derive(Debug, Serialize, ToSchema)]
struct SettingOption {
    /// `max_players`, `memory_min_mb` or `memory_max_mb`.
    name: &'static str,
    /// Label to show.
    label: &'static str,
    /// Unit of the number, if any.
    #[schema(required = true)]
    unit: Option<&'static str>,
    /// Lowest accepted value.
    min: i64,
    /// Highest accepted value.
    max: i64,
    /// A suggested value.
    default: i64,
    /// What the game gets when the setting is left empty.
    #[schema(required = true)]
    game_default: Option<i64>,
    /// Whether the game cannot start without it.
    required: bool,
    /// Shown under "Advanced" in the wizard.
    advanced: bool,
}

/// A password the game says something about, or its token.
#[derive(Debug, Serialize, ToSchema)]
struct PasswordOption {
    /// `password`, `admin_password`, `rcon_password` or `game_token`.
    kind: &'static str,
    /// What the company behind the game calls it.
    #[schema(required = true)]
    label: Option<String>,
    /// The game cannot start without it.
    required: bool,
    /// The server gets a random one unless the creator sets one.
    generated: bool,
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

/// What the game says about the name of a server.
#[derive(Debug, Serialize, ToSchema)]
struct NameOption {
    /// What to know about it.
    #[schema(required = true)]
    help: Option<String>,
    /// The official page about it, an `https` address.
    #[schema(required = true)]
    url: Option<String>,
    /// The text the game takes; without one, whatever Gameweaver takes.
    #[schema(required = true)]
    rule: Option<TextRuleView>,
}

/// A named value the game cannot start without, which the creator has to set. It is not secret.
#[derive(Debug, Serialize, ToSchema)]
struct VariableOption {
    /// Its name, the key in `variables` of the create request.
    name: String,
    /// What to call it.
    label: String,
    /// The values to choose from; empty when any will do.
    choices: Vec<String>,
    /// What it is for and where to get it.
    #[schema(required = true)]
    help: Option<String>,
    /// The official page about it, an `https` address.
    #[schema(required = true)]
    url: Option<String>,
}

impl VariableOption {
    fn all(resolved: &Resolved) -> Vec<Self> {
        let missing = resolved.missing_variables().into_iter();
        missing
            .map(|(name, variable)| Self {
                label: variable.label.unwrap_or_else(|| name.clone()),
                name,
                choices: variable.choices,
                help: variable.help,
                url: variable.url,
            })
            .collect()
    }
}

/// The currency, present while it is enabled.
#[derive(Debug, Serialize, ToSchema)]
struct CurrencyOption {
    /// What the currency is called.
    name: String,
    /// What the caller can spend.
    balance: i64,
}

/// What the wizard needs for one game and host.
#[derive(Debug, Serialize, ToSchema)]
struct CreateOptions {
    /// Every host the caller can see, with eligibility.
    hosts: Vec<HostOption>,
    /// Ports on the chosen host; absent without `host_id` or when the host is not visible.
    #[schema(required = true)]
    ports: Option<PortPreview>,
    /// Acceptances the game requires.
    acceptances: Vec<AcceptanceOption>,
    /// Settings the definition uses.
    settings: Vec<SettingOption>,
    /// The passwords the game says something about, and its token when it takes one.
    passwords: Vec<PasswordOption>,
    /// What the game says about the name of the server.
    #[schema(required = true)]
    name: Option<NameOption>,
    /// The named values the creator has to set; one that the shared profile sets is not here.
    variables: Vec<VariableOption>,
    /// The currency and the caller's balance; absent while the currency is off.
    #[schema(required = true)]
    currency: Option<CurrencyOption>,
}

const MAX_PLAYERS: (i64, i64) = (1, 100_000);
const MEMORY_MB: (i64, i64) = (64, 1_048_576);

fn settings_of(definition: &Definition) -> Vec<SettingOption> {
    let used = |p: Placeholder| definition.uses(p);
    let needed = |p: Placeholder| definition.needs(p);
    let fallback = |p: Placeholder| definition.default_of(p).map(i64::from);
    let mut out = Vec::new();
    if used(Placeholder::MaxPlayers) {
        out.push(SettingOption {
            name: "max_players",
            label: "Max players",
            unit: None,
            min: MAX_PLAYERS.0,
            max: MAX_PLAYERS.1,
            default: 20,
            game_default: fallback(Placeholder::MaxPlayers),
            required: needed(Placeholder::MaxPlayers),
            advanced: false,
        });
    }
    if used(Placeholder::MemoryMax) {
        out.push(SettingOption {
            name: "memory_max_mb",
            label: "Memory limit",
            unit: Some("MB"),
            min: MEMORY_MB.0,
            max: MEMORY_MB.1,
            default: 2048,
            game_default: fallback(Placeholder::MemoryMax),
            required: needed(Placeholder::MemoryMax),
            advanced: false,
        });
    }
    if used(Placeholder::MemoryMin) {
        out.push(SettingOption {
            name: "memory_min_mb",
            label: "Initial memory",
            unit: Some("MB"),
            min: MEMORY_MB.0,
            max: MEMORY_MB.1,
            default: 1024,
            game_default: fallback(Placeholder::MemoryMin),
            required: needed(Placeholder::MemoryMin),
            advanced: false,
        });
    }
    out
}

fn passwords_of(definition: &Definition) -> Vec<PasswordOption> {
    told(definition)
        .into_iter()
        .filter(|(value, _)| value.is_secret())
        .map(|(value, spec)| PasswordOption {
            kind: value.name(),
            label: spec.label,
            required: spec.required,
            generated: spec.generate,
            help: spec.help,
            url: spec.url,
            rule: spec.rule.map(TextRuleView::new),
        })
        .collect()
}

fn name_of(definition: &Definition) -> Option<NameOption> {
    let mut told = told(definition).into_iter();
    let (_, spec) = told.find(|(value, _)| *value == Placeholder::ServerName)?;
    Some(NameOption {
        help: spec.help,
        url: spec.url,
        rule: spec.rule.map(TextRuleView::new),
    })
}

fn port_preview(found: &Preview) -> PortPreview {
    match found {
        Preview::NotNeeded => PortPreview {
            state: "not_needed",
            ports: Vec::new(),
        },
        Preview::NoRanges => PortPreview {
            state: "no_ranges",
            ports: Vec::new(),
        },
        Preview::Exhausted => PortPreview {
            state: "exhausted",
            ports: Vec::new(),
        },
        Preview::Ports(ports) => PortPreview {
            state: "ports",
            ports: ports
                .iter()
                .map(|p| PortOption {
                    role: p.role,
                    port: p.port,
                    transports: p.transports.clone(),
                })
                .collect(),
        },
    }
}

/// The hosts the caller can see with whether a server of the game fits, the ports it would
/// get on `host_id`, the acceptances the game requires and the settings its definition uses.
/// Needs `server.create` on a host and `game.view`.
#[utoipa::path(
    get,
    path = "/api/v1/servers/create-options",
    operation_id = "servers_create_options",
    tag = "servers",
    security(("session_cookie" = [])),
    params(OptionsQuery),
    responses(
        (status = 200, description = "The options", body = CreateOptions),
        BadRequest,
        Unauthorized,
        NotFound,
    ),
)]
async fn options(
    State(state): State<AppState>,
    authz: Authz,
    Query(query): Query<OptionsQuery>,
) -> Result<Json<CreateOptions>, ApiError> {
    authz.authorize(Verb::GameView, None)?;
    let db = state.db()?.clone();
    let game = SqlGameRepo::new(db.clone())
        .get(&query.game_id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => ApiError::not_found("no such game"),
            other => ApiError::internal(other),
        })?;
    let resolved = match &query.shared_profile_id {
        None => default_definition(&db, &game.id)
            .await?
            .map(|definition| resolve(&definition, None, &ProfileOverlay::default())),
        Some(id) => {
            let shared = state
                .servers()?
                .shared_profile(&authz, &game.id, id)
                .await?;
            let default = SqlProfileRepo::new(db.clone())
                .default_for_game(&game.id)
                .await
                .map_err(ApiError::internal)?;
            match default {
                Some(default) => Some(
                    ProfileLayers::parse(&default, Some(&shared))?
                        .effective(&ProfileOverlay::default())
                        .resolved,
                ),
                None => None,
            }
        }
    };
    let definition = resolved.as_ref().map(Resolved::to_definition);
    let woven = state.woven()?;
    let currency = Currency::of(&state)?;
    let creator = authz.account_id().map(str::to_owned);
    let standing = Standing::load(&db, creator.as_deref()).await?;
    let need = Need::of(definition.as_ref());
    let rows = SqlHostRepo::new(db.clone())
        .list()
        .await
        .map_err(ApiError::internal)?;
    let mut hosts = Vec::new();
    let mut ports = None;
    for row in rows {
        let open = standing
            .allotment(&row.id)
            .is_some_and(|allotment| open_to(&authz, allotment));
        if !open && !authz.can_view(&Scope::host(row.id.clone())) {
            continue;
        }
        let status = if !row.enabled {
            "disabled"
        } else if woven.hub().is_online(&row.id) {
            "online"
        } else {
            "offline"
        };
        let found = match &definition {
            Some(definition) => Some(preview(&db, definition, &row.id).await?),
            None => None,
        };
        if query.host_id.as_deref() == Some(row.id.as_str()) {
            ports = found.as_ref().map(port_preview);
        }
        let reason = if !open && ServerService::authorize_create(&authz, &row.id).is_err() {
            Some("no_permission")
        } else if !row.enabled {
            Some("disabled")
        } else {
            match Systems::of(&game).supports(&row.os) {
                None => Some("os_unknown"),
                Some(false) => Some("os_unsupported"),
                Some(true) if status != "online" => Some("offline"),
                Some(true) if found == Some(Preview::Exhausted) => Some("no_free_ports"),
                Some(true) => {
                    let free = woven
                        .telemetry()
                        .and_then(|t| t.live(&row.id))
                        .map(|sample| Free::of(&sample));
                    standing
                        .verdict(&row.id, free.as_ref(), need)
                        .map(Reason::code)
                }
            }
        };
        let quote = match &creator {
            Some(creator) => {
                currency
                    .quote(&game.id, row.owner_id.as_deref(), creator)
                    .await?
            }
            None => crate::currency::Quote {
                config: currency.config(),
                cost: 0,
                balance: 0,
            },
        };
        hosts.push(HostOption {
            cost: quote.cost,
            affordable: quote.affordable(),
            id: row.id,
            name: row.name,
            os: row.os,
            status,
            eligible: reason.is_none(),
            reason,
        });
    }
    hosts.sort_by_key(|h| h.name.to_lowercase());
    let config = currency.config();
    let shown = match (&creator, config.enabled) {
        (Some(creator), true) => Some(CurrencyOption {
            balance: currency.available(creator).await?,
            name: config.name,
        }),
        _ => None,
    };
    let passwords = definition.as_ref().map_or_default(passwords_of);
    let license = License::of(&db, &game.id, definition.as_ref()).await?;
    let acceptances = license
        .into_iter()
        .map(|license| AcceptanceOption {
            kind: "eula",
            required: true,
            url: license.url,
        })
        .collect();
    let settings = definition.as_ref().map_or_default(settings_of);
    Ok(Json(CreateOptions {
        hosts,
        ports,
        acceptances,
        settings,
        passwords,
        name: definition.as_ref().and_then(name_of),
        variables: resolved.as_ref().map_or_default(VariableOption::all),
        currency: shown,
    }))
}
