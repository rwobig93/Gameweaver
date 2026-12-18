//! The grant ceiling: delegation without escalation.
//!
//! Anyone who manages users, roles or grants can confer only what they hold themselves.
//! Every privilege-conferring action calls these checks through the authorize helpers on
//! [`super::Authz`], so grants, role assignments, invitations, role edits and admin user
//! actions all share them. Holding the Admin role passes every check.

use axum::http::StatusCode;

use super::catalog::{Level, VerbSet};
use super::principal::EffectiveGrants;
use super::scope::Scope;
use crate::error::ApiError;

/// Error code of every ceiling refusal.
pub const GRANT_EXCEEDS_ACTOR: &str = "grant_exceeds_actor";

/// A ceiling refusal, with a reason that names no secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ceiling(pub String);

impl Ceiling {
    /// The 403 `grant_exceeds_actor` response.
    pub fn into_api(self) -> ApiError {
        ApiError::Coded {
            status: StatusCode::FORBIDDEN,
            code: GRANT_EXCEEDS_ACTOR,
            message: self.0,
        }
    }
}

fn list(verbs: &VerbSet) -> String {
    verbs
        .iter()
        .map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Conferring `verbs` at `scope` (`None` for global) needs every one of them in the actor's
/// own verbs there; global verbs count at every scope.
pub fn confer(
    actor: &EffectiveGrants,
    verbs: &VerbSet,
    scope: Option<&Scope>,
) -> Result<(), Ceiling> {
    if actor.admin {
        return Ok(());
    }
    let held = match scope {
        None => actor.global().clone(),
        Some(scope) => actor.verbs_at(scope),
    };
    let missing: VerbSet = verbs.difference(&held).copied().collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Ceiling(format!(
            "you cannot confer permissions you do not hold: {}",
            list(&missing)
        )))
    }
}

/// An impersonation-equivalent action on an account (password, second-factor or session
/// reset, disabling, email change, role or grant edits, minting its tokens) needs Admin when
/// the target holds Admin, and otherwise the actor's verbs to include the target's at every
/// scope.
pub fn act_on(actor: &EffectiveGrants, target: &EffectiveGrants) -> Result<(), Ceiling> {
    if actor.admin {
        return Ok(());
    }
    if target.admin {
        return Err(Ceiling("only an Admin can act on an Admin account".into()));
    }
    let missing: VerbSet = target
        .global()
        .difference(actor.global())
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(Ceiling(format!(
            "the account holds permissions you do not: {}",
            list(&missing)
        )));
    }
    for (key, verbs) in target.scoped() {
        let held = actor.verbs_at_key(key);
        if !verbs.is_subset(&held) {
            return Err(Ceiling(format!(
                "the account holds permissions you do not on {key}"
            )));
        }
    }
    Ok(())
}

/// Assigning a role, or choosing it for an invitation: the Admin role needs Admin; any other
/// role needs its global verbs and each of its scoped grants within the actor's verbs.
pub fn assign_role(
    actor: &EffectiveGrants,
    role_is_admin: bool,
    global: &VerbSet,
    scoped: &[(Scope, VerbSet)],
) -> Result<(), Ceiling> {
    if actor.admin {
        return Ok(());
    }
    if role_is_admin {
        return Err(Ceiling(
            "only an Admin can assign or remove the Admin role".into(),
        ));
    }
    confer(actor, global, None)?;
    for (scope, verbs) in scoped {
        confer(actor, verbs, Some(scope))?;
    }
    Ok(())
}

/// Granting `level` on `scope`: never the Admin level unless the actor is an Admin or owns
/// the entity, and never more than the actor's own verbs there.
pub fn grant_level(actor: &EffectiveGrants, level: Level, scope: &Scope) -> Result<(), Ceiling> {
    if actor.admin {
        return Ok(());
    }
    if level == Level::Admin && !actor.owns(scope.key()) {
        return Err(Ceiling(
            "only the owner or an Admin can grant the Admin level".into(),
        ));
    }
    confer(actor, &level.verbs_at(scope.kind()), Some(scope))
}

/// Changing a role's verbs: every verb added or removed must be one the actor holds globally.
pub fn edit_role_verbs(actor: &EffectiveGrants, changed: &VerbSet) -> Result<(), Ceiling> {
    confer(actor, changed, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rbac::catalog::Verb;
    use crate::rbac::scope::ScopeKind;

    fn global(verbs: &[Verb]) -> EffectiveGrants {
        EffectiveGrants::none().with_global(verbs.iter().copied().collect())
    }

    fn admin() -> EffectiveGrants {
        EffectiveGrants::from_rows(Vec::new(), true, false, &[], &[])
    }

    #[test]
    fn delegated_manager_cannot_confer_what_they_lack() {
        let actor = global(&[Verb::UserManage, Verb::RoleManage, Verb::ServerView]);
        assert!(confer(&actor, &VerbSet::from([Verb::ServerView]), None).is_ok());
        assert!(confer(&actor, &VerbSet::from([Verb::AuditRead]), None).is_err());
        assert!(assign_role(&actor, true, &VerbSet::new(), &[]).is_err());
        assert!(assign_role(&actor, false, &VerbSet::from([Verb::ServerView]), &[]).is_ok());
        assert!(edit_role_verbs(&actor, &VerbSet::from([Verb::SystemUpdate])).is_err());
        assert!(assign_role(&admin(), true, &VerbSet::new(), &[]).is_ok());
    }

    #[test]
    fn act_on_needs_a_superset_or_admin() {
        let actor = global(&[Verb::UserManage, Verb::ServerView]);
        let weaker = global(&[Verb::ServerView]);
        let equal = global(&[Verb::UserManage, Verb::ServerView]);
        let stronger = global(&[Verb::UserManage, Verb::ServerView, Verb::AuditRead]);
        assert!(act_on(&actor, &weaker).is_ok());
        assert!(act_on(&actor, &equal).is_ok());
        assert!(act_on(&actor, &stronger).is_err());
        assert!(act_on(&actor, &admin()).is_err());
        assert!(act_on(&admin(), &admin()).is_ok());
        assert!(act_on(&admin(), &stronger).is_ok());

        let key = Scope::server("s").key().clone();
        let scoped = EffectiveGrants::none()
            .with_scoped(key.clone(), Level::Edit.verbs_at(ScopeKind::Server));
        assert!(act_on(&actor, &scoped).is_err());
        let owner_there = EffectiveGrants::none()
            .with_scoped(key, Level::Admin.verbs_at(ScopeKind::Server))
            .with_global(VerbSet::from([Verb::UserManage]));
        assert!(act_on(&owner_there, &scoped).is_ok());
    }

    #[test]
    fn permission_level_holder_shares_up_to_their_level() {
        let scope = Scope::server("s");
        let holder = EffectiveGrants::none().with_scoped(
            scope.key().clone(),
            Level::Permission.verbs_at(ScopeKind::Server),
        );
        assert!(grant_level(&holder, Level::View, &scope).is_ok());
        assert!(grant_level(&holder, Level::Permission, &scope).is_ok());
        assert!(grant_level(&holder, Level::Start, &scope).is_err());
        assert!(grant_level(&holder, Level::Edit, &scope).is_err());
        assert!(grant_level(&holder, Level::Admin, &scope).is_err());
        assert!(grant_level(&holder, Level::View, &Scope::server("other")).is_err());

        // Holding every Admin-level verb without owning still cannot hand out Admin.
        let full = EffectiveGrants::none().with_scoped(
            scope.key().clone(),
            Level::Admin.verbs_at(ScopeKind::Server),
        );
        assert!(grant_level(&full, Level::Edit, &scope).is_ok());
        assert!(grant_level(&full, Level::Admin, &scope).is_err());
    }

    #[test]
    fn refusals_map_to_grant_exceeds_actor() {
        let error = Ceiling("x".into()).into_api();
        assert_eq!(error.status(), StatusCode::FORBIDDEN);
        assert_eq!(error.code(), GRANT_EXCEEDS_ACTOR);
    }
}
