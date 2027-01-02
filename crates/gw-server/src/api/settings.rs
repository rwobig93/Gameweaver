//! Runtime settings under `/api/v1/settings`, for holders of `settings.manage`.
//!
//! Writing a setting can need more than `settings.manage`: a setting may require a further
//! permission or the Admin role. The listing marks every setting the caller cannot change
//! as read-only, as it does settings that an environment variable forces.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::users::{SqlUserRepo, UserKind, UserRepo};
use gw_protocol::browser::NotificationLevel;
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{Forbidden, Unauthorized};
use crate::app::AppState;
use crate::audit::diff::{REDACTED, secret_changed};
use crate::audit::{AuditEvent, AuditOutcome, current_request_id, with_request_id};
use crate::auth::stepup::{self, OperationGroup};
use crate::catalog::add::{AUTO_ADD_SETTING, is_automatic};
use crate::catalog::details::{self, Details};
use crate::catalog::repo_sync::JOB_NAME as SYNC_JOB;
use crate::client_ip::ClientIp;
use crate::error::ApiError;
use crate::notifications::NewNotification;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};
use crate::settings::{
    MAX_CHANGES, Prepared, Rejection, SettingDef, SettingView, Settings, SettingsError,
};

/// Longest notification body that fits the notification limits with room to spare.
const NOTE_KEYS_CHARS: usize = 1500;

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(list, update))]
pub(super) struct Doc;

/// Routes for listing and changing runtime settings.
pub fn routes() -> Routes {
    Routes::new()
        .get("/v1/settings", list, Policy::Global(Verb::SettingsManage))
        .patch("/v1/settings", update, Policy::Global(Verb::SettingsManage))
}

impl From<SettingsError> for ApiError {
    fn from(error: SettingsError) -> Self {
        Self::internal(error)
    }
}

/// A setting as shown to one caller.
#[derive(Debug, Serialize, ToSchema)]
struct Entry {
    #[serde(flatten)]
    view: SettingView,
    /// The caller cannot change the setting.
    read_only: bool,
    /// Why not, when it is read-only.
    read_only_reason: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
struct Group {
    /// The part of the keys before the first dot.
    name: &'static str,
    settings: Vec<Entry>,
}

/// Settings grouped by the part of the key before the first dot.
#[derive(Debug, Serialize, ToSchema)]
struct Listing {
    groups: Vec<Group>,
}

/// Why `authz` may not write `def`, apart from an environment variable forcing it.
fn write_block(authz: &Authz, def: &SettingDef) -> Option<String> {
    if def.admin_only && !authz.is_admin() {
        return Some("only an Admin can change this setting".to_owned());
    }
    if let Some(verb) = def.required_verb
        && authz.authorize(verb, None).is_err()
    {
        return Some(format!(
            "changing this setting needs the `{verb}` permission"
        ));
    }
    None
}

fn listing(settings: &Settings, authz: &Authz) -> Listing {
    let mut groups: BTreeMap<&'static str, Vec<Entry>> = BTreeMap::new();
    for view in settings.views() {
        let blocked = settings
            .def(view.key)
            .and_then(|def| write_block(authz, def));
        let forced = view
            .forced_by
            .as_ref()
            .map(|name| format!("set by the environment variable {name}"));
        let reason = forced.or(blocked);
        groups.entry(view.group).or_default().push(Entry {
            read_only: reason.is_some(),
            read_only_reason: reason,
            view,
        });
    }
    Listing {
        groups: groups
            .into_iter()
            .map(|(name, settings)| Group { name, settings })
            .collect(),
    }
}

/// Every runtime setting with its current value, grouped by prefix. Sensitive values are
/// masked; settings the caller cannot change are marked read-only.
#[utoipa::path(
    get,
    path = "/api/v1/settings",
    operation_id = "settings_list",
    tag = "settings",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The settings", body = Listing), Unauthorized, Forbidden),
)]
async fn list(
    State(state): State<AppState>,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
) -> Result<Json<Listing>, ApiError> {
    Ok(Json(listing(state.settings()?, &authz)))
}

/// The error body of a refused change: the usual fields plus the reason per key.
#[derive(Debug, Serialize, ToSchema)]
#[allow(dead_code)]
struct Refusal {
    /// `validation`, `forbidden` or `setting_forced`.
    code: String,
    /// Human-readable text.
    message: String,
    /// Id of the request.
    request_id: String,
    /// Why each refused key was refused.
    errors: BTreeMap<String, String>,
}

/// A refusal that names the reason per key, besides the usual `code` and `message`.
fn refuse(status: StatusCode, code: &str, errors: &BTreeMap<String, String>) -> Response {
    let message = match errors.iter().next() {
        Some((key, reason)) if errors.len() == 1 => format!("{key} {reason}"),
        Some((key, reason)) => format!("{key} {reason} (and {} more)", errors.len() - 1),
        None => "invalid request".to_owned(),
    };
    let mut body = json!({ "code": code, "message": message, "errors": errors });
    if let Some(id) = crate::audit::current_request_id() {
        body["request_id"] = Value::String(id);
    }
    (status, Json(body)).into_response()
}

/// Change settings atomically: the body maps setting keys to new values, and `null` restores
/// a default. Either every change is applied or none.
#[utoipa::path(
    patch,
    path = "/api/v1/settings",
    operation_id = "settings_update",
    tag = "settings",
    security(("session_cookie" = [])),
    request_body(content = Object, description = "Setting keys and their new values", content_type = "application/json"),
    responses(
        (status = 200, description = "The settings after the change", body = Listing),
        (status = 400, description = "A key is unknown or a value is invalid (`validation`)", body = Refusal),
        (status = 403, description = "The caller may not change a key (`forbidden`, with `errors`), or must confirm a fresh second factor first (`mfa_stepup_required`)", body = Refusal),
        (status = 409, description = "A key is forced by an environment variable (`setting_forced`), or registration cannot be turned on before SMTP is verified (`smtp_not_ready`)", body = Refusal),
        Unauthorized,
    ),
)]
async fn update(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    JsonBody(changes): JsonBody<BTreeMap<String, Value>>,
) -> Result<Response, ApiError> {
    let settings = state.settings()?;
    if changes.is_empty() {
        return Err(ApiError::Validation("no settings were given".into()));
    }
    if changes.len() > MAX_CHANGES {
        return Err(ApiError::Validation(format!(
            "at most {MAX_CHANGES} settings can change at once"
        )));
    }
    let unknown: BTreeMap<String, String> = changes
        .keys()
        .filter(|key| settings.def(key).is_none())
        .map(|key| (key.clone(), "is not a runtime setting".to_owned()))
        .collect();
    if !unknown.is_empty() {
        return Ok(refuse(StatusCode::BAD_REQUEST, "validation", &unknown));
    }

    let denied: BTreeMap<String, String> = changes
        .keys()
        .filter_map(|key| {
            let reason = write_block(&authz, settings.def(key)?)?;
            Some((key.clone(), reason))
        })
        .collect();
    if !denied.is_empty() {
        for (key, reason) in &denied {
            state.auth.audit(
                AuditEvent::new("setting.update", audit_actor(&authz))
                    .target("setting", key.clone())
                    .ip(ip.addr)
                    .outcome(AuditOutcome::Denied)
                    .summary(format!("refused to change setting {key}: {reason}")),
            );
        }
        return Ok(refuse(StatusCode::FORBIDDEN, "forbidden", &denied));
    }
    if changes
        .keys()
        .any(|key| key.starts_with(stepup::SETTING_PREFIX))
    {
        stepup::require_fresh_mfa_always(&state, &authz).await?;
    }
    if changes.keys().any(|key| key.starts_with("security.")) {
        stepup::require_fresh_mfa(&state, &authz, OperationGroup::UsersRoles).await?;
    }
    if changes.keys().any(|key| key.starts_with("updates.")) {
        stepup::require_fresh_mfa(&state, &authz, OperationGroup::Updates).await?;
    }
    if changes
        .keys()
        .any(|key| key.starts_with(crate::email::settings::PREFIX))
    {
        stepup::require_fresh_mfa(&state, &authz, OperationGroup::Secrets).await?;
    }
    if changes.get(crate::auth::oidc::SSO_ONLY) == Some(&Value::Bool(true)) {
        crate::auth::oidc::providers::require_admin_verified_provider(&state).await?;
    }

    if changes.get(crate::auth::registration::REGISTRATION_ENABLED) == Some(&Value::Bool(true)) {
        crate::auth::email_tokens::require_ready(&state).await?;
    }

    let prepared = match settings.prepare(&changes) {
        Ok(prepared) => prepared,
        Err(Rejection::Invalid(errors)) => {
            return Ok(refuse(StatusCode::BAD_REQUEST, "validation", &errors));
        }
        Err(Rejection::Forced(errors)) => {
            return Ok(refuse(StatusCode::CONFLICT, "setting_forced", &errors));
        }
    };
    // Its own task: a request that is given up or times out after the commit must not take the
    // audit entries and the notice with it.
    let storing = store(state.clone(), authz.clone(), ip, prepared);
    let request = current_request_id().unwrap_or_default();
    tokio::spawn(with_request_id(request, storing))
        .await
        .map_err(ApiError::internal)??;
    Ok(Json(listing(settings, &authz)).into_response())
}

/// Store `prepared`, write the audit entries, notify the Admins and let the changes take effect.
async fn store(
    state: AppState,
    authz: Authz,
    ip: ClientIp,
    prepared: Vec<Prepared>,
) -> Result<(), ApiError> {
    let settings = state.settings()?;
    let applied = settings.apply(prepared, authz.account_id()).await?;
    let actor = audit_actor(&authz);
    let mut security = Vec::new();
    for change in applied.iter().filter(|a| a.changed) {
        let changes = if change.sensitive {
            secret_changed("value_sealed")
        } else {
            json!({ "value": { "before": change.before, "after": change.after } })
        };
        let summary = if change.sensitive {
            format!("changed setting {} to {REDACTED}", change.key)
        } else {
            format!("changed setting {}", change.key)
        };
        state.auth.audit(
            AuditEvent::new("setting.update", actor.clone())
                .target("setting", change.key)
                .ip(ip.addr)
                .summary(summary)
                .changes(changes),
        );
        if change.security_relevant {
            security.push(change.key);
        }
    }
    let touched = |key: &str| applied.iter().any(|a| a.changed && a.key == key);
    // The games are there now and not only after the daily sync.
    if touched(AUTO_ADD_SETTING)
        && is_automatic(Some(settings))
        && let Some(jobs) = &state.jobs
    {
        jobs.request(SYNC_JOB, authz.account_id());
    }
    if touched(details::SOURCE_SETTING) {
        settle_games(&state, settings);
    }
    if !security.is_empty() {
        notify_admins(&state, &actor.display(), &security).await;
    }
    Ok(())
}

/// Let the games show the texts of the source that wins now. Both are stored, so this takes
/// moments, but too long for a request with many games. It does not wait for a run of the images
/// job either, which does the same when it starts and has to make up for a failure.
fn settle_games(state: &AppState, settings: &Settings) {
    let Ok(db) = state.db() else { return };
    let games = Details::new(db, Some(settings));
    let (images, shutdown) = (Arc::clone(&state.game_images), state.shutdown.clone());
    tokio::spawn(async move {
        match games.settle_all(|| shutdown.is_cancelled()).await {
            Ok(settled) => {
                let Some((_, error)) = settled.failed.first() else {
                    return;
                };
                let games = settled.failed.len();
                tracing::warn!(games, %error, "some games still show the texts of the former source");
            }
            Err(error) => {
                tracing::warn!(%error, "the games still show the texts of the former source");
            }
        }
        images.request_run();
    });
}

/// Tell every enabled Admin that security settings changed. Failures are logged; the
/// change itself has been made and audited.
pub(crate) async fn notify_admins(state: &AppState, actor: &str, keys: &[&str]) {
    let (Ok(db), Ok(notifier)) = (state.db(), state.notifier()) else {
        return;
    };
    let admins = match SqlRoleRepo::new(db.clone()).holders(ADMIN_ROLE_ID).await {
        Ok(admins) => admins,
        Err(error) => {
            tracing::warn!(%error, "cannot list the Admins to notify");
            return;
        }
    };
    let mut keys_text = keys.join(", ");
    if keys_text.chars().count() > NOTE_KEYS_CHARS {
        keys_text = keys_text.chars().take(NOTE_KEYS_CHARS).collect();
    }
    let users = SqlUserRepo::new(db.clone());
    for id in admins {
        match users.get(&id).await {
            Ok(user) if !user.disabled && user.kind == UserKind::User => {
                let note = NewNotification::new(
                    user.id,
                    NotificationLevel::Warning,
                    "Security settings changed",
                )
                .body(format!("{actor} changed: {keys_text}"));
                if let Err(error) = notifier.notify(note).await {
                    tracing::warn!(%error, "cannot notify an Admin of a settings change");
                }
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "cannot load an Admin to notify"),
        }
    }
}
