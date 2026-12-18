//! Who is acting, and the verbs they hold: principals, effective grants and the per-request
//! authorization context.

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use gw_db::repo::grants::{GLOBAL_SCOPE, GrantPrincipal, GrantRepo, GrantRow, SqlGrantRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{UserKind, UserRow};
use gw_db::{Db, DbError};
use serde::Serialize;

use super::catalog::{Level, Permission, Verb, VerbMarker, VerbSet};
use super::ceiling::{self, Ceiling};
use super::policy::{self, Decision};
use super::scope::{Scope, ScopeKey, ScopeKind};
use crate::app::AppState;
use crate::auth::session::CurrentSession;
use crate::auth::tokens;
use crate::client_ip::ClientIp;
use crate::error::ApiError;

/// An authenticated actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// A person signed in to the web UI.
    User {
        /// Account id.
        id: String,
        /// Case-folded username.
        username: String,
    },
    /// A non-interactive account acting through API tokens.
    ServiceAccount {
        /// Account id.
        id: String,
        /// Case-folded username.
        username: String,
    },
    /// A Woven host. It is a separate principal and never holds user verbs.
    Woven {
        /// The host it runs on.
        host_id: String,
    },
}

impl Principal {
    /// The principal for an account row.
    pub fn for_user(user: &UserRow) -> Self {
        match user.kind {
            UserKind::User => Self::User {
                id: user.id.clone(),
                username: user.username.clone(),
            },
            UserKind::Service => Self::ServiceAccount {
                id: user.id.clone(),
                username: user.username.clone(),
            },
        }
    }

    /// The account id, for users and service accounts.
    pub fn account_id(&self) -> Option<&str> {
        match self {
            Self::User { id, .. } | Self::ServiceAccount { id, .. } => Some(id),
            Self::Woven { .. } => None,
        }
    }
}

/// A role an account holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct RoleRef {
    /// Role id.
    pub id: String,
    /// Role name.
    pub name: String,
}

/// Every verb an account holds, resolved from its roles and grants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveGrants {
    /// Holds the built-in Admin role.
    pub admin: bool,
    /// Some held role requires a second factor.
    pub require_mfa: bool,
    /// Roles held, by name.
    pub roles: Vec<RoleRef>,
    global: VerbSet,
    scoped: BTreeMap<ScopeKey, VerbSet>,
    levels: BTreeMap<ScopeKey, BTreeSet<Level>>,
    owned: BTreeSet<ScopeKey>,
}

impl EffectiveGrants {
    /// No verbs at all.
    pub fn none() -> Self {
        Self::default()
    }

    /// Verbs held everywhere.
    pub fn global(&self) -> &VerbSet {
        &self.global
    }

    /// Entities with scoped grants and the verbs granted on each (without global verbs).
    pub fn scoped(&self) -> &BTreeMap<ScopeKey, VerbSet> {
        &self.scoped
    }

    /// Verbs held on `scope`: global verbs, verbs granted on the entity and, for an entity
    /// on a named host, the verbs granted on the host that apply to the entity's kind.
    pub fn verbs_at(&self, scope: &Scope) -> VerbSet {
        let mut verbs = self.verbs_at_key(scope.key());
        if let Some(host) = scope.host_key()
            && let Some(inherited) = self.scoped.get(&host)
        {
            verbs.extend(
                inherited
                    .iter()
                    .filter(|v| v.scopes().contains(&scope.kind())),
            );
        }
        verbs
    }

    /// Verbs held on the entity `key`, without host inheritance.
    pub fn verbs_at_key(&self, key: &ScopeKey) -> VerbSet {
        let mut verbs = self.global.clone();
        if let Some(scoped) = self.scoped.get(key) {
            verbs.extend(scoped.iter().copied());
        }
        verbs
    }

    /// Whether `verb` is held globally, or on `scope` when given.
    pub fn has(&self, verb: Verb, scope: Option<&Scope>) -> bool {
        match scope {
            None => self.global.contains(&verb),
            Some(scope) => self.verbs_at(scope).contains(&verb),
        }
    }

    /// Levels granted on the entity `key` (directly or through roles).
    pub fn levels_at(&self, key: &ScopeKey) -> BTreeSet<Level> {
        self.levels.get(key).cloned().unwrap_or_default()
    }

    /// Whether the account owns the entity `key`.
    pub fn owns(&self, key: &ScopeKey) -> bool {
        self.owned.contains(key)
    }

    /// Effective grants from stored roles and grants. Unknown verbs, levels and scope kinds
    /// are skipped, so data written by a newer server grants nothing here.
    pub fn from_rows(
        roles: Vec<RoleRef>,
        admin: bool,
        require_mfa: bool,
        role_verbs: &[String],
        grants: &[GrantRow],
    ) -> Self {
        let mut out = Self {
            admin,
            require_mfa,
            roles,
            ..Self::default()
        };
        if admin {
            out.global.extend(Verb::ALL.iter().copied());
        }
        for text in role_verbs {
            if let Some(verb) = Verb::parse(text) {
                out.global.insert(verb);
            } else {
                tracing::warn!(verb = %text, "ignoring unknown verb on a role");
            }
        }
        for grant in grants {
            out.add_grant(grant);
        }
        out
    }

    fn add_grant(&mut self, grant: &GrantRow) {
        let Some(permission) = Permission::parse(&grant.permission) else {
            tracing::warn!(grant_id = %grant.id, "ignoring grant with an unknown permission");
            return;
        };
        if grant.scope_type == GLOBAL_SCOPE {
            self.global.extend(permission.verbs_at(None));
            return;
        }
        let Some(kind) = ScopeKind::parse(&grant.scope_type) else {
            tracing::warn!(grant_id = %grant.id, "ignoring grant with an unknown scope");
            return;
        };
        let key = ScopeKey {
            kind,
            id: grant.scope_id.clone(),
        };
        let verbs = permission.verbs_at(Some(kind));
        if verbs.is_empty() {
            return;
        }
        if let Permission::Level(level) = permission {
            self.levels.entry(key.clone()).or_default().insert(level);
        }
        if grant.owner && matches!(grant.principal, GrantPrincipal::User(_)) {
            self.owned.insert(key.clone());
        }
        self.scoped.entry(key).or_default().extend(verbs);
    }

    /// Load the effective grants of account `user_id`.
    pub async fn load(db: &Db, user_id: &str) -> Result<Self, DbError> {
        let roles = SqlRoleRepo::new(db.clone());
        let held = roles.roles_of_user(user_id).await?;
        let role_verbs = roles.verbs_of_user(user_id).await?;
        let grants = SqlGrantRepo::new(db.clone()).for_user(user_id).await?;
        let admin = held.iter().any(|r| r.id == ADMIN_ROLE_ID);
        let require_mfa = held.iter().any(|r| r.require_mfa);
        let refs = held
            .into_iter()
            .map(|r| RoleRef {
                id: r.id,
                name: r.name,
            })
            .collect();
        Ok(Self::from_rows(
            refs,
            admin,
            require_mfa,
            &role_verbs,
            &grants,
        ))
    }

    /// Every verb held anywhere: globally or on any entity.
    pub fn all_verbs(&self) -> VerbSet {
        let mut verbs = self.global.clone();
        for scoped in self.scoped.values() {
            verbs.extend(scoped.iter().copied());
        }
        verbs
    }

    /// Whether the Admin role survives a restriction to `allowed`: the account holds it and
    /// `allowed` covers every verb.
    pub fn keeps_admin_under(&self, allowed: &VerbSet) -> bool {
        self.admin && Verb::ALL.iter().all(|verb| allowed.contains(verb))
    }

    /// These grants limited to `allowed`, as an API token with those scopes holds them.
    ///
    /// Verbs outside `allowed` are dropped everywhere. A level or ownership counts only when
    /// every verb it confers on that entity is allowed, and the Admin role only when every
    /// verb is, so a narrow token of an Admin passes no Admin-only check or ceiling.
    #[must_use]
    pub fn restricted_to(&self, allowed: &VerbSet) -> Self {
        let keep = |verbs: &VerbSet| -> VerbSet { verbs.intersection(allowed).copied().collect() };
        let scoped = self
            .scoped
            .iter()
            .filter_map(|(key, verbs)| {
                let kept = keep(verbs);
                (!kept.is_empty()).then(|| (key.clone(), kept))
            })
            .collect();
        let levels = self
            .levels
            .iter()
            .filter_map(|(key, levels)| {
                let kept: BTreeSet<Level> = levels
                    .iter()
                    .filter(|level| level.verbs_at(key.kind).is_subset(allowed))
                    .copied()
                    .collect();
                (!kept.is_empty()).then(|| (key.clone(), kept))
            })
            .collect();
        let owned = self
            .owned
            .iter()
            .filter(|key| Level::Admin.verbs_at(key.kind).is_subset(allowed))
            .cloned()
            .collect();
        Self {
            admin: self.keeps_admin_under(allowed),
            require_mfa: self.require_mfa,
            roles: self.roles.clone(),
            global: keep(&self.global),
            scoped,
            levels,
            owned,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_scoped(mut self, key: ScopeKey, verbs: VerbSet) -> Self {
        self.scoped.entry(key).or_default().extend(verbs);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_global(mut self, verbs: VerbSet) -> Self {
        self.global.extend(verbs);
        self
    }
}

/// The authorization context of one request: the actor and their effective grants,
/// resolved once per request.
#[derive(Debug, Clone)]
pub struct Authz {
    /// The actor.
    pub principal: Principal,
    /// The account is disabled; every check fails.
    pub disabled: bool,
    /// Effective grants.
    pub grants: Arc<EffectiveGrants>,
    /// The browser session, when the actor signed in with one.
    pub session: Option<CurrentSession>,
}

impl Authz {
    /// Context for an account and its grants.
    pub fn for_user(user: &UserRow, grants: Arc<EffectiveGrants>) -> Self {
        Self {
            principal: Principal::for_user(user),
            disabled: user.disabled,
            grants,
            session: None,
        }
    }

    /// Context for a Woven host.
    pub fn woven(host_id: impl Into<String>) -> Self {
        Self {
            principal: Principal::Woven {
                host_id: host_id.into(),
            },
            disabled: false,
            grants: Arc::new(EffectiveGrants::none()),
            session: None,
        }
    }

    /// The central check: `verb` globally, or on `resource` when given.
    ///
    /// Deny by default, in order: disabled actor, Woven principal, global grant, scoped
    /// grant. A denial on an entity the actor cannot see is a 404, so ids do not reveal
    /// which entities exist; otherwise it is a 403.
    pub fn authorize(&self, verb: Verb, resource: Option<&Scope>) -> Result<(), ApiError> {
        match policy::decide(self, verb, resource) {
            Decision::Allow => Ok(()),
            Decision::Deny => Err(ApiError::Forbidden(format!(
                "this action requires the `{verb}` permission"
            ))),
            Decision::Hidden => Err(ApiError::not_found("not found")),
        }
    }

    /// Whether the actor can see `resource`.
    pub fn can_view(&self, resource: &Scope) -> bool {
        policy::decide(self, resource.kind().view_verb(), Some(resource)) == Decision::Allow
    }

    /// The account id of the actor.
    pub fn account_id(&self) -> Option<&str> {
        self.principal.account_id()
    }

    /// Whether the actor holds the Admin role.
    pub fn is_admin(&self) -> bool {
        !self.disabled && self.grants.admin && !matches!(self.principal, Principal::Woven { .. })
    }

    /// The grants usable for the ceiling: none when the actor is disabled or a Woven host.
    pub fn ceiling_grants(&self) -> EffectiveGrants {
        if self.disabled || matches!(self.principal, Principal::Woven { .. }) {
            EffectiveGrants::none()
        } else {
            (*self.grants).clone()
        }
    }

    /// Grant ceiling: conferring `verbs` at `scope` (`None` for global).
    pub fn may_confer(&self, verbs: &VerbSet, scope: Option<&Scope>) -> Result<(), ApiError> {
        ceiling::confer(&self.ceiling_grants(), verbs, scope).map_err(Ceiling::into_api)
    }

    /// Grant ceiling: an impersonation-equivalent action on an account with `target` grants.
    pub fn may_act_on(&self, target: &EffectiveGrants) -> Result<(), ApiError> {
        ceiling::act_on(&self.ceiling_grants(), target).map_err(Ceiling::into_api)
    }

    /// Resolve the context of the request in `parts`; 401 without a valid session or API
    /// token.
    ///
    /// A request with `Authorization: Bearer` authenticates by that token only, as the
    /// token's owner with the token's scopes; it never falls back to the session cookie, and
    /// sending both is refused (see [`crate::auth::tokens`]).
    pub async fn resolve(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(authz) = parts.extensions.get::<Self>() {
            return Ok(authz.clone());
        }
        if let Some(credential) = tokens::bearer_credential(&parts.headers) {
            if state.auth.sessions.cookie.read(&parts.headers).is_some() {
                return Err(tokens::ambiguous_credentials_error());
            }
            let credential = credential.to_owned();
            let ip = ClientIp::from_request_parts(parts, state).await?;
            let authz = tokens::ApiTokens::new(state)?
                .authenticate(&credential, ip.addr)
                .await?;
            parts.extensions.insert(authz.clone());
            return Ok(authz);
        }
        let current = CurrentSession::from_request_parts(parts, state).await?;
        let grants = state
            .rbac
            .cache
            .get_or_load(state.db()?, &current.user.id)
            .await
            .map_err(ApiError::internal)?;
        let mut authz = Self::for_user(&current.user, grants);
        authz.session = Some(current);
        parts.extensions.insert(authz.clone());
        Ok(authz)
    }
}

/// The authorization context of the request, or 401.
impl FromRequestParts<AppState> for Authz {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        Self::resolve(parts, state).await
    }
}

/// Proof that the actor holds verb `V` globally: 401 without a session, 403 without the verb.
#[derive(Debug, Clone)]
pub struct Authorized<V: VerbMarker>(pub Authz, pub PhantomData<V>);

impl<V: VerbMarker> Authorized<V> {
    /// The context.
    pub fn authz(&self) -> &Authz {
        &self.0
    }
}

impl<V: VerbMarker> FromRequestParts<AppState> for Authorized<V> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let authz = Authz::resolve(parts, state).await?;
        authz.authorize(V::VERB, None)?;
        Ok(Self(authz, PhantomData))
    }
}
