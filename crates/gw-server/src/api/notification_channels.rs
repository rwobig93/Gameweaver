//! Outbound notification channels under `/api/v1/admin/notification-channels`, personal
//! channels under `/api/v1/me/notification-channels` and the caller's email subscriptions under
//! `/api/v1/me/notification-preferences`.
//!
//! Channels make the server call out to a URL the caller names, so they go through the
//! SSRF-guarded client and are audited; the URL and signing secret are sealed and never
//! returned. Instance-wide channels need `settings.manage`. Personal channels need no verb: an
//! account manages only the channels it owns (any other id is a 404), creating one needs the
//! account to own a server or a host, and the channel receives events about its owner's
//! entities only. An administrator lists every channel and may disable or delete a personal
//! one but cannot change or test it. Subscriptions act on the caller's own account only.

use std::sync::LazyLock;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use gw_db::repo::users::{SqlUserRepo, UserRepo};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

use super::auth::JsonBody;
use super::openapi::{BadRequest, Conflict, Forbidden, NotFound, RateLimited, Unauthorized};
use crate::app::AppState;
use crate::audit::{AuditEvent, AuditOutcome};
use crate::client_ip::ClientIp;
use crate::email::limiter::RateWindow;
use crate::error::ApiError;
use crate::notifications::channels::{
    NewNotificationChannel, NotificationChannelPatch, NotificationChannelView,
};
use crate::notifications::event::EventKind;
use crate::notifications::preferences;
use crate::rbac::catalog::Verb;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authorized, Authz, Policy, Routes, verb};

/// Test messages one administrator may send per window.
const TEST_LIMIT: usize = 10;
const TEST_WINDOW: Duration = Duration::from_mins(10);

static TEST_LIMITER: LazyLock<RateWindow> =
    LazyLock::new(|| RateWindow::new(TEST_LIMIT, TEST_WINDOW));

/// The operations of this module, merged into the API document by `openapi::document`.
#[derive(OpenApi)]
#[openapi(paths(
    list_channels,
    create_channel,
    update_channel,
    delete_channel,
    test_channel,
    list_own_channels,
    create_own_channel,
    update_own_channel,
    delete_own_channel,
    test_own_channel,
    get_preferences,
    put_preferences
))]
pub(super) struct Doc;

/// Routes of the notification channels and subscriptions.
pub fn routes() -> Routes {
    Routes::new()
        .get(
            "/v1/admin/notification-channels",
            list_channels,
            Policy::Global(Verb::SettingsManage),
        )
        .post(
            "/v1/admin/notification-channels",
            create_channel,
            Policy::Global(Verb::SettingsManage),
        )
        .patch(
            "/v1/admin/notification-channels/{id}",
            update_channel,
            Policy::Global(Verb::SettingsManage),
        )
        .delete(
            "/v1/admin/notification-channels/{id}",
            delete_channel,
            Policy::Global(Verb::SettingsManage),
        )
        .post(
            "/v1/admin/notification-channels/{id}/test",
            test_channel,
            Policy::Global(Verb::SettingsManage),
        )
        .get(
            "/v1/me/notification-channels",
            list_own_channels,
            Policy::Authenticated,
        )
        .post(
            "/v1/me/notification-channels",
            create_own_channel,
            Policy::Authenticated,
        )
        .patch(
            "/v1/me/notification-channels/{id}",
            update_own_channel,
            Policy::Authenticated,
        )
        .delete(
            "/v1/me/notification-channels/{id}",
            delete_own_channel,
            Policy::Authenticated,
        )
        .post(
            "/v1/me/notification-channels/{id}/test",
            test_own_channel,
            Policy::Authenticated,
        )
        .get(
            "/v1/me/notification-preferences",
            get_preferences,
            Policy::Authenticated,
        )
        .put(
            "/v1/me/notification-preferences",
            put_preferences,
            Policy::Authenticated,
        )
}

fn audit(
    state: &AppState,
    authz: &Authz,
    ip: ClientIp,
    action: &'static str,
    id: &str,
    summary: String,
    outcome: AuditOutcome,
) {
    state.auth.audit(
        AuditEvent::new(action, audit_actor(authz))
            .target("notification_channel", id)
            .ip(ip.addr)
            .outcome(outcome)
            .summary(summary),
    );
}

/// The channels with their delivery status.
#[utoipa::path(
    get,
    path = "/api/v1/admin/notification-channels",
    operation_id = "notification_channels_list",
    tag = "notifications",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The channels", body = Vec<NotificationChannelView>), Unauthorized, Forbidden),
)]
async fn list_channels(
    State(state): State<AppState>,
    Authorized(_, _): Authorized<verb::SettingsManage>,
) -> Result<Json<Vec<NotificationChannelView>>, ApiError> {
    Ok(Json(state.channels()?.list().await?))
}

/// Create a channel. A webhook needs a signing secret of 16 to 256 characters; the URL must
/// pass the outbound policy.
#[utoipa::path(
    post,
    path = "/api/v1/admin/notification-channels",
    operation_id = "notification_channels_create",
    tag = "notifications",
    security(("session_cookie" = [])),
    request_body = NewNotificationChannel,
    responses((status = 201, description = "The channel", body = NotificationChannelView), BadRequest, Unauthorized, Forbidden, Conflict),
)]
async fn create_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    JsonBody(new): JsonBody<NewNotificationChannel>,
) -> Result<(StatusCode, Json<NotificationChannelView>), ApiError> {
    let kind = new.kind;
    let created = state
        .channels()?
        .create(new, authz.account_id(), None)
        .await?;
    audit(
        &state,
        &authz,
        ip,
        "notification_channel.create",
        &created.id,
        format!(
            "created {kind:?} channel {}",
            crate::audit::summary::label(&created.name)
        ),
        AuditOutcome::Success,
    );
    Ok((StatusCode::CREATED, Json(created)))
}

/// Change a channel; absent fields stay.
#[utoipa::path(
    patch,
    path = "/api/v1/admin/notification-channels/{id}",
    operation_id = "notification_channels_update",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Channel id")),
    request_body = NotificationChannelPatch,
    responses((status = 200, description = "The channel", body = NotificationChannelView), BadRequest, Unauthorized, Forbidden, NotFound, Conflict),
)]
async fn update_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<NotificationChannelPatch>,
) -> Result<Json<NotificationChannelView>, ApiError> {
    let changed = changed_fields(&patch);
    let channels = state.channels()?;
    if channels.row(&id).await?.owner_id.is_some()
        && (changed != "enabled" || patch.enabled != Some(false))
    {
        return Err(ApiError::Forbidden(
            "an administrator can only disable a personal channel".into(),
        ));
    }
    let updated = channels.update(&id, patch).await?;
    audit(
        &state,
        &authz,
        ip,
        "notification_channel.update",
        &updated.id,
        format!(
            "changed {changed} of channel {}",
            crate::audit::summary::label(&updated.name)
        ),
        AuditOutcome::Success,
    );
    Ok(Json(updated))
}

/// Delete a channel with its queued deliveries.
#[utoipa::path(
    delete,
    path = "/api/v1/admin/notification-channels/{id}",
    operation_id = "notification_channels_delete",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Channel id")),
    responses((status = 204, description = "The channel was deleted"), Unauthorized, Forbidden, NotFound),
)]
async fn delete_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let channels = state.channels()?;
    let name = crate::audit::summary::label(&channels.row(&id).await?.name);
    channels.delete(&id).await?;
    audit(
        &state,
        &authz,
        ip,
        "notification_channel.delete",
        &id,
        format!("deleted channel {name}"),
        AuditOutcome::Success,
    );
    Ok(StatusCode::NO_CONTENT)
}

/// The outcome of a test message.
#[derive(Debug, Serialize, ToSchema)]
struct ChannelTestResult {
    /// The destination accepted the message.
    ok: bool,
    /// What happened, in words for people; never the URL.
    message: String,
}

/// Send a fixed test message to the channel now and record the outcome on it.
#[utoipa::path(
    post,
    path = "/api/v1/admin/notification-channels/{id}/test",
    operation_id = "notification_channels_test",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Channel id")),
    responses((status = 200, description = "Whether the destination accepted the message", body = ChannelTestResult), Unauthorized, Forbidden, NotFound, RateLimited),
)]
async fn test_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    Authorized(authz, _): Authorized<verb::SettingsManage>,
    Path(id): Path<String>,
) -> Result<Json<ChannelTestResult>, ApiError> {
    if state.channels()?.row(&id).await?.owner_id.is_some() {
        return Err(ApiError::Forbidden(
            "only the owner can test a personal channel".into(),
        ));
    }
    run_test(&state, &authz, ip, &id).await
}

async fn run_test(
    state: &AppState,
    authz: &Authz,
    ip: ClientIp,
    id: &str,
) -> Result<Json<ChannelTestResult>, ApiError> {
    TEST_LIMITER
        .hit(authz.account_id().unwrap_or("-"))
        .map_err(|wait| ApiError::RateLimited {
            retry_after_secs: Some(wait.as_secs().max(1)),
        })?;
    let name = crate::audit::summary::label(&state.channels()?.row(id).await?.name);
    let result = state.deliveries()?.send_test(id).await;
    let (ok, message) = match &result {
        Ok(()) => (true, "the destination accepted the test message".to_owned()),
        Err(error) => (false, error.to_string()),
    };
    audit(
        state,
        authz,
        ip,
        "notification_channel.test",
        id,
        format!("tested channel {name}: {message}"),
        if ok {
            AuditOutcome::Success
        } else {
            AuditOutcome::Error
        },
    );
    Ok(Json(ChannelTestResult { ok, message }))
}

fn changed_fields(patch: &NotificationChannelPatch) -> String {
    [
        ("name", patch.name.is_some()),
        ("url", patch.url.is_some()),
        ("secret", patch.secret.is_some()),
        ("events", patch.events.is_some()),
        ("enabled", patch.enabled.is_some()),
    ]
    .into_iter()
    .filter_map(|(field, set)| set.then_some(field))
    .collect::<Vec<_>>()
    .join(", ")
}

/// The caller's own channels with their delivery status.
#[utoipa::path(
    get,
    path = "/api/v1/me/notification-channels",
    operation_id = "me_notification_channels_list",
    tag = "notifications",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The caller's channels", body = Vec<NotificationChannelView>), Unauthorized),
)]
async fn list_own_channels(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<Json<Vec<NotificationChannelView>>, ApiError> {
    Ok(Json(state.channels()?.list_owned(caller(&authz)?).await?))
}

/// Create a personal channel that receives events about the servers and hosts the caller
/// owns. The caller needs to own a server or a host and may keep 10 channels.
#[utoipa::path(
    post,
    path = "/api/v1/me/notification-channels",
    operation_id = "me_notification_channels_create",
    tag = "notifications",
    security(("session_cookie" = [])),
    request_body = NewNotificationChannel,
    responses((status = 201, description = "The channel", body = NotificationChannelView), BadRequest, Unauthorized, Forbidden, Conflict),
)]
async fn create_own_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    JsonBody(new): JsonBody<NewNotificationChannel>,
) -> Result<(StatusCode, Json<NotificationChannelView>), ApiError> {
    let owner = caller(&authz)?;
    let kind = new.kind;
    let created = state
        .channels()?
        .create(new, Some(owner), Some(owner))
        .await?;
    audit(
        &state,
        &authz,
        ip,
        "notification_channel.create",
        &created.id,
        format!(
            "created personal {kind:?} channel {}",
            crate::audit::summary::label(&created.name)
        ),
        AuditOutcome::Success,
    );
    Ok((StatusCode::CREATED, Json(created)))
}

/// Change one of the caller's channels; another account's channel is a 404.
#[utoipa::path(
    patch,
    path = "/api/v1/me/notification-channels/{id}",
    operation_id = "me_notification_channels_update",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Channel id")),
    request_body = NotificationChannelPatch,
    responses((status = 200, description = "The channel", body = NotificationChannelView), BadRequest, Unauthorized, NotFound, Conflict),
)]
async fn update_own_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<NotificationChannelPatch>,
) -> Result<Json<NotificationChannelView>, ApiError> {
    let channels = state.channels()?;
    channels.row_owned(&id, caller(&authz)?).await?;
    let changed = changed_fields(&patch);
    let updated = channels.update(&id, patch).await?;
    audit(
        &state,
        &authz,
        ip,
        "notification_channel.update",
        &updated.id,
        format!(
            "changed {changed} of personal channel {}",
            crate::audit::summary::label(&updated.name)
        ),
        AuditOutcome::Success,
    );
    Ok(Json(updated))
}

/// Delete one of the caller's channels; another account's channel is a 404.
#[utoipa::path(
    delete,
    path = "/api/v1/me/notification-channels/{id}",
    operation_id = "me_notification_channels_delete",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Channel id")),
    responses((status = 204, description = "The channel was deleted"), Unauthorized, NotFound),
)]
async fn delete_own_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let channels = state.channels()?;
    let name = crate::audit::summary::label(&channels.row_owned(&id, caller(&authz)?).await?.name);
    channels.delete(&id).await?;
    audit(
        &state,
        &authz,
        ip,
        "notification_channel.delete",
        &id,
        format!("deleted personal channel {name}"),
        AuditOutcome::Success,
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Send a fixed test message to one of the caller's channels now.
#[utoipa::path(
    post,
    path = "/api/v1/me/notification-channels/{id}/test",
    operation_id = "me_notification_channels_test",
    tag = "notifications",
    security(("session_cookie" = [])),
    params(("id" = String, Path, description = "Channel id")),
    responses((status = 200, description = "Whether the destination accepted the message", body = ChannelTestResult), Unauthorized, NotFound, RateLimited),
)]
async fn test_own_channel(
    State(state): State<AppState>,
    ip: ClientIp,
    authz: Authz,
    Path(id): Path<String>,
) -> Result<Json<ChannelTestResult>, ApiError> {
    state.channels()?.row_owned(&id, caller(&authz)?).await?;
    run_test(&state, &authz, ip, &id).await
}

/// One event type and whether the caller also wants it by email.
#[derive(Debug, Serialize, ToSchema)]
struct NotificationEventPreference {
    id: String,
    label: String,
    /// Also send this event by email.
    email: bool,
}

/// The caller's notification preferences.
#[derive(Debug, Serialize, ToSchema)]
struct NotificationPreferencesView {
    /// Every event type; in-app delivery is always on.
    events: Vec<NotificationEventPreference>,
    /// The account has a verified email address.
    address_verified: bool,
    /// The server can send email: the SMTP settings are verified.
    email_ready: bool,
}

/// Body of `PUT /api/v1/me/notification-preferences`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NotificationPreferencesBody {
    /// Event type ids to also send by email; the list replaces the stored one.
    email: Vec<String>,
}

fn caller(authz: &Authz) -> Result<&str, ApiError> {
    authz
        .account_id()
        .ok_or_else(|| ApiError::Forbidden("forbidden".into()))
}

async fn preferences_view(
    state: &AppState,
    user_id: &str,
) -> Result<NotificationPreferencesView, ApiError> {
    let db = state.db()?;
    let chosen = preferences::email_events(db, user_id)
        .await
        .map_err(ApiError::from)?;
    let user = SqlUserRepo::new(db.clone())
        .get(user_id)
        .await
        .map_err(ApiError::internal)?;
    let email_ready = match &state.email {
        Some(email) => email.is_ready().await,
        None => false,
    };
    Ok(NotificationPreferencesView {
        events: EventKind::ALL
            .into_iter()
            .map(|kind| NotificationEventPreference {
                id: kind.id().to_owned(),
                label: kind.label().to_owned(),
                email: chosen.contains(&kind),
            })
            .collect(),
        address_verified: user.email.is_some() && user.email_verified_at.is_some(),
        email_ready,
    })
}

/// The caller's notification preferences.
#[utoipa::path(
    get,
    path = "/api/v1/me/notification-preferences",
    operation_id = "me_notification_preferences_get",
    tag = "notifications",
    security(("session_cookie" = [])),
    responses((status = 200, description = "The preferences", body = NotificationPreferencesView), Unauthorized),
)]
async fn get_preferences(
    State(state): State<AppState>,
    authz: Authz,
) -> Result<Json<NotificationPreferencesView>, ApiError> {
    Ok(Json(preferences_view(&state, caller(&authz)?).await?))
}

/// Replace the event types the caller also wants by email.
#[utoipa::path(
    put,
    path = "/api/v1/me/notification-preferences",
    operation_id = "me_notification_preferences_put",
    tag = "notifications",
    security(("session_cookie" = [])),
    request_body = NotificationPreferencesBody,
    responses((status = 200, description = "The preferences after the change", body = NotificationPreferencesView), BadRequest, Unauthorized),
)]
async fn put_preferences(
    State(state): State<AppState>,
    authz: Authz,
    JsonBody(body): JsonBody<NotificationPreferencesBody>,
) -> Result<Json<NotificationPreferencesView>, ApiError> {
    let user_id = caller(&authz)?;
    preferences::set_email_events(state.db()?, user_id, &body.email).await?;
    Ok(Json(preferences_view(&state, user_id).await?))
}
