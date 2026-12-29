//! TOTP second factors (RFC 6238), recovery codes and the gate that holds a session back
//! until its second factor is complete.
//!
//! An account has at most one authenticator: a 160-bit secret sealed through the
//! [`SecretStore`] and bound to `user_mfa.totp_secret_id` of its row. Codes are six digits
//! over 30-second steps with HMAC-SHA-1, the default every authenticator app understands;
//! one step of clock skew either way is accepted, and each step is accepted once per
//! account. Ten recovery codes are issued at enrollment and stored as SHA-256 only.
//!
//! The gate is evaluated on every request from the session, the account's enrollment and
//! its roles, so a role that starts requiring MFA applies at the next request without
//! signing anyone out.

use std::net::IpAddr;

use axum::http::StatusCode;
use gw_db::repo::mfa::{MfaRepo, MfaRow, RecoveryCodeRow, SqlMfaRepo};
use gw_db::repo::roles::{RoleRepo, SqlRoleRepo};
use gw_db::repo::sessions::{SessionMfa, SessionRepo, SessionRow, SqlSessionRepo};
use gw_db::repo::users::{UserKind, UserRow};
use gw_db::{Db, DbError};
use secrecy::{ExposeSecret, SecretString};
use totp_rs::{Algorithm, Builder, Secret, Totp};
use zeroize::Zeroizing;

use super::accounts::actor;
use super::oidc::REAUTH_MAX_AGE;
use super::password::MAX_PASSWORD_CHARS;
use super::session::{CurrentSession, IssuedSession, Sessions};
use super::throttle::{Attempt, Scope};
use super::{AuthState, fill_random, now, parse_timestamp, sha256, timestamp};
use crate::app::AppState;
use crate::audit::diff::secret_changed;
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::crypto::{SecretBinding, SecretStore};
use crate::error::ApiError;
use crate::rbac::Authz;

/// Issuer shown by authenticator apps.
pub const ISSUER: &str = "Gameweaver";
/// Recovery codes issued per enrollment.
pub const RECOVERY_CODE_COUNT: usize = 10;
/// Error code of a session that still needs its second factor.
pub const MFA_REQUIRED: &str = "mfa_required";
/// Error code of a session whose account must enroll a second factor first.
pub const MFA_ENROLLMENT_REQUIRED: &str = "mfa_enrollment_required";
/// Error code of a wrong, malformed or already used code.
pub const MFA_INVALID_CODE: &str = "mfa_invalid_code";
/// Error code of an enrollment that needs a recent confirmation at the identity provider.
pub const REAUTH_REQUIRED: &str = "reauth_required";

const SECRET_BYTES: usize = 20;
const DIGITS: u8 = 6;
const STEP_SECS: u64 = 30;
const SKEW_STEPS: u16 = 1;
/// Characters of a recovery code; Crockford base32 has no look-alike letters.
const RECOVERY_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const RECOVERY_CHARS: usize = 10;
/// Longest code text considered, so oversized input is refused before any work.
const MAX_CODE_INPUT: usize = 64;
const RECOVERY_DOMAIN: &[u8] = b"gameweaver recovery code v1\0";

fn binding(user_id: &str) -> SecretBinding<'_> {
    SecretBinding::new("user_mfa", user_id, "totp_secret_id")
}

fn coded(status: StatusCode, code: &'static str, message: &str) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.to_owned(),
    }
}

/// The 403 `mfa_required` refusal.
pub fn mfa_required_error() -> ApiError {
    coded(
        StatusCode::FORBIDDEN,
        MFA_REQUIRED,
        "enter the code from your authenticator app to finish signing in",
    )
}

/// The 403 `mfa_enrollment_required` refusal.
pub fn enrollment_required_error() -> ApiError {
    coded(
        StatusCode::FORBIDDEN,
        MFA_ENROLLMENT_REQUIRED,
        "set up two-factor authentication to continue",
    )
}

fn invalid_code() -> ApiError {
    coded(
        StatusCode::BAD_REQUEST,
        MFA_INVALID_CODE,
        "the code is wrong or was already used",
    )
}

fn db_error(error: DbError) -> ApiError {
    ApiError::internal(error)
}

/// Whether the session confirmed its account at an identity provider within
/// [`REAUTH_MAX_AGE`].
fn reauthenticated_recently(session: &SessionRow) -> bool {
    let at = now();
    session
        .reauthenticated_at
        .as_deref()
        .and_then(parse_timestamp)
        .is_some_and(|t| t <= at && at - t <= REAUTH_MAX_AGE)
}

// --- gate ---

/// Where a session stands with its second factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MfaState {
    /// Nothing is outstanding.
    Satisfied,
    /// The account has an authenticator and the session has not presented a code yet.
    VerificationRequired,
    /// A role of the account requires MFA and the account has none.
    EnrollmentRequired,
}

/// What a route accepts before the session's second factor is complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MfaAllowance {
    /// Nothing: the second factor must be complete.
    Complete,
    /// Sessions that must enroll first, but not sessions waiting for a code.
    Enrollment,
    /// Both: only the route that takes the code.
    SecondFactor,
}

/// The state of `session` for an account that is `enrolled` and whose roles `require_mfa`.
///
/// A session of an account with an authenticator is created unsatisfied and becomes
/// satisfied by a code. A satisfied session with `mfa_verified_at` but no authenticator was
/// vouched for by an identity provider, which also satisfies a role that requires MFA.
pub fn decide(enrolled: bool, session: &SessionRow, require_mfa: bool) -> MfaState {
    if enrolled && !session.mfa_satisfied {
        MfaState::VerificationRequired
    } else if !enrolled && require_mfa && !idp_asserted(enrolled, session) {
        MfaState::EnrollmentRequired
    } else {
        MfaState::Satisfied
    }
}

/// Whether an identity provider vouched for a second factor at sign-in.
pub fn idp_asserted(enrolled: bool, session: &SessionRow) -> bool {
    !enrolled && session.mfa_satisfied && session.mfa_verified_at.is_some()
}

/// The state of `session` read from the database now.
pub async fn state_of(
    db: &Db,
    session: &SessionRow,
    require_mfa: bool,
) -> Result<MfaState, DbError> {
    let enrolled = SqlMfaRepo::new(db.clone())
        .is_enabled(&session.user_id)
        .await?;
    Ok(decide(enrolled, session, require_mfa))
}

/// Refuse the request when the session's second factor is incomplete and the route does
/// not accept that. Principals without a browser session pass.
pub async fn gate(
    state: &AppState,
    authz: &Authz,
    allowance: MfaAllowance,
) -> Result<MfaState, ApiError> {
    let Some(current) = &authz.session else {
        return Ok(MfaState::Satisfied);
    };
    let mfa = state_of(state.db()?, &current.session, authz.grants.require_mfa)
        .await
        .map_err(db_error)?;
    match (mfa, allowance) {
        (MfaState::Satisfied, _)
        | (MfaState::EnrollmentRequired, MfaAllowance::Enrollment | MfaAllowance::SecondFactor)
        | (MfaState::VerificationRequired, MfaAllowance::SecondFactor) => Ok(mfa),
        (MfaState::VerificationRequired, _) => Err(mfa_required_error()),
        (MfaState::EnrollmentRequired, MfaAllowance::Complete) => Err(enrollment_required_error()),
    }
}

/// How a sign-in authenticated the user, for the new session's second-factor state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    /// A local password (or first-run setup).
    Password,
    /// An identity provider; `mfa_asserted` when the provider is trusted for MFA and its
    /// token passed [`IdpMfaPolicy::accepts`].
    IdentityProvider {
        /// The provider vouched for a second factor.
        mfa_asserted: bool,
    },
}

/// When an identity provider's sign-in counts as a second factor.
#[derive(Debug, Clone, Copy, Default)]
pub struct IdpMfaPolicy<'a> {
    /// The provider is trusted to enforce MFA.
    pub satisfies_mfa: bool,
    /// When not empty, the token's `amr` must contain one of these.
    pub required_amr: &'a [String],
    /// When set, the token's `acr` must equal it.
    pub required_acr: Option<&'a str>,
}

impl IdpMfaPolicy<'_> {
    /// Whether a token with `amr` and `acr` counts as a second factor. A provider that
    /// names neither `amr` values nor an `acr` never counts: signing in alone proves nothing
    /// about a second factor.
    pub fn accepts(&self, amr: &[String], acr: Option<&str>) -> bool {
        if !self.satisfies_mfa || (self.required_amr.is_empty() && self.required_acr.is_none()) {
            return false;
        }
        let methods_match =
            self.required_amr.is_empty() || self.required_amr.iter().any(|want| amr.contains(want));
        let class_matches = self.required_acr.is_none_or(|want| acr == Some(want));
        methods_match && class_matches
    }
}

/// The second-factor columns of a new session of `user`.
pub async fn initial_state(
    db: &Db,
    user: &UserRow,
    sign_in: SignIn,
    at: &str,
) -> Result<(SessionMfa, MfaState), DbError> {
    if let SignIn::IdentityProvider { mfa_asserted: true } = sign_in {
        let state = SessionMfa {
            satisfied: true,
            enrollment_required: false,
            verified_at: Some(at.to_owned()),
        };
        return Ok((state, MfaState::Satisfied));
    }
    let enrolled = SqlMfaRepo::new(db.clone()).is_enabled(&user.id).await?;
    let require = SqlRoleRepo::new(db.clone())
        .roles_of_user(&user.id)
        .await?
        .iter()
        .any(|role| role.require_mfa);
    let columns = SessionMfa {
        satisfied: !enrolled,
        enrollment_required: !enrolled && require,
        verified_at: None,
    };
    let mfa = if enrolled {
        MfaState::VerificationRequired
    } else if require {
        MfaState::EnrollmentRequired
    } else {
        MfaState::Satisfied
    };
    Ok((columns, mfa))
}

// --- TOTP and recovery codes ---

fn unix_now() -> u64 {
    u64::try_from(now().unix_timestamp()).unwrap_or(0)
}

fn totp(secret: Secret, account: &str) -> Result<Totp, ApiError> {
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_digits(DIGITS)
        .with_skew(SKEW_STEPS)
        .with_step_duration(STEP_SECS)
        .with_secret(secret)
        .with_issuer(Some(ISSUER))
        .with_account_name(account)
        .build()
        .map_err(|e| ApiError::internal(anyhow::anyhow!("cannot build the TOTP: {e}")))
}

/// The six digits of `input` with spaces removed, or `None` when it is not a code.
fn clean_code(input: &str) -> Option<Zeroizing<String>> {
    if input.len() > MAX_CODE_INPUT {
        return None;
    }
    let digits: Zeroizing<String> = Zeroizing::new(input.chars().filter(|c| *c != ' ').collect());
    (digits.len() == usize::from(DIGITS) && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some(digits)
}

/// The time step a valid `code` belongs to at `at`.
fn matching_step(totp: &Totp, code: &str, at: u64) -> Option<i64> {
    let code = clean_code(code)?;
    totp.check(&code, at)
        .and_then(|step| i64::try_from(step).ok())
}

/// A recovery code shown to the user once, as `xxxxx-xxxxx`.
fn new_recovery_code() -> Result<(Zeroizing<String>, [u8; 32]), ApiError> {
    let mut raw = Zeroizing::new([0_u8; RECOVERY_CHARS]);
    fill_random(raw.as_mut_slice())?;
    let mut text = Zeroizing::new(String::with_capacity(RECOVERY_CHARS + 1));
    for (index, byte) in raw.iter().enumerate() {
        if index == RECOVERY_CHARS / 2 {
            text.push('-');
        }
        text.push(char::from(RECOVERY_ALPHABET[usize::from(byte & 0x1f)]));
    }
    let hash = normalize_recovery_code(&text)
        .map(|clean| recovery_hash(&clean))
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("generated an invalid recovery code")))?;
    Ok((text, hash))
}

/// Lowercase without separators, reading the look-alikes `o`, `i` and `l` as digits;
/// `None` when it cannot be a recovery code.
fn normalize_recovery_code(input: &str) -> Option<Zeroizing<String>> {
    if input.len() > MAX_CODE_INPUT {
        return None;
    }
    let mut out = Zeroizing::new(String::with_capacity(RECOVERY_CHARS));
    for c in input.chars() {
        let c = match c.to_ascii_lowercase() {
            ' ' | '-' => continue,
            'o' => '0',
            'i' | 'l' => '1',
            other => other,
        };
        if !c.is_ascii() || !RECOVERY_ALPHABET.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    (out.len() == RECOVERY_CHARS).then_some(out)
}

fn recovery_hash(normalized: &str) -> [u8; 32] {
    let mut input = Zeroizing::new(Vec::with_capacity(RECOVERY_DOMAIN.len() + normalized.len()));
    input.extend_from_slice(RECOVERY_DOMAIN);
    input.extend_from_slice(normalized.as_bytes());
    sha256(&input)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(a, b).is_ok()
}

// --- service ---

/// Proof of the second factor: a TOTP code or a recovery code.
#[derive(Debug)]
pub enum Proof {
    /// Six digits from the authenticator app.
    Code(Zeroizing<String>),
    /// One of the recovery codes.
    RecoveryCode(Zeroizing<String>),
}

/// A new authenticator waiting for its first code. Shown once.
pub struct Enrollment {
    /// The secret in base32 for manual entry.
    pub secret: Zeroizing<String>,
    /// The `otpauth://` URI the QR code carries.
    pub otpauth_uri: Zeroizing<String>,
    /// The QR code as SVG.
    pub qr_svg: Zeroizing<String>,
}

impl std::fmt::Debug for Enrollment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Enrollment([redacted])")
    }
}

/// The second-factor state of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MfaStatus {
    /// An authenticator is confirmed.
    pub enabled: bool,
    /// An enrollment was begun and waits for its first code.
    pub pending: bool,
    /// When the authenticator was confirmed.
    pub enabled_at: Option<String>,
    /// Recovery codes not used yet.
    pub recovery_codes_left: usize,
}

/// Second-factor operations over one database.
#[derive(Debug)]
pub struct Mfa<'a> {
    db: &'a Db,
    auth: &'a AuthState,
}

impl<'a> Mfa<'a> {
    /// Operations on `db`.
    pub fn new(db: &'a Db, auth: &'a AuthState) -> Self {
        Self { db, auth }
    }

    fn repo(&self) -> SqlMfaRepo {
        SqlMfaRepo::new(self.db.clone())
    }

    fn sessions(&self) -> Sessions<'_> {
        Sessions::new(self.db, self.auth)
    }

    fn event(action: &'static str, current: &CurrentSession, ip: IpAddr) -> AuditEvent {
        AuditEvent::new(action, actor(&current.user))
            .target("user", &current.user.id)
            .ip(ip)
    }

    /// The second-factor state of `user_id`.
    pub async fn status(&self, user_id: &str) -> Result<MfaStatus, ApiError> {
        let row = self.repo().get(user_id).await.map_err(db_error)?;
        let left = match &row {
            Some(row) if row.enabled() => self
                .repo()
                .unused_recovery_codes(user_id)
                .await
                .map_err(db_error)?
                .len(),
            _ => 0,
        };
        Ok(MfaStatus {
            enabled: row.as_ref().is_some_and(MfaRow::enabled),
            pending: row.as_ref().is_some_and(|r| !r.enabled()),
            enabled_at: row.and_then(|r| r.enabled_at),
            recovery_codes_left: left,
        })
    }

    /// Start enrolling a new authenticator, replacing one that is still pending. An account
    /// with a password must present it; one without must have confirmed itself at its
    /// identity provider within [`REAUTH_MAX_AGE`]. Refused with 409 `mfa_already_enabled`
    /// while one is confirmed.
    pub async fn begin(
        &self,
        current: &CurrentSession,
        store: &SecretStore,
        password: Option<&SecretString>,
        ip: IpAddr,
    ) -> Result<Enrollment, ApiError> {
        let user = &current.user;
        if user.kind != UserKind::User {
            return Err(ApiError::Validation(
                "service accounts have no second factor".into(),
            ));
        }
        self.require_ownership(current, password, ip).await?;
        let mut bytes = Zeroizing::new([0_u8; SECRET_BYTES]);
        fill_random(bytes.as_mut_slice())?;
        let totp = totp(Secret::new_stack(*bytes), &user.username)?;
        let encoded = Zeroizing::new(totp.secret().to_base32());
        let otpauth_uri = Zeroizing::new(
            totp.to_url()
                .map_err(|e| ApiError::internal(anyhow::anyhow!("cannot build the URI: {e}")))?,
        );
        let qr_svg = qr_svg(&otpauth_uri)?;
        let sealed = store
            .seal_row(&binding(&user.id), &encoded)
            .map_err(ApiError::internal)?;
        let row = MfaRow {
            user_id: user.id.clone(),
            totp_secret_id: sealed.id.clone(),
            enabled_at: None,
            last_used_step: None,
            created_at: timestamp(now()),
        };
        let (repo, store) = (self.repo(), store.clone());
        let begun = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    match repo.get_in(tx, &row.user_id).await? {
                        Some(existing) if existing.enabled() => return Ok(false),
                        Some(_) => {
                            repo.delete_in(tx, &row.user_id).await?;
                        }
                        None => {}
                    }
                    store.insert_in(tx, &sealed).await?;
                    repo.insert_in(tx, &row).await?;
                    Ok(true)
                })
            })
            .await
            .map_err(db_error)?;
        if !begun {
            return Err(coded(
                StatusCode::CONFLICT,
                "mfa_already_enabled",
                "two-factor authentication is already on; turn it off first to replace the authenticator",
            ));
        }
        self.auth.audit(
            Self::event("mfa.enroll_begin", current, ip)
                .summary("started setting up an authenticator"),
        );
        Ok(Enrollment {
            secret: encoded,
            otpauth_uri,
            qr_svg,
        })
    }

    /// Check that the person at the keyboard owns the account before an enrollment starts:
    /// the current password, or a recent provider re-authentication when there is no password.
    async fn require_ownership(
        &self,
        current: &CurrentSession,
        password: Option<&SecretString>,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        let user = &current.user;
        let Some(stored) = user.password_hash.as_deref() else {
            if reauthenticated_recently(&current.session) {
                return Ok(());
            }
            self.auth.audit(
                Self::event("mfa.enroll_begin", current, ip)
                    .outcome(AuditOutcome::Denied)
                    .summary("no recent re-authentication at the identity provider"),
            );
            return Err(coded(
                StatusCode::FORBIDDEN,
                REAUTH_REQUIRED,
                "sign in again, or re-authenticate at your identity provider, to set up two-factor authentication",
            ));
        };
        let limited = |retry_after: std::time::Duration| ApiError::RateLimited {
            retry_after_secs: Some(retry_after.as_secs().max(1)),
        };
        let throttle = &self.auth.throttle;
        throttle
            .hit_ip(Scope::PasswordChange, ip)
            .map_err(limited)?;
        let attempt = throttle
            .reserve_account(Scope::PasswordChange, &user.id)
            .map_err(limited)?;
        let verified =
            match password.filter(|p| p.expose_secret().chars().count() <= MAX_PASSWORD_CHARS) {
                Some(password) => match self.auth.passwords.verify(password, Some(stored)).await {
                    Ok(verified) => verified.ok,
                    Err(error) => {
                        attempt.release();
                        return Err(error.into());
                    }
                },
                None => false,
            };
        if !verified {
            attempt.fail();
            self.auth.audit(
                Self::event("mfa.enroll_begin", current, ip)
                    .outcome(AuditOutcome::Denied)
                    .summary("current password incorrect"),
            );
            return Err(ApiError::Validation(
                "the current password is incorrect".into(),
            ));
        }
        attempt.succeed();
        Ok(())
    }

    /// Count an attempt from the address and reserve one against the account and the session;
    /// refuse while any of them is backing off.
    fn throttle(&self, current: &CurrentSession, ip: IpAddr) -> Result<Attempt<'a>, ApiError> {
        let throttle = &self.auth.throttle;
        let limited = |retry_after: std::time::Duration| ApiError::RateLimited {
            retry_after_secs: Some(retry_after.as_secs().max(1)),
        };
        throttle.hit_ip(Scope::Mfa, ip).map_err(limited)?;
        throttle
            .reserve_accounts(
                Scope::Mfa,
                &[current.user.id.as_str(), session_subject(current).as_str()],
            )
            .map_err(limited)
    }

    /// Check `proof` under `attempt`. An error releases the attempt: `check_proof` only fails
    /// before a proof is compared or after it matched, never after a wrong one.
    async fn settle_proof(
        &self,
        attempt: Attempt<'a>,
        current: &CurrentSession,
        store: &SecretStore,
        proof: &Proof,
        action: &'static str,
        ip: IpAddr,
    ) -> Result<&'static str, ApiError> {
        match self.check_proof(current, store, proof).await {
            Ok(Some(kind)) => {
                attempt.succeed();
                Ok(kind)
            }
            Ok(None) => Err(self.refused(attempt, current, action, ip)),
            Err(error) => {
                attempt.release();
                Err(error)
            }
        }
    }

    fn refused(
        &self,
        attempt: Attempt<'a>,
        current: &CurrentSession,
        action: &'static str,
        ip: IpAddr,
    ) -> ApiError {
        attempt.fail();
        self.auth.audit(
            Self::event(action, current, ip)
                .outcome(AuditOutcome::Denied)
                .summary("invalid code"),
        );
        invalid_code()
    }

    async fn load_totp(
        &self,
        store: &SecretStore,
        row: &MfaRow,
        user: &UserRow,
    ) -> Result<Totp, ApiError> {
        let text = store
            .open(&row.totp_secret_id, &binding(&user.id))
            .await
            .map_err(ApiError::internal)?;
        let secret = Secret::try_from_base32(text.expose_secret())
            .map_err(|_| ApiError::internal(anyhow::anyhow!("stored TOTP secret is not base32")))?;
        totp(secret, &user.username)
    }

    /// Confirm the pending authenticator with its first code. Every other session of the
    /// account ends, this one counts as verified, and the recovery codes are returned once.
    pub async fn confirm(
        &self,
        current: &CurrentSession,
        store: &SecretStore,
        code: &str,
        ip: IpAddr,
    ) -> Result<Vec<Zeroizing<String>>, ApiError> {
        let attempt = self.throttle(current, ip)?;
        let user = &current.user;
        let pending = async {
            let row = match self.repo().get(&user.id).await.map_err(db_error)? {
                Some(row) if !row.enabled() => row,
                _ => {
                    return Err(coded(
                        StatusCode::CONFLICT,
                        "mfa_not_pending",
                        "begin the enrollment first",
                    ));
                }
            };
            self.load_totp(store, &row, user).await
        }
        .await;
        let totp = match pending {
            Ok(totp) => totp,
            Err(error) => {
                attempt.release();
                return Err(error);
            }
        };
        let Some(step) = matching_step(&totp, code, unix_now()) else {
            return Err(self.refused(attempt, current, "mfa.enable", ip));
        };
        attempt.succeed();
        let (codes, rows) = recovery_rows(&user.id)?;
        let at = timestamp(now());
        let (repo, sessions) = (self.repo(), SqlSessionRepo::new(self.db.clone()));
        let (id, key, when) = (user.id.clone(), current.key, at.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.enable_in(tx, &id, &when, step).await?;
                    repo.replace_recovery_codes_in(tx, &id, &rows).await?;
                    sessions.set_mfa_in(tx, &key.0, &verified(&when)).await?;
                    sessions.delete_for_user_in(tx, &id, Some(&key.0)).await
                })
            })
            .await
            .map_err(|e| match e {
                DbError::NotFound => coded(
                    StatusCode::CONFLICT,
                    "mfa_not_pending",
                    "begin the enrollment first",
                ),
                other => db_error(other),
            })?;
        self.sessions()
            .published_user_revocation(&user.id, Some(current.key));
        self.auth.audit(
            Self::event("mfa.enable", current, ip)
                .changes(secret_changed("totp_secret"))
                .summary("authenticator confirmed; other sessions revoked"),
        );
        Ok(codes)
    }

    /// Check `proof` for the account of `current`: a TOTP code of a step not used before,
    /// or an unused recovery code, which is then used up.
    async fn check_proof(
        &self,
        current: &CurrentSession,
        store: &SecretStore,
        proof: &Proof,
    ) -> Result<Option<&'static str>, ApiError> {
        let user = &current.user;
        let row = match self.repo().get(&user.id).await.map_err(db_error)? {
            Some(row) if row.enabled() => row,
            _ => {
                return Err(coded(
                    StatusCode::CONFLICT,
                    "mfa_not_enabled",
                    "two-factor authentication is not on for this account",
                ));
            }
        };
        match proof {
            Proof::Code(code) => {
                let totp = self.load_totp(store, &row, user).await?;
                let Some(step) = matching_step(&totp, code, unix_now()) else {
                    return Ok(None);
                };
                let accepted = self
                    .repo()
                    .accept_step(&user.id, step)
                    .await
                    .map_err(db_error)?;
                Ok(accepted.then_some("code"))
            }
            Proof::RecoveryCode(text) => {
                let Some(clean) = normalize_recovery_code(text) else {
                    return Ok(None);
                };
                let hash = recovery_hash(&clean);
                let unused = self
                    .repo()
                    .unused_recovery_codes(&user.id)
                    .await
                    .map_err(db_error)?;
                // Compare against every stored code so timing does not reveal a partial match.
                let mut found = None;
                for code in &unused {
                    if constant_time_eq(&code.code_hash, &hash) && found.is_none() {
                        found = Some(code.id.clone());
                    }
                }
                let Some(id) = found else {
                    return Ok(None);
                };
                let marked = self
                    .repo()
                    .use_recovery_code(&id, &timestamp(now()))
                    .await
                    .map_err(db_error)?;
                Ok(marked.then_some("recovery code"))
            }
        }
    }

    /// Present the second factor for the session of `current`: completes a sign-in that
    /// waits for it, or refreshes the verification time for step-up. The session gets a
    /// new id.
    pub async fn verify(
        &self,
        current: &CurrentSession,
        store: &SecretStore,
        proof: &Proof,
        ip: IpAddr,
    ) -> Result<IssuedSession, ApiError> {
        let attempt = self.throttle(current, ip)?;
        let kind = self
            .settle_proof(attempt, current, store, proof, "mfa.verify", ip)
            .await?;
        let issued = self
            .sessions()
            .mark_mfa_verified(current, &timestamp(now()))
            .await?;
        let action = if matches!(proof, Proof::RecoveryCode(_)) {
            "mfa.recovery_code_used"
        } else {
            "mfa.verify"
        };
        self.auth
            .audit(Self::event(action, current, ip).summary(format!("verified with a {kind}")));
        Ok(issued)
    }

    /// Turn the second factor off with a current code. Refused with 409
    /// `mfa_required_by_role` while a role of the account requires MFA. Every other session
    /// of the account ends.
    pub async fn disable(
        &self,
        current: &CurrentSession,
        store: &SecretStore,
        proof: &Proof,
        require_mfa: bool,
        ip: IpAddr,
    ) -> Result<(), ApiError> {
        if require_mfa {
            return Err(coded(
                StatusCode::CONFLICT,
                "mfa_required_by_role",
                "a role of this account requires two-factor authentication",
            ));
        }
        let attempt = self.throttle(current, ip)?;
        self.settle_proof(attempt, current, store, proof, "mfa.disable", ip)
            .await?;
        let (repo, sessions) = (self.repo(), SqlSessionRepo::new(self.db.clone()));
        let (id, key) = (current.user.id.clone(), current.key);
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    repo.delete_in(tx, &id).await?;
                    repo.delete_recovery_codes_in(tx, &id).await?;
                    // Without an authenticator a verification time would read as an identity
                    // provider's assertion, so it is cleared.
                    sessions
                        .set_mfa_in(
                            tx,
                            &key.0,
                            &SessionMfa {
                                satisfied: true,
                                enrollment_required: false,
                                verified_at: None,
                            },
                        )
                        .await?;
                    sessions.delete_for_user_in(tx, &id, Some(&key.0)).await
                })
            })
            .await
            .map_err(db_error)?;
        self.sessions()
            .published_user_revocation(&current.user.id, Some(current.key));
        self.auth.audit(
            Self::event("mfa.disable", current, ip)
                .changes(secret_changed("totp_secret"))
                .summary("authenticator removed; other sessions revoked"),
        );
        Ok(())
    }

    /// Replace the recovery codes after a current TOTP code; returns the new codes once.
    pub async fn regenerate_recovery_codes(
        &self,
        current: &CurrentSession,
        store: &SecretStore,
        code: &str,
        ip: IpAddr,
    ) -> Result<Vec<Zeroizing<String>>, ApiError> {
        let attempt = self.throttle(current, ip)?;
        let proof = Proof::Code(Zeroizing::new(code.to_owned()));
        self.settle_proof(attempt, current, store, &proof, "mfa.recovery_codes", ip)
            .await?;
        let (codes, rows) = recovery_rows(&current.user.id)?;
        let (repo, id) = (self.repo(), current.user.id.clone());
        self.db
            .tx(move |tx| {
                Box::pin(async move { repo.replace_recovery_codes_in(tx, &id, &rows).await })
            })
            .await
            .map_err(db_error)?;
        self.auth.audit(
            Self::event("mfa.recovery_codes", current, ip)
                .changes(secret_changed("recovery_codes"))
                .summary("recovery codes replaced"),
        );
        Ok(codes)
    }

    /// Remove every second factor of `user_id` and end all of its sessions; used by admins
    /// and the recovery CLI. Returns whether an authenticator existed.
    ///
    /// Callers acting for a signed-in user check the grant ceiling first.
    pub async fn reset(
        &self,
        user_id: &str,
        by: AuditActor,
        ip: Option<IpAddr>,
    ) -> Result<(bool, u64), ApiError> {
        let (repo, sessions, id) = (
            self.repo(),
            SqlSessionRepo::new(self.db.clone()),
            user_id.to_owned(),
        );
        let (had, ended) = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let had = repo.delete_in(tx, &id).await?;
                    repo.delete_recovery_codes_in(tx, &id).await?;
                    let ended = sessions.delete_for_user_in(tx, &id, None).await?;
                    Ok((had, ended))
                })
            })
            .await
            .map_err(db_error)?;
        self.sessions().published_user_revocation(user_id, None);
        let mut event = AuditEvent::new("mfa.reset", by)
            .target("user", user_id)
            .summary(format!(
                "second factors {}; {ended} sessions revoked",
                if had { "removed" } else { "were not set up" }
            ));
        if had {
            event = event.changes(secret_changed("totp_secret"));
        }
        if let Some(ip) = ip {
            event = event.ip(ip);
        }
        self.auth.audit(event);
        Ok((had, ended))
    }
}

/// The throttle key of one session; never the id itself.
fn session_subject(current: &CurrentSession) -> String {
    format!("session:{}", super::hex(&current.key.0[..12]))
}

/// The session columns after a successful verification at `at`.
pub fn verified(at: &str) -> SessionMfa {
    SessionMfa {
        satisfied: true,
        enrollment_required: false,
        verified_at: Some(at.to_owned()),
    }
}

fn recovery_rows(
    user_id: &str,
) -> Result<(Vec<Zeroizing<String>>, Vec<RecoveryCodeRow>), ApiError> {
    let created_at = timestamp(now());
    let mut codes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    let mut rows = Vec::with_capacity(RECOVERY_CODE_COUNT);
    for _ in 0..RECOVERY_CODE_COUNT {
        let (code, hash) = new_recovery_code()?;
        codes.push(code);
        rows.push(RecoveryCodeRow {
            id: gw_db::new_id(),
            user_id: user_id.to_owned(),
            code_hash: hash.to_vec(),
            used_at: None,
            created_at: created_at.clone(),
        });
    }
    Ok((codes, rows))
}

fn qr_svg(uri: &str) -> Result<Zeroizing<String>, ApiError> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::with_error_correction_level(uri.as_bytes(), qrcode::EcLevel::M)
        .map_err(|e| ApiError::internal(anyhow::anyhow!("cannot build the QR code: {e}")))?;
    Ok(Zeroizing::new(
        code.render::<svg::Color<'_>>()
            .min_dimensions(200, 200)
            .quiet_zone(true)
            .build(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(satisfied: bool, verified_at: Option<&str>) -> SessionRow {
        SessionRow {
            id_hash: vec![0; 32],
            user_id: "u".into(),
            created_at: String::new(),
            last_seen_at: String::new(),
            absolute_expiry: String::new(),
            ip: None,
            user_agent: None,
            mfa_satisfied: satisfied,
            mfa_enrollment_required: false,
            mfa_verified_at: verified_at.map(str::to_owned),
            reauthenticated_at: None,
        }
    }

    #[test]
    fn the_gate_follows_enrollment_session_and_roles() {
        let at = Some("2026-01-01T00:00:00.000Z");
        // Enrolled: a session waits for its code until it presents one.
        assert_eq!(
            decide(true, &session(false, None), false),
            MfaState::VerificationRequired
        );
        assert_eq!(
            decide(true, &session(false, None), true),
            MfaState::VerificationRequired
        );
        assert_eq!(decide(true, &session(true, at), true), MfaState::Satisfied);
        // Not enrolled: free unless a role requires MFA, which an identity provider's
        // assertion satisfies.
        assert_eq!(
            decide(false, &session(true, None), false),
            MfaState::Satisfied
        );
        assert_eq!(
            decide(false, &session(true, None), true),
            MfaState::EnrollmentRequired
        );
        assert_eq!(decide(false, &session(true, at), true), MfaState::Satisfied);
    }

    #[test]
    fn identity_provider_policy_needs_trust_and_matching_claims() {
        let amr = vec!["pwd".to_owned(), "mfa".to_owned()];
        let wanted = vec!["mfa".to_owned(), "otp".to_owned()];
        let untrusted = IdpMfaPolicy {
            satisfies_mfa: false,
            ..IdpMfaPolicy::default()
        };
        assert!(!untrusted.accepts(&amr, None));
        let trusted = IdpMfaPolicy {
            satisfies_mfa: true,
            ..IdpMfaPolicy::default()
        };
        assert!(!trusted.accepts(&[], None));
        assert!(!trusted.accepts(&amr, Some("gold")));
        let by_methods = IdpMfaPolicy {
            satisfies_mfa: true,
            required_amr: &wanted,
            required_acr: None,
        };
        assert!(by_methods.accepts(&amr, None));
        assert!(!by_methods.accepts(&["pwd".to_owned()], None));
        let by_class = IdpMfaPolicy {
            satisfies_mfa: true,
            required_amr: &[],
            required_acr: Some("gold"),
        };
        assert!(by_class.accepts(&[], Some("gold")));
        assert!(!by_class.accepts(&amr, Some("silver")));
        assert!(!by_class.accepts(&amr, None));
    }

    /// RFC 6238 appendix B, SHA-1, truncated to six digits.
    #[test]
    fn totp_matches_the_rfc_vectors_and_accepts_one_step_of_skew() {
        let secret = Secret::new(b"12345678901234567890".to_vec().into_boxed_slice());
        let totp = totp(secret, "rfc").unwrap();
        for (time, code) in [
            (59_u64, "287082"),
            (1_111_111_109, "081804"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
        ] {
            assert_eq!(totp.generate(time).to_string(), code, "{time}");
            assert_eq!(
                matching_step(&totp, code, time),
                i64::try_from(time / 30).ok()
            );
        }
        // One step either way is accepted and reports the step the code belongs to.
        assert_eq!(
            matching_step(&totp, "081804", 1_111_111_109 + 30),
            Some(37_037_036)
        );
        assert_eq!(
            matching_step(&totp, "081804", 1_111_111_109 - 30),
            Some(37_037_036)
        );
        assert_eq!(matching_step(&totp, "081804", 1_111_111_109 + 90), None);
        assert_eq!(matching_step(&totp, "08180", 1_111_111_109), None);
        assert_eq!(matching_step(&totp, "+81804", 1_111_111_109), None);
        assert_eq!(
            matching_step(&totp, "081 804", 1_111_111_109),
            Some(37_037_036)
        );
    }

    #[test]
    fn recovery_codes_are_random_normalized_and_hashed() {
        let (code, hash) = new_recovery_code().unwrap();
        assert_eq!(code.len(), RECOVERY_CHARS + 1);
        assert_eq!(code.as_bytes()[RECOVERY_CHARS / 2], b'-');
        let upper = code.to_ascii_uppercase().replace('-', " ");
        assert_eq!(
            recovery_hash(&normalize_recovery_code(&upper).unwrap()),
            hash
        );
        let (other, other_hash) = new_recovery_code().unwrap();
        assert_ne!(code, other);
        assert_ne!(hash, other_hash);
        assert_eq!(
            normalize_recovery_code("O1L2I-abcde").unwrap().as_str(),
            "01121abcde"
        );
        for bad in ["short", "0123456789a", "01234-5678u", &"0".repeat(80)] {
            assert!(normalize_recovery_code(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_enrollment_uri_and_qr_code_are_built_locally() {
        let totp = totp(Secret::new_stack([7; 20]), "alice").unwrap();
        let uri = totp.to_url().unwrap();
        assert!(uri.starts_with("otpauth://totp/Gameweaver:alice?"), "{uri}");
        assert!(uri.contains("issuer=Gameweaver"));
        assert!(
            !uri.contains("algorithm="),
            "SHA-1 is the default and not spelled out"
        );
        let svg = qr_svg(&uri).unwrap();
        assert!(svg.starts_with("<?xml") && svg.contains("<svg"));
        assert!(
            !svg.contains("href") && !svg.contains("<image") && !svg.contains("<script"),
            "no external references or scripts"
        );
    }
}
