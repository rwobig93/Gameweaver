//! What the caller may do on one entity, for the permission summary routes of servers and
//! hosts. The UI uses it to offer only controls that will work.

use serde::Serialize;
use utoipa::ToSchema;

use crate::rbac::{Authz, Scope};

/// What the caller may do on one entity.
#[derive(Debug, Serialize, ToSchema)]
pub struct PermissionSummary {
    /// The caller owns the entity.
    owner: bool,
    /// The caller holds the Admin role.
    admin: bool,
    /// The verbs of this kind of entity that the caller holds on it, from every source:
    /// roles, grants on the entity, grants on its host and ownership.
    verbs: Vec<String>,
}

impl PermissionSummary {
    /// The summary of `authz` on `scope`.
    pub fn of(authz: &Authz, scope: &Scope) -> Self {
        let kind = scope.kind();
        Self {
            owner: authz.grants.owns(scope.key()),
            admin: authz.is_admin(),
            verbs: authz
                .grants
                .verbs_at(scope)
                .into_iter()
                .filter(|verb| verb.scopes().contains(&kind))
                .map(|verb| verb.as_str().to_owned())
                .collect(),
        }
    }
}
