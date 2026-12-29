//! Invitations: an account holder with `user.manage` invites an address by email, naming the
//! global roles the new account receives; the invited person opens the link and chooses a
//! username and password.
//!
//! Invitations obey the grant ceiling like role assignment does: the Admin role needs an
//! Admin, any other role needs its verbs within the inviter's own. The check runs when the
//! invitation is created or sent again, and once more when it is accepted, against what the
//! inviter holds by then. Nothing here works until SMTP is verified.

use std::net::IpAddr;
use std::sync::Arc;

use gw_db::DbError;
use gw_db::repo::invitations::{
    InvitationRepo, InvitationRow, InvitationWithRoles, SqlInvitationRepo,
};
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo, UserRow};
use secrecy::SecretString;
use serde::Serialize;
use utoipa::ToSchema;

use super::accounts::{actor, normalize_email, normalize_username};
use super::email_tokens::{INVITATION_TTL, email_handle, mail_error, require_ready, token_matches};
use super::password::check_policy;
use super::session::ClientInfo;
use super::stepup::{OperationGroup, require_fresh_mfa};
use super::throttle::Scope;
use super::{AuthError, OpaqueToken, now, timestamp};
use crate::app::AppState;
use crate::audit::{AuditEvent, AuditOutcome};
use crate::email::{Outgoing, Template};
use crate::error::ApiError;
use crate::rbac::ceiling::GRANT_EXCEEDS_ACTOR;
use crate::rbac::manage::{Rbac, audit_actor};
use crate::rbac::{Authz, Principal};

/// Most roles one invitation can name.
pub const MAX_INVITATION_ROLES: usize = 20;

/// A pending invitation. The token is never part of it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct InvitationView {
    /// Invitation id.
    pub id: String,
    /// The invited address.
    pub email: String,
    /// Ids of the global roles the new account receives.
    pub roles: Vec<String>,
    /// Id of the account that invited.
    pub invited_by: String,
    /// When the current link was sent.
    pub created_at: String,
    /// The link stops working at this time.
    pub expires_at: String,
    /// The link has expired; resend the invitation to renew it.
    pub expired: bool,
}

impl InvitationView {
    fn new(found: InvitationWithRoles, at: &str) -> Self {
        let InvitationWithRoles { row, roles } = found;
        Self {
            expired: row.expires_at.as_str() <= at,
            id: row.id,
            email: row.email,
            roles,
            invited_by: row.invited_by,
            created_at: row.created_at,
            expires_at: row.expires_at,
        }
    }
}

/// Invitation operations for one request.
#[derive(Debug)]
pub struct Invitations<'a> {
    state: &'a AppState,
}

impl<'a> Invitations<'a> {
    /// Operations on `state`.
    pub fn new(state: &'a AppState) -> Self {
        Self { state }
    }

    fn repo(&self) -> Result<SqlInvitationRepo, ApiError> {
        Ok(SqlInvitationRepo::new(self.state.db()?.clone()))
    }

    /// Every pending invitation, newest first.
    pub async fn list(&self) -> Result<Vec<InvitationView>, ApiError> {
        let at = timestamp(now());
        let found = self.repo()?.list().await.map_err(AuthError::from)?;
        Ok(found
            .into_iter()
            .map(|item| InvitationView::new(item, &at))
            .collect())
    }

    /// Invite `raw_email` with `role_ids` as the actor `authz`.
    pub async fn create(
        &self,
        authz: &Authz,
        raw_email: &str,
        role_ids: &[String],
        ip: IpAddr,
    ) -> Result<InvitationView, ApiError> {
        let state = self.state;
        let inviter = inviter_id(authz)?;
        require_ready(state).await?;
        let email = normalize_email(raw_email)?;
        let roles = clean_roles(role_ids)?;
        self.check_ceiling(authz, &roles, "user.invite", ip).await?;
        require_fresh_mfa(state, authz, OperationGroup::UsersRoles).await?;
        let users = SqlUserRepo::new(state.db()?.clone());
        if users
            .find_by_login(&email)
            .await
            .map_err(AuthError::from)?
            .is_some()
        {
            return Err(ApiError::Conflict(
                "an account with that address already exists".into(),
            ));
        }

        let issued = now();
        let row = InvitationRow {
            id: gw_db::new_id(),
            email: email.clone(),
            token_hash: Vec::new(),
            invited_by: inviter.to_owned(),
            created_at: timestamp(issued),
            expires_at: timestamp(issued + INVITATION_TTL),
        };
        let found = self.store(row, roles, authz, true).await?;
        state.auth.audit(
            AuditEvent::new("user.invite", audit_actor(authz))
                .target("invitation", &found.row.id)
                .ip(ip)
                .summary(format!("invited {email} with {} roles", found.roles.len())),
        );
        Ok(InvitationView::new(found, &timestamp(now())))
    }

    /// Send invitation `id` again with a new link, as the actor `authz`.
    pub async fn resend(
        &self,
        authz: &Authz,
        id: &str,
        ip: IpAddr,
    ) -> Result<InvitationView, ApiError> {
        let state = self.state;
        inviter_id(authz)?;
        require_ready(state).await?;
        let found = self
            .repo()?
            .get(id)
            .await
            .map_err(AuthError::from)?
            .ok_or_else(|| ApiError::not_found("not found"))?;
        self.check_ceiling(authz, &found.roles, "user.invite_resend", ip)
            .await?;
        require_fresh_mfa(state, authz, OperationGroup::UsersRoles).await?;
        let issued = now();
        let mut row = found.row;
        row.created_at = timestamp(issued);
        row.expires_at = timestamp(issued + INVITATION_TTL);
        let found = self.store(row, found.roles, authz, false).await?;
        state.auth.audit(
            AuditEvent::new("user.invite_resend", audit_actor(authz))
                .target("invitation", &found.row.id)
                .ip(ip)
                .summary(format!("invitation to {} sent again", found.row.email)),
        );
        Ok(InvitationView::new(found, &timestamp(now())))
    }

    /// Revoke invitation `id`; 404 when there is none.
    pub async fn revoke(&self, authz: &Authz, id: &str, ip: IpAddr) -> Result<(), ApiError> {
        let db = self.state.db()?;
        let invited = self.repo()?.get(id).await.map_err(AuthError::from)?;
        let (repo, key) = (self.repo()?, id.to_owned());
        let removed = db
            .tx(move |tx| Box::pin(async move { repo.delete_in(tx, &key).await }))
            .await
            .map_err(AuthError::from)?;
        if !removed {
            return Err(ApiError::not_found("not found"));
        }
        self.state.auth.audit(
            AuditEvent::new("user.invite_revoke", audit_actor(authz))
                .target("invitation", id)
                .ip(ip)
                .summary(invited.map_or_else(
                    || "revoked an invitation".to_owned(),
                    |found| {
                        format!(
                            "revoked the invitation of {}",
                            crate::audit::summary::label(&found.row.email)
                        )
                    },
                )),
        );
        Ok(())
    }

    /// Create or renew the invitation `row` with a fresh token and queue its email, in one
    /// transaction. `create` inserts the row (replacing an expired invitation of the same
    /// address); otherwise the row exists and gets the new token.
    async fn store(
        &self,
        mut row: InvitationRow,
        roles: Vec<String>,
        authz: &Authz,
        create: bool,
    ) -> Result<InvitationWithRoles, ApiError> {
        let state = self.state;
        let db = state.db()?;
        let service = email_handle(state)?;
        let token = OpaqueToken::generate()?;
        row.token_hash = token.hash().to_vec();
        let name = display_name(db, inviter_id(authz)?).await?;
        let prepared = service
            .prepare(
                Outgoing::new(Template::Invitation, row.email.as_str())
                    .var("invited_by", name)
                    .secret("token", token.to_hex().as_str()),
            )
            .map_err(mail_error)?;
        let (repo, outbox) = (self.repo()?, Arc::clone(&service));
        let (insert, role_list, at) = (row.clone(), roles.clone(), timestamp(now()));
        db.tx(move |tx| {
            Box::pin(async move {
                if create {
                    repo.delete_expired_for_email_in(tx, &insert.email, &at)
                        .await?;
                    repo.insert_in(tx, &insert, &role_list).await?;
                } else if !repo
                    .replace_token_in(
                        tx,
                        &insert.id,
                        &insert.token_hash,
                        &insert.created_at,
                        &insert.expires_at,
                    )
                    .await?
                {
                    return Err(DbError::NotFound);
                }
                outbox.enqueue_in(tx, &prepared).await?;
                Ok(())
            })
        })
        .await
        .map_err(|error| match error {
            DbError::Conflict => ApiError::Conflict(
                "that address already has a pending invitation; resend or revoke it".into(),
            ),
            DbError::NotFound => ApiError::not_found("not found"),
            other => AuthError::from(other).into(),
        })?;
        service.wake();
        Ok(InvitationWithRoles { row, roles })
    }

    /// 403 `grant_exceeds_actor` unless the actor may confer every role; the refusal is
    /// audited as `action`.
    async fn check_ceiling(
        &self,
        authz: &Authz,
        roles: &[String],
        action: &'static str,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        let result = Rbac::new(self.state)?
            .check_conferrable_roles(&authz.ceiling_grants(), roles)
            .await;
        if let Err(error) = &result
            && error.code() == GRANT_EXCEEDS_ACTOR
        {
            self.state.auth.audit(
                AuditEvent::new(action, audit_actor(authz))
                    .outcome(AuditOutcome::Denied)
                    .ip(ip)
                    .summary(error.to_string()),
            );
        }
        result.map(|_| ())
    }

    /// Create the account an invitation offers.
    ///
    /// The invitation must be live and its inviter must still be an enabled person who
    /// holds what the invited roles confer; the roles are assigned in the same transaction
    /// that uses the invitation up, so a refusal leaves the invitation in place.
    pub async fn accept(
        &self,
        token: &str,
        raw_username: &str,
        password: &SecretString,
        client: &ClientInfo,
    ) -> Result<UserRow, ApiError> {
        let state = self.state;
        state
            .auth
            .throttle
            .hit_ip(Scope::Reset, client.ip)
            .map_err(|retry_after| AuthError::Throttled { retry_after })?;
        require_ready(state).await?;
        let username = normalize_username(raw_username)?;
        check_policy(password)?;
        let invalid = || ApiError::Validation("the invitation is invalid or has expired".into());
        let token = OpaqueToken::parse(token.trim()).ok_or_else(invalid)?;
        let hash = token.hash();
        let at = timestamp(now());
        let found = self
            .repo()?
            .find_by_token(&hash)
            .await
            .map_err(AuthError::from)?
            .filter(|found| {
                token_matches(&found.row.token_hash, &token) && found.row.expires_at > at
            })
            .ok_or_else(invalid)?;

        let db = state.db()?;
        let users = SqlUserRepo::new(db.clone());
        let inviter = match users.get(&found.row.invited_by).await {
            Ok(inviter) if !inviter.disabled && inviter.kind == UserKind::User => inviter,
            Ok(_) | Err(DbError::NotFound) => return Err(invalid()),
            Err(other) => return Err(AuthError::from(other).into()),
        };
        let rbac = Rbac::new(state)?;
        let held = rbac.effective(&inviter.id).await?;
        if let Err(error) = rbac.check_conferrable_roles(&held, &found.roles).await {
            state.auth.audit(
                AuditEvent::new("user.invite_accept", crate::audit::AuditActor::Anonymous)
                    .target("invitation", &found.row.id)
                    .outcome(AuditOutcome::Denied)
                    .ip(client.ip)
                    .summary(error.to_string()),
            );
            return Err(error);
        }

        let password_hash = state.auth.passwords.hash(password).await?;
        let user = UserRow {
            id: gw_db::new_id(),
            display_name: raw_username.trim().to_owned(),
            username,
            email: Some(found.row.email.clone()),
            email_verified_at: Some(at.clone()),
            kind: UserKind::User,
            disabled: false,
            password_hash: Some(password_hash),
            created_at: at.clone(),
            updated_at: at.clone(),
        };
        let (invitations, roles, insert) =
            (self.repo()?, SqlRoleRepo::new(db.clone()), user.clone());
        let invite = db
            .tx(move |tx| {
                Box::pin(async move {
                    let Some(invite) = invitations.take_in(tx, &hash, &at).await? else {
                        return Ok(None);
                    };
                    users.create_in(tx, &insert).await?;
                    for role in &invite.roles {
                        roles
                            .assign_in(tx, &insert.id, role, &insert.created_at)
                            .await?;
                    }
                    Ok(Some(invite))
                })
            })
            .await
            .map_err(|error| match error {
                DbError::Conflict => {
                    ApiError::Conflict("that username or email address is already taken".into())
                }
                other => AuthError::from(other).into(),
            })?;
        let Some(invite) = invite else {
            return Err(invalid());
        };
        state.auth.audit(
            AuditEvent::new("user.invite_accept", actor(&user))
                .target("user", &user.id)
                .ip(client.ip)
                .summary(format!(
                    "invitation {} accepted with {} roles",
                    invite.row.id,
                    invite.roles.len()
                )),
        );
        Ok(user)
    }
}

/// The id of the person acting; only people invite.
fn inviter_id(authz: &Authz) -> Result<&str, ApiError> {
    match &authz.principal {
        Principal::User { id, .. } => Ok(id),
        _ => Err(ApiError::Forbidden(
            "only a person can send invitations".into(),
        )),
    }
}

async fn display_name(db: &gw_db::Db, user_id: &str) -> Result<String, ApiError> {
    Ok(SqlUserRepo::new(db.clone())
        .get(user_id)
        .await
        .map_err(AuthError::from)?
        .display_name)
}

/// Trim, deduplicate (keeping the order) and bound the role ids of a request.
fn clean_roles(role_ids: &[String]) -> Result<Vec<String>, ApiError> {
    let mut roles: Vec<String> = Vec::new();
    for id in role_ids {
        let id = id.trim();
        if id.is_empty() || id.len() > 64 {
            return Err(ApiError::Validation("a role id is not valid".into()));
        }
        if !roles.iter().any(|known| known == id) {
            roles.push(id.to_owned());
        }
    }
    if roles.len() > MAX_INVITATION_ROLES {
        return Err(ApiError::Validation(format!(
            "an invitation names at most {MAX_INVITATION_ROLES} roles"
        )));
    }
    Ok(roles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_ids_are_trimmed_deduplicated_and_bounded() {
        let ids = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            clean_roles(&ids(&[" a ", "b", "a"])).unwrap(),
            ids(&["a", "b"])
        );
        assert!(clean_roles(&ids(&[""])).is_err());
        assert!(clean_roles(&ids(&[&"x".repeat(65)])).is_err());
        let many: Vec<String> = (0..=MAX_INVITATION_ROLES).map(|n| n.to_string()).collect();
        assert!(clean_roles(&many).is_err());
    }
}
