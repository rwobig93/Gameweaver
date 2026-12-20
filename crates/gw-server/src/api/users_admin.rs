//! Account administration under `/api/v1/users`: the account list, one account's detail, and
//! disabling or enabling an account.
//!
//! Everything needs `user.manage`. Changing an account goes through the grant ceiling like
//! role assignment does: acting on an Admin needs Admin, and acting on anyone else needs a
//! superset of that account's permissions. Roles, password and second-factor resets,
//! invitations and service-account tokens are in their own modules.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use gw_db::repo::roles::ADMIN_ROLE_ID;
use gw_db::repo::user_directory::{DirectoryRow, SqlUserDirectory, UserDirectory};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::list::{ListDoc, ListPage, ListParams, ListQuery, ListSpec, SortDir};
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, Unauthorized};
use crate::app::AppState;
use crate::auth::accounts::Accounts;
use crate::auth::stepup::{OperationGroup, require_fresh_mfa};
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::rbac::manage::{Rbac, audit_actor};
use crate::rbac::{Authorized, Authz, Policy, Routes, Verb, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, get_one, disable, enable, lookup))]
pub(super) struct Doc;

/// Routes for the account list and for disabling accounts.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/users", list, Policy::Global(Verb::UserManage))
        .get("/v1/users/lookup", lookup, Policy::Authenticated)
        .get("/v1/users/{id}", get_one, Policy::Global(Verb::UserManage))
        .post(
            "/v1/users/{id}/disable",
            disable,
            Policy::Global(Verb::UserManage),
        )
        .post(
            "/v1/users/{id}/enable",
            enable,
            Policy::Global(Verb::UserManage),
        )
}

struct UserList;

impl ListSpec for UserList {
    const SORT_FIELDS: &'static [&'static str] =
        &["username", "display_name", "email", "created_at"];
    const DEFAULT_SORT: &'static str = "username";
    const FILTER_KEYS: &'static [&'static str] = &["role", "status", "kind"];
}

/// An account in the list.
#[derive(Debug, Serialize, ToSchema)]
#[allow(clippy::struct_excessive_bools)] // independent account flags, exposed as is
struct UserSummary {
    /// Account id.
    id: String,
    /// Login name.
    username: String,
    /// Name shown in the UI.
    display_name: String,
    /// Email address, when the account has one.
    #[schema(required = true)]
    email: Option<String>,
    /// The address is confirmed.
    email_verified: bool,
    /// `user` or `service`.
    kind: &'static str,
    /// The account cannot sign in or use tokens.
    disabled: bool,
    /// A self-registered account that has not confirmed its address.
    pending: bool,
    /// An authenticator is confirmed.
    mfa_enabled: bool,
    /// The account holds the Admin role.
    admin: bool,
    /// Ids of the global roles the account holds.
    roles: Vec<String>,
    /// Creation time.
    created_at: String,
}

impl UserSummary {
    fn new(row: DirectoryRow, roles: Vec<String>) -> Self {
        Self {
            kind: if row.kind == "service" {
                "service"
            } else {
                "user"
            },
            email_verified: row.email_verified_at.is_some(),
            admin: roles.iter().any(|id| id == ADMIN_ROLE_ID),
            id: row.id,
            username: row.username,
            display_name: row.display_name,
            email: row.email,
            disabled: row.disabled,
            pending: row.pending,
            mfa_enabled: row.mfa_enabled,
            roles,
            created_at: row.created_at,
        }
    }

    fn status(&self) -> &'static str {
        if self.disabled {
            "disabled"
        } else if self.pending {
            "pending"
        } else {
            "active"
        }
    }

    fn matches(&self, params: &ListParams) -> bool {
        if let Some(q) = &params.q {
            let q = q.to_lowercase();
            let found = [
                Some(self.username.as_str()),
                Some(self.display_name.as_str()),
                self.email.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|text| text.to_lowercase().contains(&q));
            if !found {
                return false;
            }
        }
        if params
            .filters
            .get("status")
            .is_some_and(|status| status != self.status())
        {
            return false;
        }
        if params
            .filters
            .get("kind")
            .is_some_and(|kind| kind != self.kind)
        {
            return false;
        }
        params
            .filters
            .get("role")
            .is_none_or(|role| self.roles.iter().any(|id| id == role))
    }

    fn compare(&self, other: &Self, sort: &str) -> Ordering {
        let key = |u: &Self| -> String {
            match sort {
                "display_name" => u.display_name.to_lowercase(),
                "email" => u.email.clone().unwrap_or_default().to_lowercase(),
                "created_at" => u.created_at.clone(),
                _ => u.username.clone(),
            }
        };
        key(self)
            .cmp(&key(other))
            .then_with(|| self.username.cmp(&other.username))
    }
}

/// One account with what the caller may do to it.
#[derive(Debug, Serialize, ToSchema)]
struct UserDetail {
    user: UserSummary,
    /// The caller passes the grant ceiling for this account, so it can reset its password
    /// or second factor, change its roles and disable it.
    manageable: bool,
}

async fn directory(state: &AppState) -> Result<Vec<UserSummary>, ApiError> {
    let repo = SqlUserDirectory::new(state.db()?.clone());
    let rows = repo.accounts().await.map_err(ApiError::internal)?;
    let mut links: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (user_id, role_id) in repo.role_links().await.map_err(ApiError::internal)? {
        links.entry(user_id).or_default().push(role_id);
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let roles = links.remove(&row.id).unwrap_or_default();
            UserSummary::new(row, roles)
        })
        .collect())
}

/// Accounts of people and service accounts.
///
/// Filters: `filter[role]` (a role id), `filter[status]` (`active`, `disabled` or
/// `pending`) and `filter[kind]` (`user` or `service`). `q` matches the username, display
/// name and email. Sort by `username` (default), `display_name`, `email` or `created_at`.
#[utoipa::path(
    get,
    path = "/api/v1/users",
    operation_id = "users_list",
    tag = "users",
    security(("session_cookie" = [])),
    params(ListDoc),
    responses(
        (status = 200, description = "A page of accounts", body = ListPage<UserSummary>),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn list(
    State(state): State<AppState>,
    query: ListQuery<UserList>,
) -> Result<Json<ListPage<UserSummary>>, ApiError> {
    let params = query.into_params();
    if params
        .filters
        .get("status")
        .is_some_and(|s| !["active", "disabled", "pending"].contains(&s.as_str()))
    {
        return Err(ApiError::Validation(
            "filter[status]: must be active, disabled or pending".into(),
        ));
    }
    if params
        .filters
        .get("kind")
        .is_some_and(|k| !["user", "service"].contains(&k.as_str()))
    {
        return Err(ApiError::Validation(
            "filter[kind]: must be user or service".into(),
        ));
    }
    let mut users: Vec<_> = directory(&state)
        .await?
        .into_iter()
        .filter(|user| user.matches(&params))
        .collect();
    users.sort_by(|a, b| a.compare(b, params.sort));
    if params.dir == SortDir::Desc {
        users.reverse();
    }
    let total = users.len() as u64;
    let page = users
        .into_iter()
        .skip(usize::try_from(params.offset()).unwrap_or(usize::MAX))
        .take(usize::try_from(params.limit()).unwrap_or(usize::MAX))
        .collect();
    Ok(Json(params.page_of(page, total)))
}

/// One account.
#[utoipa::path(
    get,
    path = "/api/v1/users/{id}",
    operation_id = "users_get",
    tag = "users",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id")),
    responses((status = 200, description = "The account", body = UserDetail), Unauthorized, Forbidden, NotFound),
)]
async fn get_one(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<Json<UserDetail>, ApiError> {
    let user = directory(&state)
        .await?
        .into_iter()
        .find(|user| user.id == id)
        .ok_or_else(|| ApiError::not_found("not found"))?;
    let grants = Rbac::new(&state)?.effective(&user.id).await?;
    Ok(Json(UserDetail {
        manageable: authz.may_act_on(&grants).is_ok(),
        user,
    }))
}

async fn set_disabled(
    state: &AppState,
    authz: &crate::rbac::Authz,
    ip: ClientIp,
    id: &str,
    disabled: bool,
) -> Result<StatusCode, ApiError> {
    let action = if disabled {
        "user.disable"
    } else {
        "user.enable"
    };
    let target = Rbac::new(state)?
        .target_account(authz, id, action, Some(ip.addr))
        .await?;
    if disabled && authz.account_id() == Some(target.id.as_str()) {
        return Err(ApiError::Conflict(
            "you cannot disable your own account".into(),
        ));
    }
    require_fresh_mfa(state, authz, OperationGroup::UsersRoles).await?;
    Accounts::new(state.db()?, &state.auth)
        .set_disabled(&target.id, disabled, audit_actor(authz))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Disable an account: it is signed out everywhere, its API tokens are revoked and its open
/// `WebSockets` close. Refused with 409 `last_admin` for the only enabled Admin and with 409
/// for the caller's own account. Asks for a fresh second factor (`auth.stepup.users_roles`).
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/disable",
    operation_id = "users_disable",
    tag = "users",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id")),
    responses((status = 204, description = "The account is disabled"), Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn disable(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_disabled(&state, &authz, ip, &id, true).await
}

/// Enable a disabled account. Revoked API tokens do not come back.
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/enable",
    operation_id = "users_enable",
    tag = "users",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Account id")),
    responses((status = 204, description = "The account is enabled"), Unauthorized, Forbidden, NotFound),
)]
async fn enable(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::UserManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_disabled(&state, &authz, ip, &id, false).await
}

/// Shortest text a lookup accepts, so it cannot list every account.
const LOOKUP_MIN_CHARS: usize = 2;
/// Most accounts a lookup returns.
const LOOKUP_LIMIT: usize = 10;

/// The verbs that let their holder share or hand over something, and so need to find accounts.
const SHARING: &[Verb] = &[
    Verb::UserManage,
    Verb::RoleManage,
    Verb::ServerPermissions,
    Verb::HostPermissions,
    Verb::ProfilePermissions,
];

fn may_look_up(authz: &Authz) -> bool {
    SHARING.iter().any(|verb| {
        authz.grants.global().contains(verb)
            || authz
                .grants
                .scoped()
                .values()
                .any(|verbs| verbs.contains(verb))
    })
}

/// Text to look for.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct LookupQuery {
    /// Part of the display name, at least two characters.
    q: String,
}

/// An account found by a lookup.
#[derive(Debug, Serialize, ToSchema)]
struct UserMatch {
    /// Account id.
    id: String,
    /// Name shown in the UI.
    display_name: String,
}

/// Find accounts by display name, for the dialogs that share a server, host or profile or
/// hand one over.
///
/// Open to callers who hold a permissions verb (`server.permissions`, `host.permissions`,
/// `profile.permissions`), `user.manage` or `role.manage`, on anything. Returns only the id
/// and display name of active, non-service accounts, at most ten, and nothing for a query
/// under two characters.
#[utoipa::path(
    get,
    path = "/api/v1/users/lookup",
    operation_id = "users_lookup",
    tag = "users",
    security(("session_cookie" = [])),
    params(LookupQuery),
    responses(
        (status = 200, description = "Matching accounts", body = Vec<UserMatch>),
        BadRequest,
        Unauthorized,
        Forbidden,
    ),
)]
async fn lookup(
    State(state): State<AppState>,
    authz: Authz,
    query: Result<Query<LookupQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Vec<UserMatch>>, ApiError> {
    let Query(query) = query.map_err(|e| ApiError::Validation(e.body_text()))?;
    if authz.disabled || !may_look_up(&authz) {
        return Err(ApiError::Forbidden(
            "looking up accounts requires a permissions verb".into(),
        ));
    }
    let needle = query.q.trim().to_lowercase();
    if needle.chars().count() < LOOKUP_MIN_CHARS {
        return Err(ApiError::Validation(format!(
            "q: must be at least {LOOKUP_MIN_CHARS} characters"
        )));
    }
    let rows = SqlUserDirectory::new(state.db()?.clone())
        .accounts()
        .await
        .map_err(ApiError::internal)?;
    let mut found: Vec<UserMatch> = rows
        .into_iter()
        .filter(|row| row.kind != "service" && !row.disabled && !row.pending)
        .filter(|row| row.display_name.to_lowercase().contains(&needle))
        .map(|row| UserMatch {
            id: row.id,
            display_name: row.display_name,
        })
        .collect();
    found.sort_by_cached_key(|user| user.display_name.to_lowercase());
    found.truncate(LOOKUP_LIMIT);
    Ok(Json(found))
}
