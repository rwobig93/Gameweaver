//! SMTP administration under `/api/v1/admin/smtp`: the derived status, the connection check,
//! the test message and the outbound queue.
//!
//! The check and the test make the server open a connection to a host an administrator
//! names, so they are limited to Admins, rate limited per account and audited, and a failed
//! connection never says why (see [`crate::email::transport`]). Changing the SMTP settings
//! themselves goes through `PATCH /api/v1/settings`.

use axum::Json;
use axum::extract::{Query, State};
use gw_db::repo::email_outbox::EmailOutboxRow;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Forbidden, RateLimited, Unauthorized};
use crate::app::AppState;
use crate::audit::{AuditEvent, AuditOutcome};
use crate::client_ip::ClientIp;
use crate::email::settings::{
    CA_CERTIFICATE, FROM_ADDRESS, FROM_NAME, HOST, PASSWORD, PORT, TIMEOUT_SECS, TLS_MODE,
    TRUST_ALL_CERTIFICATES, TlsMode, USERNAME,
};
use crate::email::templates::{self, Template};
use crate::email::transport::{Mail, Overrides, StageResult};
use crate::email::{EmailError, Proof, SmtpStatus};
use crate::error::ApiError;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(status, validate, test_send, outbox))]
pub(super) struct Doc;

/// Routes of the SMTP administration.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/admin/smtp/status",
            status,
            Policy::Global(Verb::SettingsManage),
        )
        .post(
            "/v1/admin/smtp/validate",
            validate,
            Policy::Global(Verb::SettingsManage),
        )
        .post(
            "/v1/admin/smtp/test",
            test_send,
            Policy::Global(Verb::SettingsManage),
        )
        .get(
            "/v1/admin/smtp/outbox",
            outbox,
            Policy::Global(Verb::SettingsManage),
        )
}

impl From<EmailError> for ApiError {
    fn from(error: EmailError) -> Self {
        match error {
            EmailError::InvalidAddress => Self::Validation(error.to_string()),
            EmailError::Template(inner) => Self::Validation(inner.to_string()),
            other => Self::internal(other),
        }
    }
}

/// The checks open connections on request, so only Admins may run them.
fn require_admin(authz: &Authz) -> Result<(), ApiError> {
    if authz.is_admin() {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "only an Admin can use the SMTP tools".into(),
        ))
    }
}

fn rate_limited(wait: std::time::Duration) -> ApiError {
    ApiError::RateLimited {
        retry_after_secs: Some(wait.as_secs().max(1)),
    }
}

fn account_key(authz: &Authz) -> String {
    authz.account_id().unwrap_or("-").to_owned()
}

/// Queue entries per status.
#[derive(Debug, Serialize, ToSchema)]
struct OutboxTotals {
    queued: u64,
    sent: u64,
    failed: u64,
}

/// How far the SMTP settings are proven, and what the queue holds.
#[derive(Debug, Serialize, ToSchema)]
struct StatusResponse {
    status: SmtpStatus,
    outbox: OutboxTotals,
    /// The saved settings accept any certificate from the server without verifying it.
    certificate_verification_off: bool,
}

/// The derived SMTP status and the size of the outbound queue.
#[utoipa::path(
    get,
    path = "/api/v1/admin/smtp/status",
    operation_id = "smtp_status",
    tag = "email",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The status", body = StatusResponse), Unauthorized, Forbidden),
)]
async fn status(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
) -> Result<Json<StatusResponse>, ApiError> {
    require_admin(&authz)?;
    let email = state.email()?;
    let counts = email.outbox_counts().await?;
    Ok(Json(StatusResponse {
        certificate_verification_off: email.config().is_ok_and(|config| config.verification_off()),
        status: email.status().await?,
        outbox: OutboxTotals {
            queued: counts.queued,
            sent: counts.sent,
            failed: counts.failed,
        },
    }))
}

/// Body of `POST /api/v1/admin/smtp/validate`: unsaved form values that replace the saved
/// ones for this check. Leaving the password out reuses the stored one, which is only done
/// for the saved server and account.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ValidateRequest {
    host: Option<String>,
    port: Option<i64>,
    tls_mode: Option<TlsMode>,
    username: Option<String>,
    #[schema(value_type = Option<String>, format = Password)]
    password: Option<SecretString>,
    from_address: Option<String>,
    from_name: Option<String>,
    timeout_secs: Option<u64>,
    /// PEM certificates to trust for this check.
    ca_certificate: Option<String>,
    /// Accept any certificate for this check.
    trust_all_certificates: Option<bool>,
}

impl ValidateRequest {
    fn overrides(&self) -> Overrides {
        let mut out = Overrides::new();
        let mut put = |key: &'static str, value: Option<Value>| {
            if let Some(value) = value {
                out.insert(key, value);
            }
        };
        put(HOST, self.host.clone().map(Value::from));
        put(PORT, self.port.map(Value::from));
        put(TLS_MODE, self.tls_mode.map(|m| Value::from(m.as_str())));
        put(USERNAME, self.username.clone().map(Value::from));
        put(
            PASSWORD,
            self.password
                .as_ref()
                .map(|p| Value::from(p.expose_secret())),
        );
        put(FROM_ADDRESS, self.from_address.clone().map(Value::from));
        put(FROM_NAME, self.from_name.clone().map(Value::from));
        put(TIMEOUT_SECS, self.timeout_secs.map(Value::from));
        put(CA_CERTIFICATE, self.ca_certificate.clone().map(Value::from));
        put(
            TRUST_ALL_CERTIFICATES,
            self.trust_all_certificates.map(Value::from),
        );
        out
    }
}

/// The outcome of the connection check.
#[derive(Debug, Serialize, ToSchema)]
struct ValidateResponse {
    /// No step failed.
    ok: bool,
    /// The steps that ran, ending with the first that failed.
    stages: Vec<StageResult>,
    /// The checked values accept any certificate from the server without verifying it.
    certificate_verification_off: bool,
    /// The saved settings' status after the check.
    status: SmtpStatus,
}

/// Check the SMTP configuration: the values, name resolution, the connection, encryption
/// and sign-in. Nothing is sent. When the checked values are the saved ones and the check
/// passes, the settings count as validated.
#[utoipa::path(
    post,
    path = "/api/v1/admin/smtp/validate",
    operation_id = "smtp_validate",
    tag = "email",
    security(("session_cookie" = [])),
    request_body = ValidateRequest,
    responses(
        (status = 200, description = "The result per step", body = ValidateResponse),
        BadRequest,
        Unauthorized,
        Forbidden,
        RateLimited,
    ),
)]
async fn validate(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    JsonBody(request): JsonBody<ValidateRequest>,
) -> Result<Json<ValidateResponse>, ApiError> {
    require_admin(&authz)?;
    let email = state.email()?;
    email
        .validate_limit
        .hit(&account_key(&authz))
        .map_err(rate_limited)?;

    let mut verification_off = false;
    let report = match email.config_with(&request.overrides()) {
        Ok(config) => {
            verification_off = config.verification_off();
            let report = config.validate().await;
            let saved = email.config().ok().map(|saved| saved.digest());
            if report.passed() && saved.as_deref() == Some(config.digest().as_str()) {
                email.record(&config, Proof::Validated).await?;
            }
            report
        }
        Err(problems) => crate::email::transport::ValidationReport {
            stages: vec![StageResult {
                stage: crate::email::transport::Stage::Config,
                outcome: crate::email::transport::StageOutcome::Failed,
                message: problems.join("; "),
            }],
        },
    };
    let passed = report.passed();
    let summary = match report
        .stages
        .iter()
        .find(|s| s.outcome == crate::email::transport::StageOutcome::Failed)
    {
        Some(failed) => format!(
            "SMTP check failed at {}",
            format!("{:?}", failed.stage).to_lowercase()
        ),
        None => "SMTP check passed".to_owned(),
    };
    state.auth.audit(
        AuditEvent::new("smtp.validate", audit_actor(&authz))
            .target("smtp", "config")
            .ip(ip.addr)
            .outcome(if passed {
                AuditOutcome::Success
            } else {
                AuditOutcome::Error
            })
            .summary(summary),
    );
    Ok(Json(ValidateResponse {
        ok: passed,
        certificate_verification_off: verification_off,
        stages: report.stages,
        status: email.status().await?,
    }))
}

/// Body of `POST /api/v1/admin/smtp/test`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct TestRequest {
    /// Where to send the test message.
    to: String,
}

/// The outcome of a test message.
#[derive(Debug, Serialize, ToSchema)]
struct TestResponse {
    /// The server accepted the message.
    ok: bool,
    /// What happened, in words for people.
    message: String,
    /// The server's reply line when it accepted the message.
    server_response: Option<String>,
    /// The status after the test.
    status: SmtpStatus,
}

/// Send a fixed test message to `to` with the saved settings and wait for the server's
/// reply. A delivered message marks the settings verified.
#[utoipa::path(
    post,
    path = "/api/v1/admin/smtp/test",
    operation_id = "smtp_test_send",
    tag = "email",
    security(("session_cookie" = [])),
    request_body = TestRequest,
    responses(
        (status = 200, description = "Whether the server accepted the message", body = TestResponse),
        BadRequest,
        Unauthorized,
        Forbidden,
        RateLimited,
    ),
)]
async fn test_send(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    JsonBody(request): JsonBody<TestRequest>,
) -> Result<Json<TestResponse>, ApiError> {
    require_admin(&authz)?;
    let email = state.email()?;
    let to = request
        .to
        .trim()
        .parse::<lettre::Address>()
        .map_err(|_| ApiError::Validation("to must be an email address".into()))?;
    email
        .test_limit
        .hit(&account_key(&authz))
        .map_err(rate_limited)?;

    let actor = audit_actor(&authz);
    let event = AuditEvent::new("smtp.test_send", actor.clone())
        .target("email", to.to_string())
        .ip(ip.addr)
        .summary("asked for a test message");
    let config = match email.config() {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "the SMTP settings cannot be read");
            return Err(ApiError::Validation("the SMTP settings are invalid".into()));
        }
    };
    let outcome = if let Err(message) = config.check() {
        Err(message)
    } else {
        let vars = [("sent_by".to_owned(), actor.display())]
            .into_iter()
            .collect();
        let rendered = templates::render(
            Template::Test,
            state.config.http.public_url.as_deref(),
            &vars,
        )
        .map_err(|e| ApiError::internal(anyhow::anyhow!(e)))?;
        config
            .send(&Mail {
                to,
                subject: rendered.subject,
                text: rendered.text,
                html: rendered.html,
            })
            .await
            .map_err(|failure| failure.message)
    };
    let response = match outcome {
        Ok(line) => {
            email.record(&config, Proof::Verified).await?;
            state.auth.audit(
                event
                    .summary("test message delivered")
                    .outcome(AuditOutcome::Success),
            );
            TestResponse {
                ok: true,
                message: "the server accepted the test message".to_owned(),
                server_response: Some(line),
                status: email.status().await?,
            }
        }
        Err(message) => {
            state.auth.audit(
                event
                    .summary("test message not delivered")
                    .outcome(AuditOutcome::Error),
            );
            TestResponse {
                ok: false,
                message,
                server_response: None,
                status: email.status().await?,
            }
        }
    };
    Ok(Json(response))
}

/// Query of `GET /api/v1/admin/smtp/outbox`.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct OutboxQuery {
    /// Only entries with this status: `queued`, `sent` or `failed`.
    status: Option<String>,
    /// Most entries to return, 1 to 200; 50 by default.
    limit: Option<u32>,
}

/// One entry of the outbound queue. The message body is never part of it.
#[derive(Debug, Serialize, ToSchema)]
struct OutboxEntry {
    id: String,
    to: String,
    template: String,
    status: String,
    attempts: i64,
    next_attempt_at: String,
    last_error: Option<String>,
    created_at: String,
    sent_at: Option<String>,
}

impl From<EmailOutboxRow> for OutboxEntry {
    fn from(row: EmailOutboxRow) -> Self {
        Self {
            id: row.id,
            to: row.to_address,
            template: row.template,
            status: row.status,
            attempts: row.attempts,
            next_attempt_at: row.next_attempt_at,
            last_error: row.last_error,
            created_at: row.created_at,
            sent_at: row.sent_at,
        }
    }
}

/// The newest entries of the outbound queue, so failed messages can be seen.
#[utoipa::path(
    get,
    path = "/api/v1/admin/smtp/outbox",
    operation_id = "smtp_outbox",
    tag = "email",
    security(("session_cookie" = [])),
    params(OutboxQuery),
    responses((status = 200, description = "The queue entries, newest first", body = Vec<OutboxEntry>), BadRequest, Unauthorized, Forbidden),
)]
async fn outbox(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Query(query): Query<OutboxQuery>,
) -> Result<Json<Vec<OutboxEntry>>, ApiError> {
    require_admin(&authz)?;
    if let Some(status) = &query.status
        && !["queued", "sent", "failed"].contains(&status.as_str())
    {
        return Err(ApiError::Validation(
            "status must be queued, sent or failed".into(),
        ));
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let rows = state
        .email()?
        .outbox(query.status.as_deref(), limit)
        .await?;
    Ok(Json(rows.into_iter().map(OutboxEntry::from).collect()))
}
