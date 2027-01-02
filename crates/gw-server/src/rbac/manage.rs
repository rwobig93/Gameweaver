//! Role, assignment, grant and ownership changes, each checked against the actor's grants
//! and the grant ceiling, audited, and followed by cache invalidation.
//!
//! Changes apply live: no role, assignment or grant change ends, revokes or rotates a
//! session. Grants are resolved per request through the grant cache, and every change drops
//! the affected entries after its transaction commits, so the next request of an affected
//! account in this process sees the change. Other processes see it once their cached entry
//! expires (see [`super::cache::MAX_TTL`]).

use std::collections::BTreeSet;
use std::net::IpAddr;

use gw_db::repo::grants::{
    ADMIN_LEVEL, GLOBAL_SCOPE, GrantPrincipal, GrantRepo, GrantRow, NamedGrantRow, SqlGrantRepo,
};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, RoleRow, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use gw_db::{Db, DbError, Tx};
use serde::{Deserialize, Serialize};

use super::cache::Invalidation;
use super::catalog::{Level, Permission, Verb, VerbSet};
use super::ceiling::{self, Ceiling};
use super::principal::{Authz, EffectiveGrants, Principal};
use super::scope::{Scope, ScopeKey, ScopeKind};
use super::{last_admin_error, sole_enabled_admin_in};
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::auth::{now, timestamp};
use crate::error::ApiError;

const MAX_ROLE_NAME: usize = 64;
const MAX_DESCRIPTION: usize = 256;
const MAX_SCOPE_ID: usize = 128;

/// A role as returned by the API.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct RoleView {
    /// Role id.
    pub id: String,
    /// Name.
    pub name: String,
    /// Description.
    pub description: String,
    /// Built-in roles cannot be deleted or renamed.
    pub builtin: bool,
    /// The Admin role: every verb, not editable.
    pub admin: bool,
    /// Holders must enroll a second factor.
    pub require_mfa: bool,
    /// Version for `expected_version`.
    pub version: i64,
    /// Verbs the role grants globally.
    pub verbs: Vec<String>,
}

impl RoleView {
    /// View of `row` with its stored `verbs`; Admin lists every verb.
    pub fn new(row: RoleRow, verbs: Vec<String>) -> Self {
        let admin = row.id == ADMIN_ROLE_ID;
        let verbs = if admin {
            Verb::ALL.iter().map(|v| v.as_str().to_owned()).collect()
        } else {
            verbs
        };
        Self {
            id: row.id,
            name: row.name,
            description: row.description,
            builtin: row.builtin,
            admin,
            require_mfa: row.require_mfa,
            version: row.version,
            verbs,
        }
    }
}

/// Body of `POST /api/v1/roles`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewRole {
    /// Unique name.
    pub name: String,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Global verbs.
    #[serde(default)]
    pub verbs: Vec<String>,
    /// Holders must enroll a second factor; only Admins may set it.
    #[serde(default)]
    pub require_mfa: bool,
}

/// Body of `PATCH /api/v1/roles/{id}`; absent fields stay unchanged.
#[derive(Debug, Default, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RolePatch {
    /// New name; built-in roles keep theirs.
    pub name: Option<String>,
    /// New description.
    pub description: Option<String>,
    /// New global verbs; not for Admin.
    pub verbs: Option<Vec<String>>,
    /// New MFA requirement; only Admins may change it.
    pub require_mfa: Option<bool>,
    /// Refuse with 412 when the role changed since this version.
    pub expected_version: Option<i64>,
}

/// A grant as returned by the API.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct GrantView {
    /// Grant id.
    pub id: String,
    /// `user` or `role`.
    pub principal_type: &'static str,
    /// Account or role id.
    pub principal_id: String,
    /// Display name of the account or name of the role; null when the grantee is gone.
    #[schema(required = true)]
    pub principal_name: Option<String>,
    /// Verb or `level:<name>`.
    pub permission: String,
    /// `global` or an entity kind.
    pub scope_type: String,
    /// Entity id; empty for global grants.
    pub scope_id: String,
    /// The owner row of the entity.
    pub owner: bool,
    /// Who created it.
    #[schema(required = true)]
    pub created_by: Option<String>,
    /// When.
    pub created_at: String,
}

impl From<NamedGrantRow> for GrantView {
    fn from(named: NamedGrantRow) -> Self {
        let row = named.grant;
        Self {
            principal_name: named.principal_name,
            id: row.id,
            principal_type: row.principal.kind(),
            principal_id: row.principal.id().to_owned(),
            permission: row.permission,
            scope_type: row.scope_type,
            scope_id: row.scope_id,
            owner: row.owner,
            created_by: row.created_by,
            created_at: row.created_at,
        }
    }
}

/// Body of `POST /api/v1/grants`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewGrant {
    /// `user` or `role`.
    pub principal_type: String,
    /// Account or role id.
    pub principal_id: String,
    /// Verb or `level:<name>`.
    pub permission: String,
    /// `global`, `host`, `server` or `profile`.
    pub scope_type: String,
    /// Entity id; omitted for global grants.
    #[serde(default)]
    pub scope_id: Option<String>,
}

/// Query of `GET /api/v1/grants`: an entity, or a principal.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct GrantQuery {
    /// Entity kind.
    pub scope_type: Option<String>,
    /// Entity id.
    pub scope_id: Option<String>,
    /// `user` or `role`.
    pub principal_type: Option<String>,
    /// Account or role id.
    pub principal_id: Option<String>,
}

fn label(text: &str) -> String {
    crate::audit::summary::label(text)
}

/// Audit actor for an authorization context.
pub fn audit_actor(authz: &Authz) -> AuditActor {
    match &authz.principal {
        Principal::User { id, username } => AuditActor::User {
            id: id.clone(),
            username: username.clone(),
        },
        Principal::ServiceAccount { id, username } => AuditActor::Service {
            id: id.clone(),
            name: username.clone(),
        },
        Principal::Woven { .. } => AuditActor::Anonymous,
    }
}

fn db_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("not found"),
        DbError::VersionConflict => ApiError::Coded {
            status: axum::http::StatusCode::PRECONDITION_FAILED,
            code: "version_conflict",
            message: "the role changed since it was read".into(),
        },
        other => ApiError::internal(other),
    }
}

fn parse_verbs(texts: &[String]) -> Result<VerbSet, ApiError> {
    texts
        .iter()
        .map(|t| {
            Verb::parse(t.trim())
                .ok_or_else(|| ApiError::Validation(format!("unknown permission `{}`", t.trim())))
        })
        .collect()
}

fn strings(verbs: &VerbSet) -> Vec<String> {
    verbs.iter().map(|v| v.as_str().to_owned()).collect()
}

fn known(texts: &[String]) -> VerbSet {
    texts.iter().filter_map(|t| Verb::parse(t)).collect()
}

fn clean_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_ROLE_NAME || name.chars().any(char::is_control)
    {
        return Err(ApiError::Validation(format!(
            "the role name must be 1 to {MAX_ROLE_NAME} characters without control characters"
        )));
    }
    Ok(name.to_owned())
}

fn clean_description(raw: &str) -> Result<String, ApiError> {
    let text = raw.trim();
    if text.chars().count() > MAX_DESCRIPTION || text.chars().any(char::is_control) {
        return Err(ApiError::Validation(format!(
            "the description must be at most {MAX_DESCRIPTION} characters without control characters"
        )));
    }
    Ok(text.to_owned())
}

/// Parse a scope type and id: `Ok(None)` for global.
fn parse_scope(scope_type: &str, scope_id: Option<&str>) -> Result<Option<ScopeKey>, ApiError> {
    let id = scope_id.unwrap_or("").trim();
    if scope_type == GLOBAL_SCOPE {
        if !id.is_empty() {
            return Err(ApiError::Validation(
                "global grants take no scope_id".into(),
            ));
        }
        return Ok(None);
    }
    let kind = ScopeKind::parse(scope_type).ok_or_else(|| {
        ApiError::Validation("scope_type must be global, host, server or profile".into())
    })?;
    if id.is_empty() || id.len() > MAX_SCOPE_ID {
        return Err(ApiError::Validation(format!(
            "scope_id must be 1 to {MAX_SCOPE_ID} characters"
        )));
    }
    Ok(Some(ScopeKey {
        kind,
        id: id.to_owned(),
    }))
}

fn parse_principal(kind: &str, id: &str) -> Result<GrantPrincipal, ApiError> {
    let id = id.trim().to_owned();
    if id.is_empty() || id.len() > MAX_SCOPE_ID {
        return Err(ApiError::Validation("principal_id is required".into()));
    }
    match kind {
        "user" => Ok(GrantPrincipal::User(id)),
        "role" => Ok(GrantPrincipal::Role(id)),
        _ => Err(ApiError::Validation(
            "principal_type must be user or role".into(),
        )),
    }
}

/// Role, grant and ownership operations for one request.
#[derive(Debug)]
pub struct Rbac<'a> {
    state: &'a AppState,
    db: &'a Db,
}

impl<'a> Rbac<'a> {
    /// Operations on the state's database.
    pub fn new(state: &'a AppState) -> Result<Self, ApiError> {
        Ok(Self {
            state,
            db: state.db()?,
        })
    }

    fn roles(&self) -> SqlRoleRepo {
        SqlRoleRepo::new(self.db.clone())
    }

    fn grants(&self) -> SqlGrantRepo {
        SqlGrantRepo::new(self.db.clone())
    }

    fn audit(&self, event: AuditEvent) {
        self.state.auth.audit(event);
    }

    fn invalidate(&self, what: &Invalidation) {
        super::cache::invalidate(&self.state.rbac.cache, what);
    }

    /// Record a refused privilege change and return the refusal.
    fn refuse(
        &self,
        authz: &Authz,
        action: &'static str,
        target: (&'static str, &str),
        ip: Option<IpAddr>,
        error: ApiError,
    ) -> ApiError {
        let mut event = AuditEvent::new(action, audit_actor(authz))
            .target(target.0, target.1)
            .outcome(AuditOutcome::Denied)
            .summary(error.to_string());
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.audit(event);
        error
    }

    fn event(
        authz: &Authz,
        action: &'static str,
        target: (&'static str, &str),
        ip: Option<IpAddr>,
    ) -> AuditEvent {
        let event = AuditEvent::new(action, audit_actor(authz)).target(target.0, target.1);
        match ip {
            Some(ip) => event.ip(ip),
            None => event,
        }
    }

    async fn user(&self, id: &str) -> Result<UserRow, ApiError> {
        SqlUserRepo::new(self.db.clone())
            .get(id)
            .await
            .map_err(db_error)
    }

    async fn role(&self, id: &str) -> Result<RoleRow, ApiError> {
        self.roles().get(id).await.map_err(db_error)
    }

    async fn role_view(&self, row: RoleRow) -> Result<RoleView, ApiError> {
        let verbs = self.roles().verbs(&row.id).await.map_err(db_error)?;
        Ok(RoleView::new(row, verbs))
    }

    /// Fresh effective grants of an account, bypassing the cache.
    pub async fn effective(&self, user_id: &str) -> Result<EffectiveGrants, ApiError> {
        EffectiveGrants::load(self.db, user_id)
            .await
            .map_err(ApiError::internal)
    }

    /// The entity of `kind` with `id`, or 404.
    pub async fn entity(&self, kind: ScopeKind, id: &str) -> Result<Scope, ApiError> {
        self.state
            .rbac
            .entities
            .find(kind, id)
            .await
            .map_err(ApiError::internal)?
            .ok_or_else(|| ApiError::not_found("not found"))
    }

    /// Global verbs and scoped grants a role confers, for the ceiling.
    async fn role_confers(
        &self,
        role: &RoleRow,
    ) -> Result<(VerbSet, Vec<(Scope, VerbSet)>), ApiError> {
        let global = known(&self.roles().verbs(&role.id).await.map_err(db_error)?);
        let rows = self
            .grants()
            .for_principal(&GrantPrincipal::Role(role.id.clone()))
            .await
            .map_err(db_error)?;
        let mut global = global;
        let mut scoped = Vec::new();
        for row in rows {
            let Some(permission) = Permission::parse(&row.permission) else {
                continue;
            };
            if row.scope_type == GLOBAL_SCOPE {
                global.extend(permission.verbs_at(None));
            } else if let Some(kind) = ScopeKind::parse(&row.scope_type) {
                scoped.push((
                    Scope::new(kind, row.scope_id),
                    permission.verbs_at(Some(kind)),
                ));
            }
        }
        Ok((global, scoped))
    }

    /// The account `target_id` when the actor may perform an impersonation-equivalent action
    /// on it (password, second-factor or session reset, disabling, email change, role or
    /// grant edits, minting its tokens). 404 for unknown ids; 403 `grant_exceeds_actor` when
    /// the ceiling refuses, which is audited as `action`.
    pub async fn target_account(
        &self,
        authz: &Authz,
        target_id: &str,
        action: &'static str,
        ip: Option<IpAddr>,
    ) -> Result<UserRow, ApiError> {
        let target = self.user(target_id).await?;
        let grants = self.effective(&target.id).await?;
        authz
            .may_act_on(&grants)
            .map_err(|e| self.refuse(authz, action, ("user", &target.id), ip, e))?;
        Ok(target)
    }

    /// Check that `actor` may confer every role of `role_ids` (the Admin role needs Admin,
    /// any other needs its verbs within the actor's) and return the roles. 400 for an unknown
    /// role; 403 `grant_exceeds_actor` when the ceiling refuses. Used for invitations, at
    /// creation with the inviting actor's grants and again at acceptance with the inviter's
    /// current ones.
    pub async fn check_conferrable_roles(
        &self,
        actor: &EffectiveGrants,
        role_ids: &[String],
    ) -> Result<Vec<RoleRow>, ApiError> {
        let mut roles = Vec::with_capacity(role_ids.len());
        for id in role_ids {
            let role = match self.role(id).await {
                Ok(role) => role,
                Err(ApiError::NotFound(_)) => {
                    return Err(ApiError::Validation(format!("unknown role `{id}`")));
                }
                Err(other) => return Err(other),
            };
            let (global, scoped) = self.role_confers(&role).await?;
            ceiling::assign_role(actor, role.id == ADMIN_ROLE_ID, &global, &scoped)
                .map_err(Ceiling::into_api)?;
            roles.push(role);
        }
        Ok(roles)
    }

    /// Every role with its verbs.
    pub async fn list_roles(&self) -> Result<Vec<RoleView>, ApiError> {
        let rows = self.roles().list().await.map_err(db_error)?;
        let verbs = self.roles().all_verbs().await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let own = verbs
                    .iter()
                    .filter(|(role, _)| *role == row.id)
                    .map(|(_, verb)| verb.clone())
                    .collect();
                RoleView::new(row, own)
            })
            .collect())
    }

    /// One role, or 404.
    pub async fn get_role(&self, id: &str) -> Result<RoleView, ApiError> {
        let row = self.role(id).await?;
        self.role_view(row).await
    }

    /// Create a custom role. Its verbs must be within the actor's; only Admins may require MFA.
    pub async fn create_role(
        &self,
        authz: &Authz,
        request: NewRole,
        ip: IpAddr,
    ) -> Result<RoleView, ApiError> {
        authz.authorize(Verb::RoleManage, None)?;
        let name = clean_name(&request.name)?;
        let description = clean_description(&request.description)?;
        let verbs = parse_verbs(&request.verbs)?;
        let id = gw_db::new_id();
        authz
            .may_confer(&verbs, None)
            .map_err(|e| self.refuse(authz, "role.create", ("role", &id), Some(ip), e))?;
        if request.require_mfa && !authz.is_admin() {
            return Err(self.refuse(
                authz,
                "role.require_mfa",
                ("role", &id),
                Some(ip),
                ApiError::Forbidden("only an Admin can require MFA for a role".into()),
            ));
        }
        let at = timestamp(now());
        let row = RoleRow {
            id: id.clone(),
            name,
            description,
            builtin: false,
            require_mfa: request.require_mfa,
            version: 1,
            created_at: at.clone(),
            updated_at: at,
        };
        let (repo, insert, stored) = (self.roles(), row.clone(), strings(&verbs));
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.create_in(tx, &insert).await?;
                    repo.set_verbs_in(tx, &insert.id, &stored).await
                })
            })
            .await
            .map_err(|e| match e {
                DbError::Conflict => ApiError::Conflict("a role with this name exists".into()),
                other => db_error(other),
            })?;
        self.audit(
            Self::event(authz, "role.create", ("role", &id), Some(ip)).summary(format!(
                "created role {} with permissions: {}",
                label(&row.name),
                strings(&verbs).join(", ")
            )),
        );
        if row.require_mfa {
            self.audit(
                Self::event(authz, "role.require_mfa", ("role", &id), Some(ip))
                    .summary(format!("require_mfa on for role {}", label(&row.name))),
            );
        }
        Ok(RoleView::new(row, strings(&verbs)))
    }

    /// Change a role. Built-in roles keep their names, Admin keeps every verb, changed verbs
    /// must be within the actor's, and only Admins change `require_mfa`.
    pub async fn update_role(
        &self,
        authz: &Authz,
        id: &str,
        patch: RolePatch,
        ip: IpAddr,
    ) -> Result<RoleView, ApiError> {
        authz.authorize(Verb::RoleManage, None)?;
        let role = self.role(id).await?;
        let mut next = role.clone();
        if let Some(name) = &patch.name {
            let name = clean_name(name)?;
            if role.builtin && name != role.name {
                return Err(ApiError::Conflict(
                    "built-in roles cannot be renamed".into(),
                ));
            }
            next.name = name;
        }
        if let Some(description) = &patch.description {
            next.description = clean_description(description)?;
        }
        let stored = self.roles().verbs(id).await.map_err(db_error)?;
        let new_verbs = match &patch.verbs {
            Some(_) if role.id == ADMIN_ROLE_ID => {
                return Err(ApiError::Conflict(
                    "the Admin role always holds every permission".into(),
                ));
            }
            Some(texts) => {
                let verbs = parse_verbs(texts)?;
                let changed: VerbSet = verbs
                    .symmetric_difference(&known(&stored))
                    .copied()
                    .collect();
                authz
                    .may_confer(&changed, None)
                    .map_err(|e| self.refuse(authz, "role.update", ("role", id), Some(ip), e))?;
                // Verbs this server does not know are kept; they grant nothing here.
                let mut all = strings(&verbs);
                all.extend(stored.iter().filter(|t| Verb::parse(t).is_none()).cloned());
                Some(all)
            }
            None => None,
        };
        let mfa_changed = patch
            .require_mfa
            .is_some_and(|wanted| wanted != role.require_mfa);
        if mfa_changed {
            if !authz.is_admin() {
                return Err(self.refuse(
                    authz,
                    "role.require_mfa",
                    ("role", id),
                    Some(ip),
                    ApiError::Forbidden("only an Admin can change require_mfa".into()),
                ));
            }
            next.require_mfa = !role.require_mfa;
        }
        next.updated_at = timestamp(now());
        let expected = patch.expected_version.unwrap_or(role.version);
        let (repo, row, verbs) = (self.roles(), next.clone(), new_verbs.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.update_in(tx, &row, expected).await?;
                    if let Some(verbs) = verbs {
                        repo.set_verbs_in(tx, &row.id, &verbs).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(|e| match e {
                DbError::Conflict => ApiError::Conflict("a role with this name exists".into()),
                other => db_error(other),
            })?;
        self.invalidate(&Invalidation::All);
        let mut summary = crate::audit::summary::changed(
            &format!("role {}", label(&next.name)),
            &[
                ("name", next.name != role.name),
                ("description", next.description != role.description),
                ("permissions", new_verbs.is_some()),
                ("require_mfa", mfa_changed),
            ],
        );
        if let Some(verbs) = &new_verbs {
            summary = format!("{summary}; now: {}", verbs.join(", "));
        }
        self.audit(Self::event(authz, "role.update", ("role", id), Some(ip)).summary(summary));
        if mfa_changed {
            self.audit(
                Self::event(authz, "role.require_mfa", ("role", id), Some(ip)).summary(format!(
                    "require_mfa {} for role {}",
                    if next.require_mfa { "on" } else { "off" },
                    label(&next.name)
                )),
            );
        }
        self.get_role(id).await
    }

    /// Delete a custom role. The actor must hold everything it confers; its holders lose it
    /// from their next request and stay signed in.
    pub async fn delete_role(&self, authz: &Authz, id: &str, ip: IpAddr) -> Result<(), ApiError> {
        authz.authorize(Verb::RoleManage, None)?;
        let role = self.role(id).await?;
        if role.builtin {
            return Err(ApiError::Conflict(
                "built-in roles cannot be deleted".into(),
            ));
        }
        let (global, scoped) = self.role_confers(&role).await?;
        ceiling::assign_role(&authz.ceiling_grants(), false, &global, &scoped)
            .map_err(|e| self.refuse(authz, "role.delete", ("role", id), Some(ip), e.into_api()))?;
        let holders = self.roles().holders(id).await.map_err(db_error)?;
        let (repo, role_id) = (self.roles(), id.to_owned());
        self.db
            .tx(move |tx| Box::pin(async move { repo.delete_in(tx, &role_id).await }))
            .await
            .map_err(db_error)?;
        self.invalidate(&Invalidation::All);
        self.audit(
            Self::event(authz, "role.delete", ("role", id), Some(ip)).summary(format!(
                "deleted role {} held by {} accounts",
                label(&role.name),
                holders.len()
            )),
        );
        Ok(())
    }

    /// Roles held by an account.
    pub async fn roles_of(&self, user_id: &str) -> Result<Vec<RoleView>, ApiError> {
        self.user(user_id).await?;
        let rows = self
            .roles()
            .roles_of_user(user_id)
            .await
            .map_err(db_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(self.role_view(row).await?);
        }
        Ok(out)
    }

    /// Check that the actor may give or take `role` from the account `user_id`.
    async fn check_assignment(
        &self,
        authz: &Authz,
        user_id: &str,
        role_id: &str,
        action: &'static str,
        ip: IpAddr,
    ) -> Result<(UserRow, RoleRow), ApiError> {
        authz.authorize(Verb::UserManage, None)?;
        let target = self
            .target_account(authz, user_id, action, Some(ip))
            .await?;
        let role = self.role(role_id).await?;
        let (global, scoped) = self.role_confers(&role).await?;
        ceiling::assign_role(
            &authz.ceiling_grants(),
            role.id == ADMIN_ROLE_ID,
            &global,
            &scoped,
        )
        .map_err(|e| self.refuse(authz, action, ("user", user_id), Some(ip), e.into_api()))?;
        Ok((target, role))
    }

    /// Give `role_id` to `user_id`. Assigning Admin needs Admin; other roles need their verbs
    /// within the actor's, and the actor must be able to act on the account.
    pub async fn assign_role(
        &self,
        authz: &Authz,
        user_id: &str,
        role_id: &str,
        ip: IpAddr,
    ) -> Result<bool, ApiError> {
        let (target, role) = self
            .check_assignment(authz, user_id, role_id, "role.assign", ip)
            .await?;
        let (repo, uid, rid, at) = (
            self.roles(),
            target.id.clone(),
            role.id.clone(),
            timestamp(now()),
        );
        let added = self
            .db
            .tx(move |tx| Box::pin(async move { repo.assign_in(tx, &uid, &rid, &at).await }))
            .await
            .map_err(db_error)?;
        if added {
            self.invalidate(&Invalidation::User(target.id.clone()));
            self.audit(
                Self::event(authz, "role.assign", ("user", &target.id), Some(ip))
                    .summary(format!("gave role {}", label(&role.name))),
            );
        }
        Ok(added)
    }

    /// Take `role_id` from `user_id`, with the same checks as assigning, and 409
    /// `last_admin` when it would leave no enabled Admin.
    pub async fn unassign_role(
        &self,
        authz: &Authz,
        user_id: &str,
        role_id: &str,
        ip: IpAddr,
    ) -> Result<bool, ApiError> {
        let (target, role) = self
            .check_assignment(authz, user_id, role_id, "role.unassign", ip)
            .await?;
        let (repo, uid, rid) = (self.roles(), target.id.clone(), role.id.clone());
        let removed = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    if rid == ADMIN_ROLE_ID && sole_enabled_admin_in(tx, &repo, &uid).await? {
                        return Ok(None);
                    }
                    Ok(Some(repo.unassign_in(tx, &uid, &rid).await?))
                })
            })
            .await
            .map_err(db_error)?;
        let Some(removed) = removed else {
            return Err(self.refuse(
                authz,
                "role.unassign",
                ("user", &target.id),
                Some(ip),
                last_admin_error(),
            ));
        };
        if removed {
            self.invalidate(&Invalidation::User(target.id.clone()));
            self.audit(
                Self::event(authz, "role.unassign", ("user", &target.id), Some(ip))
                    .summary(format!("removed role {}", label(&role.name))),
            );
        }
        Ok(removed)
    }

    /// Grants on an entity (needs its permissions verb) or of a principal (the caller's own,
    /// or `user.manage` / `role.manage`).
    pub async fn list_grants(
        &self,
        authz: &Authz,
        query: &GrantQuery,
    ) -> Result<Vec<GrantView>, ApiError> {
        let rows = match (&query.scope_type, &query.principal_type) {
            (Some(scope_type), None) => {
                let Some(key) = parse_scope(scope_type, query.scope_id.as_deref())? else {
                    return Err(ApiError::Validation(
                        "list global grants by principal".into(),
                    ));
                };
                let scope = self.entity(key.kind, &key.id).await?;
                authz.authorize(key.kind.permissions_verb(), Some(&scope))?;
                self.grants()
                    .named_for_scope(key.kind.as_str(), &key.id)
                    .await
                    .map_err(db_error)?
            }
            (None, Some(kind)) => {
                let principal = parse_principal(kind, query.principal_id.as_deref().unwrap_or(""))?;
                match &principal {
                    GrantPrincipal::User(id) if authz.account_id() == Some(id.as_str()) => {}
                    GrantPrincipal::User(_) => authz.authorize(Verb::UserManage, None)?,
                    GrantPrincipal::Role(_) => {
                        if authz.authorize(Verb::RoleManage, None).is_err() {
                            authz.authorize(Verb::UserManage, None)?;
                        }
                    }
                }
                self.grants()
                    .named_for_principal(&principal)
                    .await
                    .map_err(db_error)?
            }
            _ => {
                return Err(ApiError::Validation(
                    "give either scope_type and scope_id, or principal_type and principal_id"
                        .into(),
                ));
            }
        };
        Ok(rows.into_iter().map(GrantView::from).collect())
    }

    /// Check a grant change for the ceiling: entity grants need the entity's permissions verb
    /// and stay within the actor's level there; global grants need `user.manage` (and acting
    /// on the account) or `role.manage`, and stay within the actor's global verbs.
    async fn check_grant(
        &self,
        authz: &Authz,
        principal: &GrantPrincipal,
        permission: Permission,
        key: Option<&ScopeKey>,
        action: &'static str,
        ip: IpAddr,
    ) -> Result<Option<Scope>, ApiError> {
        let target = (principal.kind(), principal.id());
        match key {
            None => {
                let Permission::Verb(verb) = permission else {
                    return Err(ApiError::Validation(
                        "levels can only be granted on an entity".into(),
                    ));
                };
                match principal {
                    GrantPrincipal::User(id) => {
                        authz.authorize(Verb::UserManage, None)?;
                        self.target_account(authz, id, action, Some(ip)).await?;
                    }
                    GrantPrincipal::Role(id) => {
                        authz.authorize(Verb::RoleManage, None)?;
                        if self.role(id).await?.id == ADMIN_ROLE_ID {
                            return Err(ApiError::Conflict(
                                "the Admin role already holds every permission".into(),
                            ));
                        }
                    }
                }
                authz
                    .may_confer(&VerbSet::from([verb]), None)
                    .map_err(|e| self.refuse(authz, action, target, Some(ip), e))?;
                Ok(None)
            }
            Some(key) => {
                let scope = match self.entity(key.kind, &key.id).await {
                    Ok(scope) => scope,
                    // A grant left on a deleted entity can still be removed.
                    Err(ApiError::NotFound(_)) if action == "grant.delete" => {
                        Scope::new(key.kind, key.id.clone())
                    }
                    Err(error) => return Err(error),
                };
                authz.authorize(key.kind.permissions_verb(), Some(&scope))?;
                if permission.verbs_at(Some(key.kind)).is_empty() {
                    return Err(ApiError::Validation(format!(
                        "`{permission}` cannot be granted on a {}",
                        key.kind.as_str()
                    )));
                }
                match principal {
                    GrantPrincipal::User(id) => {
                        self.user(id).await?;
                    }
                    GrantPrincipal::Role(id) => {
                        self.role(id).await?;
                    }
                }
                let grants = authz.ceiling_grants();
                let checked = match permission {
                    Permission::Level(level) => ceiling::grant_level(&grants, level, &scope),
                    Permission::Verb(verb) => {
                        ceiling::confer(&grants, &VerbSet::from([verb]), Some(&scope))
                    }
                };
                checked.map_err(|e| self.refuse(authz, action, target, Some(ip), e.into_api()))?;
                Ok(Some(scope))
            }
        }
    }

    /// Create a grant.
    pub async fn create_grant(
        &self,
        authz: &Authz,
        request: NewGrant,
        ip: IpAddr,
    ) -> Result<GrantView, ApiError> {
        let principal = parse_principal(&request.principal_type, &request.principal_id)?;
        let permission = Permission::parse(request.permission.trim()).ok_or_else(|| {
            ApiError::Validation(format!(
                "unknown permission `{}`",
                request.permission.trim()
            ))
        })?;
        let key = parse_scope(request.scope_type.trim(), request.scope_id.as_deref())?;
        self.check_grant(
            authz,
            &principal,
            permission,
            key.as_ref(),
            "grant.create",
            ip,
        )
        .await?;
        let row = GrantRow {
            id: gw_db::new_id(),
            principal: principal.clone(),
            permission: permission.stored(),
            scope_type: key
                .as_ref()
                .map_or(GLOBAL_SCOPE, |k| k.kind.as_str())
                .to_owned(),
            scope_id: key.as_ref().map_or_default(|k| k.id.clone()),
            owner: false,
            created_by: authz.account_id().map(str::to_owned),
            created_at: timestamp(now()),
        };
        self.write_grant(&row, true).await?;
        self.audit(
            Self::event(
                authz,
                "grant.create",
                (principal.kind(), principal.id()),
                Some(ip),
            )
            .summary(format!(
                "{} on {}{}",
                row.permission,
                row.scope_type,
                if row.scope_id.is_empty() {
                    String::new()
                } else {
                    format!(" {}", row.scope_id)
                }
            )),
        );
        let principal_name = Some(match &row.principal {
            GrantPrincipal::User(id) => self.user(id).await?.display_name,
            GrantPrincipal::Role(id) => self.role(id).await?.name,
        });
        Ok(NamedGrantRow {
            grant: row,
            principal_name,
        }
        .into())
    }

    /// Insert or delete `row`, then drop the cached grants it affects once committed.
    async fn write_grant(&self, row: &GrantRow, insert: bool) -> Result<(), ApiError> {
        let (repo, grant) = (self.grants(), row.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if insert {
                        repo.create_in(tx, &grant).await
                    } else {
                        repo.delete_in(tx, &grant.id).await
                    }
                })
            })
            .await
            .map_err(|e| match e {
                DbError::Conflict => ApiError::Conflict("the grant exists".into()),
                other => db_error(other),
            })?;
        self.invalidate(&match &row.principal {
            GrantPrincipal::User(user) => Invalidation::User(user.clone()),
            GrantPrincipal::Role(_) => Invalidation::All,
        });
        Ok(())
    }

    /// Delete a grant. Owner rows are removed only by transferring ownership.
    pub async fn delete_grant(&self, authz: &Authz, id: &str, ip: IpAddr) -> Result<(), ApiError> {
        let row = self.grants().get(id).await.map_err(db_error)?;
        let key = parse_scope(&row.scope_type, Some(&row.scope_id))
            .map_err(|_| ApiError::not_found("not found"))?;
        let Some(permission) = Permission::parse(&row.permission) else {
            // Rows this server cannot interpret are left to an Admin.
            if !authz.is_admin() {
                return Err(ApiError::not_found("not found"));
            }
            self.write_grant(&row, false).await?;
            self.audit(
                Self::event(authz, "grant.delete", ("grant", id), Some(ip)).summary(format!(
                    "removed an unrecognized grant {} on {} {}",
                    label(&row.permission),
                    label(&row.scope_type),
                    label(&row.scope_id)
                )),
            );
            return Ok(());
        };
        self.check_grant(
            authz,
            &row.principal,
            permission,
            key.as_ref(),
            "grant.delete",
            ip,
        )
        .await?;
        if row.owner {
            return Err(ApiError::Conflict(
                "the owner keeps the Admin level; transfer ownership instead".into(),
            ));
        }
        self.write_grant(&row, false).await?;
        self.audit(
            Self::event(
                authz,
                "grant.delete",
                (row.principal.kind(), row.principal.id()),
                Some(ip),
            )
            .summary(format!(
                "{} on {} {}",
                row.permission, row.scope_type, row.scope_id
            )),
        );
        Ok(())
    }

    /// Check a transfer of `scope` to `new_owner_id`. Only the current owner or an Admin may;
    /// Permission-level holders never can. Nothing changes until [`OwnerTransfer::apply_in`]
    /// runs; call [`Self::owner_transferred`] once its transaction committed.
    pub async fn check_transfer(
        &self,
        authz: &Authz,
        scope: &Scope,
        new_owner_id: &str,
        ip: IpAddr,
    ) -> Result<OwnerTransfer, ApiError> {
        authz.authorize(scope.kind().view_verb(), Some(scope))?;
        let key = scope.key();
        if !authz.is_admin() && !authz.grants.owns(key) {
            return Err(self.refuse(
                authz,
                "grant.owner_transfer",
                (key.kind.as_str(), &key.id),
                Some(ip),
                Ceiling("only the owner or an Admin can transfer ownership".into()).into_api(),
            ));
        }
        let owner = self.user(new_owner_id).await?;
        if owner.kind != UserKind::User {
            return Err(ApiError::Validation(
                "only user accounts can own entities".into(),
            ));
        }
        let previous = self
            .grants()
            .owner_of(key.kind.as_str(), &key.id)
            .await
            .map_err(db_error)?;
        // Cached grants can still name an account whose ownership just went to another one.
        if !authz.is_admin() && previous.as_deref() != authz.account_id() {
            return Err(transfer_error(DbError::VersionConflict));
        }
        Ok(OwnerTransfer {
            grants: self.grants(),
            row: owner_row(key, &owner.id, authz.account_id().unwrap_or("system")),
            key: key.clone(),
            previous,
            new_owner: owner.id,
        })
    }

    /// Drop the cached grants of both accounts and audit `transfer`, after its transaction
    /// committed with a new owner.
    pub fn owner_transferred(&self, authz: &Authz, transfer: &OwnerTransfer, ip: IpAddr) {
        let key = &transfer.key;
        for user in transfer
            .previous
            .iter()
            .chain(std::iter::once(&transfer.new_owner))
        {
            self.invalidate(&Invalidation::User(user.clone()));
        }
        self.audit(
            Self::event(
                authz,
                "grant.owner_transfer",
                (key.kind.as_str(), &key.id),
                Some(ip),
            )
            .summary(format!("new owner {}", transfer.new_owner)),
        );
    }
}

/// A checked ownership transfer, see [`Rbac::check_transfer`].
#[derive(Debug, Clone)]
pub struct OwnerTransfer {
    grants: SqlGrantRepo,
    row: GrantRow,
    key: ScopeKey,
    previous: Option<String>,
    new_owner: String,
}

impl OwnerTransfer {
    /// The account that gets the entity.
    pub fn new_owner(&self) -> &str {
        &self.new_owner
    }

    /// Move the owner row: the new owner gets the Admin level and the previous owner's owner
    /// row is removed. `false` without a change when the account already owns the entity; the
    /// caller then only corrects the owner column of the entity. [`DbError::VersionConflict`] when
    /// the owner is no longer the one the transfer was checked against.
    ///
    /// Lock the entity's row in `tx` first, so two transfers run one after another.
    pub async fn apply_in(&self, tx: &mut Tx) -> Result<bool, DbError> {
        let current = self
            .grants
            .owner_of_in(tx, self.key.kind.as_str(), &self.key.id)
            .await?;
        if current != self.previous {
            return Err(DbError::VersionConflict);
        }
        if current.as_deref() == Some(self.new_owner.as_str()) {
            return Ok(false);
        }
        self.grants.set_owner_in(tx, &self.row).await?;
        Ok(true)
    }
}

/// Map a failed transfer transaction to what the caller sees.
pub fn transfer_error(error: DbError) -> ApiError {
    match error {
        DbError::VersionConflict => {
            ApiError::Conflict("the owner was changed by another request, try again".into())
        }
        DbError::Conflict => {
            ApiError::Conflict("the change conflicts with another request, try again".into())
        }
        other => db_error(other),
    }
}

/// The owner row for `key` held by `user_id`.
pub fn owner_row(key: &ScopeKey, user_id: &str, created_by: &str) -> GrantRow {
    GrantRow {
        id: gw_db::new_id(),
        principal: GrantPrincipal::User(user_id.to_owned()),
        permission: ADMIN_LEVEL.to_owned(),
        scope_type: key.kind.as_str().to_owned(),
        scope_id: key.id.clone(),
        owner: true,
        created_by: Some(created_by.to_owned()),
        created_at: timestamp(now()),
    }
}

/// Make `user_id` the owner of the new entity `key` inside the creating transaction. The
/// owner gets the Admin level there. Call [`super::cache::invalidate`] for the user after the
/// transaction commits.
pub async fn grant_owner_in(
    tx: &mut Tx,
    grants: &SqlGrantRepo,
    key: &ScopeKey,
    user_id: &str,
) -> Result<(), DbError> {
    grants
        .set_owner_in(tx, &owner_row(key, user_id, user_id))
        .await
}

/// Levels the actor may grant on `scope`, for share dialogs.
pub fn grantable_levels(authz: &Authz, scope: &Scope) -> BTreeSet<Level> {
    let grants = authz.ceiling_grants();
    Level::ALL
        .iter()
        .copied()
        .filter(|level| !level.verbs_at(scope.kind()).is_empty())
        .filter(|level| ceiling::grant_level(&grants, *level, scope).is_ok())
        .collect()
}
