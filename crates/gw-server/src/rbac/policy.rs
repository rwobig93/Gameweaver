//! The decision function behind every authorization check, and the route policies the
//! router declares.

use super::catalog::Verb;
use super::principal::{Authz, Principal};
use super::scope::Scope;
use crate::auth::mfa::MfaAllowance;

/// Outcome of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Allowed.
    Allow,
    /// Refused; the caller may know the entity exists (403).
    Deny,
    /// Refused and the entity is not visible to the caller (404).
    Hidden,
}

/// Decide whether `authz` may perform `verb`, globally or on `resource`.
///
/// Order: a disabled actor is refused, a Woven host is refused (it holds no user verbs), a
/// global grant allows, a grant on the entity (or its named host) allows, anything else is
/// refused. A refusal on an entity the actor cannot see is [`Decision::Hidden`].
pub fn decide(authz: &Authz, verb: Verb, resource: Option<&Scope>) -> Decision {
    let refused = || match resource {
        Some(scope) if !visible(authz, scope) => Decision::Hidden,
        _ => Decision::Deny,
    };
    if authz.disabled || matches!(authz.principal, Principal::Woven { .. }) {
        return refused();
    }
    if authz.grants.global().contains(&verb) {
        return Decision::Allow;
    }
    match resource {
        Some(scope) if authz.grants.verbs_at(scope).contains(&verb) => Decision::Allow,
        _ => refused(),
    }
}

fn visible(authz: &Authz, scope: &Scope) -> bool {
    !authz.disabled
        && !matches!(authz.principal, Principal::Woven { .. })
        && authz
            .grants
            .verbs_at(scope)
            .contains(&scope.kind().view_verb())
}

/// How a route is authorized. Every route declares one; the router refuses requests to
/// routes that do not (see [`super::routes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Anyone, including anonymous callers: sign-in, setup, sign-out and health probes.
    /// Handlers that act on a session take `MaybeSession` and touch only that session.
    Public,
    /// Any signed-in principal, acting on their own account only.
    Authenticated,
    /// Like [`Policy::Authenticated`], and also reachable while the account must enroll a
    /// second factor: session info and the enrollment routes.
    Enrollment,
    /// Like [`Policy::Enrollment`], and also reachable while the session waits for its
    /// second factor: only the route that takes the code.
    SecondFactor,
    /// The verb, held globally.
    Global(Verb),
    /// Any one of the verbs, held globally.
    AnyGlobal(&'static [Verb]),
    /// A signed-in principal; the handler resolves the entity and calls
    /// [`Authz::authorize`] with its scope, using one of these verbs. Unrelated callers get
    /// 404 from that call, so this policy does not pre-check verbs.
    Scoped(&'static [Verb]),
}

impl Policy {
    /// What the route accepts before the session's second factor is complete.
    pub fn mfa_allowance(self) -> MfaAllowance {
        match self {
            Self::Enrollment => MfaAllowance::Enrollment,
            Self::SecondFactor => MfaAllowance::SecondFactor,
            _ => MfaAllowance::Complete,
        }
    }

    /// Whether the route needs a signed-in principal.
    pub fn requires_principal(self) -> bool {
        !matches!(self, Self::Public)
    }

    /// Short description for the route table.
    pub fn describe(self) -> String {
        let list = |verbs: &[Verb]| {
            verbs
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join("|")
        };
        match self {
            Self::Public => "public".into(),
            Self::Authenticated => "authenticated".into(),
            Self::Enrollment => "authenticated, during MFA enrollment".into(),
            Self::SecondFactor => "authenticated, before the second factor".into(),
            Self::Global(verb) => format!("global {verb}"),
            Self::AnyGlobal(verbs) => format!("global {}", list(verbs)),
            Self::Scoped(verbs) => format!("scoped {}", list(verbs)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::rbac::catalog::{Level, VerbSet};
    use crate::rbac::principal::EffectiveGrants;
    use crate::rbac::scope::ScopeKind;

    fn user(grants: EffectiveGrants) -> Authz {
        Authz {
            principal: Principal::User {
                id: "u".into(),
                username: "u".into(),
            },
            disabled: false,
            grants: Arc::new(grants),
            session: None,
        }
    }

    fn server_grant(id: &str, level: Level) -> EffectiveGrants {
        EffectiveGrants::none().with_scoped(
            Scope::server(id).key().clone(),
            level.verbs_at(ScopeKind::Server),
        )
    }

    #[test]
    fn global_grant_allows_everywhere() {
        let authz = user(EffectiveGrants::none().with_global(VerbSet::from([Verb::ServerStart])));
        assert_eq!(decide(&authz, Verb::ServerStart, None), Decision::Allow);
        assert_eq!(
            decide(&authz, Verb::ServerStart, Some(&Scope::server("any"))),
            Decision::Allow
        );
        assert_eq!(decide(&authz, Verb::ServerStop, None), Decision::Deny);
    }

    #[test]
    fn scoped_grant_allows_only_its_entity() {
        let authz = user(server_grant("a", Level::Start));
        let a = Scope::server("a");
        let b = Scope::server("b");
        assert_eq!(decide(&authz, Verb::ServerStart, Some(&a)), Decision::Allow);
        assert_eq!(decide(&authz, Verb::ServerStart, None), Decision::Deny);
        // Visible but not allowed: 403; another entity: hidden.
        assert_eq!(decide(&authz, Verb::ServerDelete, Some(&a)), Decision::Deny);
        assert_eq!(
            decide(&authz, Verb::ServerStart, Some(&b)),
            Decision::Hidden
        );
        assert_eq!(decide(&authz, Verb::ServerView, Some(&b)), Decision::Hidden);
    }

    #[test]
    fn host_grants_reach_servers_on_the_named_host() {
        let grants = EffectiveGrants::none().with_scoped(
            Scope::host("h").key().clone(),
            Level::Edit.verbs_at(ScopeKind::Host),
        );
        let authz = user(grants);
        let on_host = Scope::server("s").on_host("h");
        assert_eq!(
            decide(&authz, Verb::ServerStart, Some(&on_host)),
            Decision::Allow
        );
        let elsewhere = Scope::server("s").on_host("other");
        assert_eq!(
            decide(&authz, Verb::ServerStart, Some(&elsewhere)),
            Decision::Hidden
        );
        assert_eq!(
            decide(&authz, Verb::ServerStart, Some(&Scope::server("s"))),
            Decision::Hidden
        );
    }

    #[test]
    fn disabled_user_is_denied_even_with_grants() {
        let mut authz = user(EffectiveGrants::from_rows(
            Vec::new(),
            true,
            false,
            &[],
            &[],
        ));
        assert_eq!(decide(&authz, Verb::UserManage, None), Decision::Allow);
        authz.disabled = true;
        assert_eq!(decide(&authz, Verb::UserManage, None), Decision::Deny);
        assert_eq!(
            decide(&authz, Verb::ServerView, Some(&Scope::server("a"))),
            Decision::Hidden
        );
        assert!(!authz.is_admin());
    }

    #[test]
    fn woven_never_passes_user_verbs() {
        let mut authz = Authz::woven("h");
        // Even grants attached by mistake do not count for a Woven principal.
        authz.grants = Arc::new(EffectiveGrants::from_rows(
            Vec::new(),
            true,
            false,
            &[],
            &[],
        ));
        for verb in Verb::ALL {
            assert_eq!(decide(&authz, *verb, None), Decision::Deny, "{verb}");
            assert_ne!(
                decide(&authz, *verb, Some(&Scope::host("h"))),
                Decision::Allow,
                "{verb}"
            );
        }
        assert!(!authz.is_admin());
    }

    #[test]
    fn admin_role_holds_every_verb() {
        let authz = user(EffectiveGrants::from_rows(
            Vec::new(),
            true,
            false,
            &[],
            &[],
        ));
        for verb in Verb::ALL {
            assert_eq!(decide(&authz, *verb, None), Decision::Allow, "{verb}");
        }
    }

    #[test]
    fn unknown_rows_grant_nothing() {
        use gw_db::repo::grants::{GrantPrincipal, GrantRow};
        let row = |permission: &str, scope_type: &str| GrantRow {
            id: "g".into(),
            principal: GrantPrincipal::User("u".into()),
            permission: permission.into(),
            scope_type: scope_type.into(),
            scope_id: "x".into(),
            owner: false,
            created_by: None,
            created_at: String::new(),
        };
        let grants = EffectiveGrants::from_rows(
            Vec::new(),
            false,
            false,
            &["future.verb".into()],
            &[row("future.verb", "server"), row("server.start", "planet")],
        );
        assert_eq!(grants, EffectiveGrants::none());
    }
}
