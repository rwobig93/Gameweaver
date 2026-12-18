//! Role, assignment, grant and ownership changes, each checked against the actor's grants
//! and the grant ceiling, audited, and followed by cache invalidation.
//!
//! Session rule: when an account's roles or global grants change, its sessions end in the
//! same transaction, except the session making the change, which gets a new id. Role verb
//! edits, grants held by roles and entity grants end no sessions; grants are resolved per
//! request, so the next request sees the change.

use std::collections::BTreeSet;
use std::net::IpAddr;

use gw_db::repo::grants::{
    ADMIN_LEVEL, GLOBAL_SCOPE, GrantPrincipal, GrantRepo, GrantRow, SqlGrantRepo,
};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, RoleRow, SqlRoleRepo};
use gw_db::repo::sessions::{SessionRepo, SqlSessionRepo};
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
use crate::auth::session::{IssuedSession, SessionKey, Sessions};
use crate::auth::{now, timestamp};
use crate::error::ApiError;

const MAX_ROLE_NAME: usize = 64;
const MAX_DESCRIPTION: usize = 256;
const MAX_SCOPE_ID: usize = 128;

/// A role as returned by the API.
#[derive(Debug, Clone, Serialize)]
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
    /// Holders must enrol a second factor.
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
#[derive(Debug, Deserialize)]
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
    /// Holders must enrol a second factor; only Admins may set it.
    #[serde(default)]
    pub require_mfa: bool,
}

/// Body of `PATCH /api/v1/roles/{id}`; absent fields stay unchanged.
#[derive(Debug, Default, Deserialize)]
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
#[derive(Debug, Clone, Serialize)]
pub struct GrantView {
    /// Grant id.
    pub id: String,
    /// `user` or `role`.
    pub principal_type: &'static str,
    /// Account or role id.
    pub principal_id: String,
    /// Verb or `level:<name>`.
    pub permission: String,
    /// `global` or an entity kind.
    pub scope_type: String,
    /// Entity id; empty for global grants.
    pub scope_id: String,
    /// The owner row of the entity.
    pub owner: bool,
    /// Who created it.
    pub created_by: Option<String>,
    /// When.
    pub created_at: String,
}

impl From<GrantRow> for GrantView {
    fn from(row: GrantRow) -> Self {
        Self {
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
#[derive(Debug, Deserialize)]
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
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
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

/// A result plus the new session of the actor when the change affected their own access.
#[derive(Debug)]
pub struct Changed<T> {
    /// The result.
    pub value: T,
    /// Replacement session for the actor, when theirs was rotated.
    pub rotated: Option<IssuedSession>,
}

/// Audit actor for an authorization context.
pub fn audit_actor(authz: &Authz) -> AuditActor {
    match &authz.principal {
        Principal::User { id, username } | Principal::ServiceAccount { id, username } => {
            AuditActor::User {
                id: id.clone(),
                username: username.clone(),
            }
        }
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

    /// After a committed access change of `user_id`: publish the revocation and, when the
    /// actor changed their own access, rotate their session.
    async fn after_access_change(
        &self,
        authz: &Authz,
        user_id: &str,
        keep: Option<SessionKey>,
    ) -> Result<Option<IssuedSession>, ApiError> {
        let sessions = Sessions::new(self.db, &self.state.auth);
        sessions.published_user_revocation(user_id, keep);
        self.invalidate(&Invalidation::User(user_id.to_owned()));
        match (&authz.session, keep) {
            (Some(current), Some(_)) => Ok(Some(sessions.rotate(current).await?)),
            _ => Ok(None),
        }
    }

    /// The actor's session to keep when `user_id` is the actor.
    fn keep_for(authz: &Authz, user_id: &str) -> Option<SessionKey> {
        authz
            .session
            .as_ref()
            .filter(|s| s.user.id == user_id)
            .map(|s| s.key)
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
            Self::event(authz, "role.create", ("role", &id), Some(ip))
                .summary(format!("verbs: {}", strings(&verbs).join(", "))),
        );
        if row.require_mfa {
            self.audit(
                Self::event(authz, "role.require_mfa", ("role", &id), Some(ip))
                    .summary("require_mfa on"),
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
        let mut summary = Vec::new();
        if let Some(verbs) = &new_verbs {
            summary.push(format!("verbs: {}", verbs.join(", ")));
        }
        if next.name != role.name {
            summary.push("renamed".into());
        }
        self.audit(
            Self::event(authz, "role.update", ("role", id), Some(ip)).summary(summary.join("; ")),
        );
        if mfa_changed {
            self.audit(
                Self::event(authz, "role.require_mfa", ("role", id), Some(ip)).summary(
                    if next.require_mfa {
                        "require_mfa on"
                    } else {
                        "require_mfa off"
                    },
                ),
            );
        }
        self.get_role(id).await
    }

    /// Delete a custom role. The actor must hold everything it confers; its holders' sessions
    /// end, except the actor's, which is rotated.
    pub async fn delete_role(
        &self,
        authz: &Authz,
        id: &str,
        ip: IpAddr,
    ) -> Result<Changed<()>, ApiError> {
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
        let keep = authz.session.as_ref().map(|s| (s.user.id.clone(), s.key));
        let (repo, sessions, role_id, affected) = (
            self.roles(),
            SqlSessionRepo::new(self.db.clone()),
            id.to_owned(),
            holders.clone(),
        );
        let keep_in = keep.clone();
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.delete_in(tx, &role_id).await?;
                    for user in &affected {
                        let keep = keep_in.as_ref().filter(|(u, _)| u == user).map(|(_, k)| *k);
                        end_sessions_in(tx, &sessions, user, keep).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(db_error)?;
        self.invalidate(&Invalidation::All);
        let mut rotated = None;
        for user in &holders {
            let keep = Self::keep_for(authz, user);
            if let Some(issued) = self.after_access_change(authz, user, keep).await? {
                rotated = Some(issued);
            }
        }
        self.audit(
            Self::event(authz, "role.delete", ("role", id), Some(ip))
                .summary(format!("{} holders signed out", holders.len())),
        );
        Ok(Changed { value: (), rotated })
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
    ) -> Result<Changed<bool>, ApiError> {
        let (target, role) = self
            .check_assignment(authz, user_id, role_id, "role.assign", ip)
            .await?;
        let keep = Self::keep_for(authz, &target.id);
        let (repo, sessions, uid, rid, at) = (
            self.roles(),
            SqlSessionRepo::new(self.db.clone()),
            target.id.clone(),
            role.id.clone(),
            timestamp(now()),
        );
        let added = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let added = repo.assign_in(tx, &uid, &rid, &at).await?;
                    if added {
                        end_sessions_in(tx, &sessions, &uid, keep).await?;
                    }
                    Ok(added)
                })
            })
            .await
            .map_err(db_error)?;
        let rotated = if added {
            self.audit(
                Self::event(authz, "role.assign", ("user", &target.id), Some(ip))
                    .summary(format!("role {}; sessions revoked", role.name)),
            );
            self.after_access_change(authz, &target.id, keep).await?
        } else {
            None
        };
        Ok(Changed {
            value: added,
            rotated,
        })
    }

    /// Take `role_id` from `user_id`, with the same checks as assigning, and 409
    /// `last_admin` when it would leave no enabled Admin.
    pub async fn unassign_role(
        &self,
        authz: &Authz,
        user_id: &str,
        role_id: &str,
        ip: IpAddr,
    ) -> Result<Changed<bool>, ApiError> {
        let (target, role) = self
            .check_assignment(authz, user_id, role_id, "role.unassign", ip)
            .await?;
        let keep = Self::keep_for(authz, &target.id);
        let (repo, sessions, uid, rid) = (
            self.roles(),
            SqlSessionRepo::new(self.db.clone()),
            target.id.clone(),
            role.id.clone(),
        );
        let removed = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    if rid == ADMIN_ROLE_ID && sole_enabled_admin_in(tx, &repo, &uid).await? {
                        return Ok(None);
                    }
                    let removed = repo.unassign_in(tx, &uid, &rid).await?;
                    if removed {
                        end_sessions_in(tx, &sessions, &uid, keep).await?;
                    }
                    Ok(Some(removed))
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
        let rotated = if removed {
            self.audit(
                Self::event(authz, "role.unassign", ("user", &target.id), Some(ip))
                    .summary(format!("role {}; sessions revoked", role.name)),
            );
            self.after_access_change(authz, &target.id, keep).await?
        } else {
            None
        };
        Ok(Changed {
            value: removed,
            rotated,
        })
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
                    .for_scope(key.kind.as_str(), &key.id)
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
                    .for_principal(&principal)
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
    ) -> Result<Changed<GrantView>, ApiError> {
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
        let rotated = self.write_grant(authz, &row, true).await?;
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
        Ok(Changed {
            value: row.into(),
            rotated,
        })
    }

    /// Insert or delete `row`, ending sessions for global user grants; returns the actor's
    /// rotated session when theirs changed.
    async fn write_grant(
        &self,
        authz: &Authz,
        row: &GrantRow,
        insert: bool,
    ) -> Result<Option<IssuedSession>, ApiError> {
        let account = match &row.principal {
            GrantPrincipal::User(id) if row.scope_type == GLOBAL_SCOPE => Some(id.clone()),
            _ => None,
        };
        let keep = account.as_deref().and_then(|id| Self::keep_for(authz, id));
        let (repo, sessions, grant, ends) = (
            self.grants(),
            SqlSessionRepo::new(self.db.clone()),
            row.clone(),
            account.clone(),
        );
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if insert {
                        repo.create_in(tx, &grant).await?;
                    } else {
                        repo.delete_in(tx, &grant.id).await?;
                    }
                    if let Some(user) = &ends {
                        end_sessions_in(tx, &sessions, user, keep).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(|e| match e {
                DbError::Conflict => ApiError::Conflict("the grant exists".into()),
                other => db_error(other),
            })?;
        match (&row.principal, account) {
            (_, Some(user)) => self.after_access_change(authz, &user, keep).await,
            (GrantPrincipal::User(user), None) => {
                self.invalidate(&Invalidation::User(user.clone()));
                Ok(None)
            }
            (GrantPrincipal::Role(_), None) => {
                self.invalidate(&Invalidation::All);
                Ok(None)
            }
        }
    }

    /// Delete a grant. Owner rows are removed only by transferring ownership.
    pub async fn delete_grant(
        &self,
        authz: &Authz,
        id: &str,
        ip: IpAddr,
    ) -> Result<Changed<()>, ApiError> {
        let row = self.grants().get(id).await.map_err(db_error)?;
        let key = parse_scope(&row.scope_type, Some(&row.scope_id))
            .map_err(|_| ApiError::not_found("not found"))?;
        let Some(permission) = Permission::parse(&row.permission) else {
            // Rows this server cannot interpret are left to an Admin.
            if !authz.is_admin() {
                return Err(ApiError::not_found("not found"));
            }
            let rotated = self.write_grant(authz, &row, false).await?;
            self.audit(Self::event(authz, "grant.delete", ("grant", id), Some(ip)));
            return Ok(Changed { value: (), rotated });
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
        let rotated = self.write_grant(authz, &row, false).await?;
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
        Ok(Changed { value: (), rotated })
    }

    /// Transfer ownership of `scope` to `new_owner_id`. Only the current owner or an Admin
    /// may; Permission-level holders never can. The new owner gets the Admin level there and
    /// the previous owner's owner row is removed.
    pub async fn transfer_owner(
        &self,
        authz: &Authz,
        scope: &Scope,
        new_owner_id: &str,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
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
        let (repo, row) = (
            self.grants(),
            owner_row(key, &owner.id, authz.account_id().unwrap_or("system")),
        );
        self.db
            .tx(move |tx| Box::pin(async move { repo.set_owner_in(tx, &row).await }))
            .await
            .map_err(db_error)?;
        for user in previous.iter().chain(std::iter::once(&owner.id)) {
            self.invalidate(&Invalidation::User(user.clone()));
        }
        self.audit(
            Self::event(
                authz,
                "grant.owner_transfer",
                (key.kind.as_str(), &key.id),
                Some(ip),
            )
            .summary(format!("new owner {}", owner.id)),
        );
        Ok(())
    }
}

/// End the sessions of `user_id` inside `tx`, keeping `keep`.
async fn end_sessions_in(
    tx: &mut Tx,
    sessions: &SqlSessionRepo,
    user_id: &str,
    keep: Option<SessionKey>,
) -> Result<u64, DbError> {
    sessions
        .delete_for_user_in(tx, user_id, keep.as_ref().map(|k| k.0.as_slice()))
        .await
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
