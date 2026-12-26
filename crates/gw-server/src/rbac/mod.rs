//! Central, deny-by-default authorization.
//!
//! Every request is authorized in one place: the route table ([`routes`]) declares a
//! [`Policy`] per route and a guard enforces it before the handler runs; handlers that act on
//! an entity call [`Authz::authorize`] with its [`Scope`]. Grants come from the database per
//! request ([`cache`] keeps them at most 30 seconds), as roles (sets of global verbs) and
//! grants of verbs or levels to users or roles, globally or on a host, server or profile.
//! The [`ceiling`] stops anyone from conferring more than they hold.

pub mod cache;
pub mod catalog;
pub mod ceiling;
pub mod manage;
pub mod policy;
pub mod principal;
pub mod routes;
pub mod scope;

use axum::http::StatusCode;
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::{DbError, Tx};

pub use cache::{GrantCache, Invalidation};
pub use catalog::{Level, Permission, Verb, VerbMarker, VerbSet, verb};
pub use policy::{Decision, Policy};
pub use principal::{Authorized, Authz, EffectiveGrants, Principal};
pub use routes::Routes;
pub use scope::{EntityLookup, EntityLookups, Scope, ScopeKey, ScopeKind};

use crate::error::ApiError;

/// Error code when a change would leave no enabled Admin.
pub const LAST_ADMIN: &str = "last_admin";

/// Process-wide authorization state shared through `AppState`.
#[derive(Debug, Default)]
pub struct RbacState {
    /// Effective grants by account, kept at most 30 seconds.
    pub cache: GrantCache,
    /// Entity lookups registered by the features that own hosts, servers and profiles.
    pub entities: EntityLookups,
}

/// The 409 `last_admin` refusal.
pub fn last_admin_error() -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: LAST_ADMIN,
        message: "this would leave no enabled Admin; give another account the Admin role first"
            .into(),
    }
}

/// Inside `tx`: serialize with other changes that can reduce the Admins, then tell whether
/// `user_id` is the only enabled account holding the Admin role.
///
/// Every change that can remove an enabled Admin (taking the role, disabling or deleting the
/// account) calls this first in its transaction and refuses with [`last_admin_error`] when
/// it returns `true`.
pub async fn sole_enabled_admin_in(
    tx: &mut Tx,
    roles: &SqlRoleRepo,
    user_id: &str,
) -> Result<bool, DbError> {
    roles.lock_in(tx, ADMIN_ROLE_ID).await?;
    let all = roles.count_enabled_holders_in(tx, ADMIN_ROLE_ID).await?;
    let others = roles
        .count_enabled_holders_except_in(tx, ADMIN_ROLE_ID, user_id)
        .await?;
    Ok(all > 0 && others == 0)
}
