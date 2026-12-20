//! The server tokens currency: the caller's balance and ledger, administrator adjustments
//! and the cost of a server per game.
//!
//! While `currency.enabled` is off the statement is empty and `enabled` is false so clients
//! hide their currency UI, and adjusting a balance is refused with 409 `currency_disabled`.
//! Costs and adjustments are whole numbers: a cost is 0 to 1,000,000 and an adjustment is
//! -1,000,000 to 1,000,000 and not 0; anything else gets 400 `validation`.

use axum::Json;
use axum::extract::{Path, Query, State};
use gw_db::DbError;
use gw_db::repo::currency::{CurrencyRepo, SqlCurrencyRepo};
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::currency::{Currency, MAX_AMOUNT};
use crate::error::ApiError;
use crate::rbac::{Authz, Policy, Routes, Verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(statement, adjust, game_cost, set_game_cost))]
pub(super) struct Doc;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

/// Routes of the currency.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/me/currency", statement, Policy::Authenticated)
        .post(
            "/v1/users/{id}/currency/adjust",
            adjust,
            Policy::Global(Verb::UserManage),
        )
        .get(
            "/v1/games/{id}/currency-cost",
            game_cost,
            Policy::Global(Verb::GameView),
        )
        .put(
            "/v1/games/{id}/currency-cost",
            set_game_cost,
            Policy::Global(Verb::GameManage),
        )
}

/// Which part of the ledger to return.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct Page {
    /// Rows to return, 1 to 200; 50 by default.
    #[serde(default)]
    limit: Option<i64>,
    /// Rows to skip, newest first; 0 by default.
    #[serde(default)]
    offset: Option<i64>,
}

/// One ledger row.
#[derive(Debug, Serialize, ToSchema)]
struct LedgerEntry {
    /// Row id.
    id: String,
    /// When it happened, RFC 3339 UTC.
    at: String,
    /// `grant`, `create`, `delete_refund`, `ownership_transfer_out`,
    /// `ownership_transfer_in` or `admin_adjust`.
    kind: String,
    /// What it is about, such as `server`; empty when nothing.
    entity_type: String,
    /// The entity's id; empty when nothing.
    entity_id: String,
    /// The signed change; a debit is negative.
    amount: i64,
    /// The charge this row refunds or moves.
    #[schema(required = true)]
    refund_of: Option<String>,
    /// Free text.
    note: String,
}

/// The caller's currency statement.
#[derive(Debug, Serialize, ToSchema)]
struct CurrencyStatement {
    /// Whether the currency is in use; false hides the currency UI.
    enabled: bool,
    /// What the currency is called.
    name: String,
    /// The caller's balance.
    balance: i64,
    /// How many ledger rows the caller has.
    total: i64,
    /// The requested page, newest first.
    entries: Vec<LedgerEntry>,
}

/// The caller's balance and ledger. Needs a signed-in account; empty while the currency is
/// off.
#[utoipa::path(
    get,
    path = "/api/v1/me/currency",
    operation_id = "me_currency",
    tag = "currency",
    security(("session_cookie" = [])),
    params(Page),
    responses(
        (status = 200, description = "The statement", body = CurrencyStatement),
        BadRequest,
        Unauthorized,
    ),
)]
async fn statement(
    State(state): State<AppState>,
    authz: Authz,
    Query(page): Query<Page>,
) -> Result<Json<CurrencyStatement>, ApiError> {
    let Some(user) = authz.account_id() else {
        return Err(ApiError::Forbidden("only an account has a balance".into()));
    };
    let limit = page.limit.unwrap_or(DEFAULT_LIMIT);
    let offset = page.offset.unwrap_or(0);
    if !(1..=MAX_LIMIT).contains(&limit) || offset < 0 {
        return Err(ApiError::Validation(
            "limit must be 1 to 200 and offset 0 or more".into(),
        ));
    }
    let found = Currency::of(&state)?.statement(user, limit, offset).await?;
    Ok(Json(CurrencyStatement {
        enabled: found.config.enabled,
        name: found.config.name,
        balance: found.balance,
        total: found.total,
        entries: found
            .entries
            .into_iter()
            .map(|r| LedgerEntry {
                id: r.id,
                at: r.at,
                kind: r.kind,
                entity_type: r.entity_type,
                entity_id: r.entity_id,
                amount: r.amount,
                refund_of: r.refund_of,
                note: r.note,
            })
            .collect(),
    }))
}

/// A balance change.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct CurrencyAdjust {
    /// The change, -1,000,000 to 1,000,000 and not 0; negative takes tokens away.
    amount: i64,
    /// Why, up to 256 characters.
    #[serde(default)]
    note: String,
}

/// The balance after a change.
#[derive(Debug, Serialize, ToSchema)]
struct CurrencyBalance {
    /// The new balance.
    balance: i64,
}

/// Add tokens to or take tokens from an account. Needs `user.manage`; audited. A debit
/// beyond the balance gets 402 `insufficient_currency`; 409 `currency_disabled` while the
/// currency is off.
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/currency/adjust",
    operation_id = "users_currency_adjust",
    tag = "currency",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "User id")),
    request_body = CurrencyAdjust,
    responses(
        (status = 200, description = "The new balance", body = CurrencyBalance),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn adjust(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<CurrencyAdjust>,
) -> Result<Json<CurrencyBalance>, ApiError> {
    authz.authorize(Verb::UserManage, None)?;
    if body.amount == 0 || body.amount.unsigned_abs() > MAX_AMOUNT.unsigned_abs() {
        return Err(ApiError::Validation(
            "the amount must be between -1,000,000 and 1,000,000 and not 0".into(),
        ));
    }
    if body.note.chars().count() > 256 || body.note.chars().any(char::is_control) {
        return Err(ApiError::Validation(
            "the note must be plain text of at most 256 characters".into(),
        ));
    }
    match SqlUserRepo::new(state.db()?.clone()).get(&id).await {
        Ok(_) => {}
        Err(DbError::NotFound) => return Err(ApiError::not_found("no such user")),
        Err(error) => return Err(ApiError::internal(error)),
    }
    let balance = Currency::of(&state)?
        .adjust(&authz, &id, body.amount, &body.note, ip.addr)
        .await?;
    Ok(Json(CurrencyBalance { balance }))
}

/// The cost of one server of a game.
#[derive(Debug, Serialize, ToSchema)]
struct GameCost {
    /// The game.
    game_id: String,
    /// What a server costs, 0 to 1,000,000.
    cost: i64,
}

/// The cost of one server of a game. Needs `game.view`.
#[utoipa::path(
    get,
    path = "/api/v1/games/{id}/currency-cost",
    operation_id = "games_currency_cost",
    tag = "currency",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    responses(
        (status = 200, description = "The cost", body = GameCost),
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn game_cost(
    State(state): State<AppState>,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<GameCost>, ApiError> {
    authz.authorize(Verb::GameView, None)?;
    let cost = SqlCurrencyRepo::new(state.db()?.clone())
        .game_cost(&id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no such game"))?;
    Ok(Json(GameCost { game_id: id, cost }))
}

/// A new cost.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct GameCostBody {
    /// What a server costs, 0 to 1,000,000.
    cost: i64,
}

/// Set what one server of a game costs. Needs `game.manage`; audited. Applies to servers
/// created afterwards; a refund returns what was charged.
#[utoipa::path(
    put,
    path = "/api/v1/games/{id}/currency-cost",
    operation_id = "games_set_currency_cost",
    tag = "currency",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Game id")),
    request_body = GameCostBody,
    responses(
        (status = 200, description = "The cost", body = GameCost),
        BadRequest,
        Unauthorized,
        Forbidden,
        NotFound,
    ),
)]
async fn set_game_cost(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(body): JsonBody<GameCostBody>,
) -> Result<Json<GameCost>, ApiError> {
    authz.authorize(Verb::GameManage, None)?;
    Currency::of(&state)?
        .set_game_cost(&authz, &id, body.cost, ip.addr)
        .await?;
    Ok(Json(GameCost {
        game_id: id,
        cost: body.cost,
    }))
}
