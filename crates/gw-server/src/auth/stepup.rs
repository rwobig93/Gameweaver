//! Step-up: sensitive operations ask for a recent second factor.
//!
//! [`require_fresh_mfa`] guards an operation of an [`OperationGroup`]. It applies only when
//! the acting session has a second factor (an authenticator, or an identity provider that
//! vouched for one at sign-in); accounts without one are never blocked, so turning step-up
//! on cannot lock anybody out. Admins who want every account covered require enrollment per
//! role. Each group has an Admin-only toggle, `auth.stepup.<group>`, on by default; changing
//! a toggle itself always asks for a fresh second factor ([`require_fresh_mfa_always`]).

use std::time::Duration;

use axum::http::StatusCode;
use gw_db::repo::mfa::{MfaRepo, SqlMfaRepo};

use super::mfa::idp_asserted;
use super::{now, parse_timestamp};
use crate::app::AppState;
use crate::audit::{AuditEvent, AuditOutcome};
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::manage::audit_actor;

/// How long a verification counts as fresh.
pub const FRESH_FOR: Duration = Duration::from_mins(10);
/// Error code of an operation that needs a fresh second factor.
pub const MFA_STEPUP_REQUIRED: &str = "mfa_stepup_required";
/// Prefix of the toggle settings.
pub const SETTING_PREFIX: &str = "auth.stepup.";

/// Sensitive operations that share a step-up toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationGroup {
    /// Applying or rolling back updates, and `updates.*` settings.
    Updates,
    /// Accounts, roles, role assignments and grants.
    UsersRoles,
    /// Minting API tokens, including service-account tokens.
    Tokens,
    /// Stored credentials: Steam accounts, SMTP, identity providers.
    Secrets,
    /// Enrolling and removing hosts.
    Hosts,
}

impl OperationGroup {
    /// Every group.
    pub const ALL: &'static [Self] = &[
        Self::Updates,
        Self::UsersRoles,
        Self::Tokens,
        Self::Secrets,
        Self::Hosts,
    ];

    /// The toggle setting of the group.
    pub fn setting_key(self) -> &'static str {
        match self {
            Self::Updates => "auth.stepup.updates",
            Self::UsersRoles => "auth.stepup.users_roles",
            Self::Tokens => "auth.stepup.tokens",
            Self::Secrets => "auth.stepup.secrets",
            Self::Hosts => "auth.stepup.hosts",
        }
    }
}

/// The 403 `mfa_stepup_required` refusal. `provider` says the second factor came from an
/// identity provider, so the client signs in there again instead of asking for a code.
pub fn stepup_required_error(provider: bool) -> ApiError {
    ApiError::Coded {
        status: StatusCode::FORBIDDEN,
        code: MFA_STEPUP_REQUIRED,
        message: if provider {
            "sign in again with your identity provider to confirm this change".into()
        } else {
            "enter a code from your authenticator app to confirm this change".into()
        },
    }
}

/// Whether the toggle of `group` is on. Missing runtime settings count as on, the default.
fn enabled(state: &AppState, group: OperationGroup) -> bool {
    match state.settings.as_deref() {
        Some(settings) => settings
            .get::<bool>(group.setting_key())
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "cannot read a step-up setting; asking for MFA");
                true
            }),
        None => true,
    }
}

/// Refuse with 403 `mfa_stepup_required` when the group's toggle is on, the session has a
/// second factor, and it was last verified more than [`FRESH_FOR`] ago. The client then
/// sends a code to `POST /api/v1/auth/mfa` and retries.
pub async fn require_fresh_mfa(
    state: &AppState,
    authz: &Authz,
    group: OperationGroup,
) -> Result<(), ApiError> {
    if !enabled(state, group) {
        return Ok(());
    }
    check(state, authz, group.setting_key()).await
}

/// Like [`require_fresh_mfa`] without a toggle, for changes of the step-up toggles.
pub async fn require_fresh_mfa_always(state: &AppState, authz: &Authz) -> Result<(), ApiError> {
    check(state, authz, "auth.stepup").await
}

async fn check(state: &AppState, authz: &Authz, what: &str) -> Result<(), ApiError> {
    let Some(current) = &authz.session else {
        return Ok(());
    };
    let enrolled = SqlMfaRepo::new(state.db()?.clone())
        .is_enabled(&current.user.id)
        .await
        .map_err(ApiError::internal)?;
    let provider = idp_asserted(enrolled, &current.session);
    if !enrolled && !provider {
        return Ok(());
    }
    if fresh(current.session.mfa_verified_at.as_deref(), now()) {
        return Ok(());
    }
    state.auth.audit(
        AuditEvent::new("mfa.stepup", audit_actor(authz))
            .target("user", &current.user.id)
            .outcome(AuditOutcome::Denied)
            .summary(format!("{what}: second factor not fresh")),
    );
    Err(stepup_required_error(provider))
}

/// Whether a verification at `verified_at` is still fresh at `at`.
fn fresh(verified_at: Option<&str>, at: time::OffsetDateTime) -> bool {
    verified_at
        .and_then(parse_timestamp)
        .is_some_and(|verified| verified <= at && at - verified <= FRESH_FOR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::timestamp;
    use crate::settings::SettingsRegistry;

    #[test]
    fn freshness_lasts_ten_minutes() {
        let at = now();
        let text = |d: time::Duration| timestamp(at - d);
        assert!(fresh(Some(&text(time::Duration::ZERO)), at));
        assert!(fresh(Some(&text(time::Duration::minutes(9))), at));
        assert!(!fresh(Some(&text(time::Duration::minutes(11))), at));
        assert!(!fresh(None, at));
        assert!(!fresh(Some("not a time"), at));
        // A time in the future is not trusted.
        assert!(!fresh(
            Some(&timestamp(at + time::Duration::minutes(1))),
            at
        ));
    }

    #[test]
    fn every_group_has_a_registered_admin_only_toggle() {
        let registry = SettingsRegistry::production().build().unwrap();
        for group in OperationGroup::ALL {
            let def = registry.get(group.setting_key()).unwrap();
            assert!(def.admin_only, "{group:?}");
            assert!(def.key.starts_with(SETTING_PREFIX));
        }
    }
}
