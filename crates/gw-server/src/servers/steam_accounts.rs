//! Steam accounts for `SteamCMD` logins, the account a server installs with, and how the
//! password reaches the host.
//!
//! - An account belongs to the user who stored it. Only the owner reads (without the
//!   password) or changes it; administrators list and delete. The password is write-only.
//! - A server may install with an account whose owner is the server's owner; anything else is
//!   422 `steam_account_forbidden` when selected and fails the command with that code when it
//!   is dispatched (an ownership change in between), before the password is opened.
//! - Woven asks for the Steam side of a running `server_install` or `server_update` over the
//!   Woven listener (`POST /woven/v1/steam/source`). The server answers only the host that
//!   holds the command while it is active, checks ownership again and only then opens the
//!   password. A game that is not a Steam game is 404 `not_steam`.
//! - Steam Guard codes are relayed only from the command's actor or the account's owner.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use gw_db::DbError;
use gw_db::repo::commands::{ACTIVE, CommandRepo, CommandRow, SqlCommandRepo};
use gw_db::repo::game_servers::{GameServerRepo, GameServerRow};
use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::steam_accounts::{SqlSteamAccountRepo, SteamAccountRepo, SteamAccountRow};
use gw_protocol::command::Sensitive;
use gw_protocol::steam::{
    GuardMode, NOT_STEAM, STEAM_ACCOUNT_FORBIDDEN, STEAM_SOURCE_PATH, SteamLogin, SteamSource,
    SteamSourceRequest, check_password, check_username,
};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::ServerService;
use crate::app::AppState;
use crate::audit::{AuditActor, AuditEvent, AuditOutcome};
use crate::auth::{now, timestamp};
use crate::catalog::steam::branches::SteamBranches;
use crate::crypto::SecretBinding;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Verb};
use crate::woven::commands::{
    DispatchRefusal, HookFuture, PreDispatchAuthorize, SteamAccountOwner,
};
use crate::woven::hosts::WovenPeer;

/// Table of the sealed password binding.
pub const TABLE: &str = "steam_accounts";
/// Column of the sealed password binding.
pub const PASSWORD_COLUMN: &str = "password";
/// Longest label.
pub const MAX_LABEL: usize = 64;

/// The binding the password of account `id` is sealed for.
pub fn binding(id: &str) -> SecretBinding<'_> {
    SecretBinding::new(TABLE, id, PASSWORD_COLUMN)
}

/// A Steam account as the API shows it; the password never appears.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SteamAccountView {
    /// Account id.
    pub id: String,
    /// The user who stored it.
    pub owner_id: String,
    /// Label.
    pub label: String,
    /// Steam account name.
    pub username: String,
    /// How Steam Guard codes arrive: `none`, `email` or `mobile`.
    pub guard_mode: String,
    /// Servers that install with it.
    pub servers: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// A new Steam account.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewSteamAccount {
    /// Label, 1 to 64 characters.
    pub label: String,
    /// Steam account name: letters, digits and `_`, 1 to 64.
    pub username: String,
    /// Password, write-only: 1 to 128 characters without control characters or `"`.
    #[schema(value_type = String)]
    pub password: SecretString,
    /// `none` (default), `email` or `mobile`.
    #[serde(default)]
    pub guard_mode: Option<String>,
}

/// Changes to a Steam account; absent fields stay.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SteamAccountPatch {
    /// New label.
    #[serde(default)]
    pub label: Option<String>,
    /// New account name.
    #[serde(default)]
    pub username: Option<String>,
    /// New password, write-only.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub password: Option<SecretString>,
    /// New guard mode.
    #[serde(default)]
    pub guard_mode: Option<String>,
}

/// The Steam account a server installs with; `null` is an anonymous login.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerSteamAccount {
    /// The account, or `null`.
    pub steam_account_id: Option<String>,
}

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

fn forbidden_account() -> ApiError {
    coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        STEAM_ACCOUNT_FORBIDDEN,
        "the server's owner does not own this Steam account",
    )
}

fn clean_label(label: &str) -> Result<String, ApiError> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > MAX_LABEL || label.chars().any(char::is_control)
    {
        return Err(ApiError::Validation(format!(
            "label: 1 to {MAX_LABEL} characters without control characters"
        )));
    }
    Ok(label.to_owned())
}

fn guard_mode(text: Option<&str>) -> Result<GuardMode, ApiError> {
    match text {
        None => Ok(GuardMode::None),
        Some(text) => GuardMode::parse(text)
            .ok_or_else(|| ApiError::Validation("guard_mode: one of none, email, mobile".into())),
    }
}

fn username(text: &str) -> Result<String, ApiError> {
    check_username(text).map_err(|e| ApiError::Validation(format!("username: {e}")))?;
    Ok(text.to_owned())
}

fn password(value: &SecretString) -> Result<(), ApiError> {
    check_password(value.expose_secret())
        .map_err(|e| ApiError::Validation(format!("password: {e}")))
}

fn db_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::not_found("no such Steam account"),
        DbError::Conflict => {
            ApiError::Conflict("the Steam account conflicts with stored data".into())
        }
        other => ApiError::internal(other),
    }
}

/// Steam accounts over the servers feature's database and secret store.
#[derive(Debug, Clone)]
pub struct SteamAccounts {
    service: Arc<ServerService>,
    repo: SqlSteamAccountRepo,
}

impl SteamAccounts {
    /// The accounts of the servers feature in `state`.
    pub fn new(state: &AppState) -> Result<Self, ApiError> {
        let service = Arc::clone(state.servers()?);
        let repo = SqlSteamAccountRepo::new(service.db.clone());
        Ok(Self { service, repo })
    }

    fn caller(authz: &Authz) -> Result<&str, ApiError> {
        authz
            .account_id()
            .ok_or_else(|| ApiError::Forbidden("only accounts hold Steam accounts".into()))
    }

    async fn view(&self, row: SteamAccountRow) -> Result<SteamAccountView, ApiError> {
        let servers = self.repo.count_servers(&row.id).await.map_err(db_error)?;
        Ok(SteamAccountView {
            id: row.id,
            owner_id: row.owner_id,
            label: row.label,
            username: row.username,
            guard_mode: row.guard_mode,
            servers,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }

    // The account `id` when the caller owns it (or, with `admin_ok`, is an Admin); 404
    // otherwise, so other users cannot learn which ids exist.
    async fn visible(
        &self,
        authz: &Authz,
        id: &str,
        admin_ok: bool,
    ) -> Result<SteamAccountRow, ApiError> {
        let caller = Self::caller(authz)?;
        let row = self
            .repo
            .get(id)
            .await
            .map_err(db_error)?
            .ok_or_else(|| ApiError::not_found("no such Steam account"))?;
        if row.owner_id == caller {
            return Ok(row);
        }
        if authz.is_admin() {
            if admin_ok {
                return Ok(row);
            }
            return Err(ApiError::Forbidden(
                "only the owner may change a Steam account".into(),
            ));
        }
        Err(ApiError::not_found("no such Steam account"))
    }

    fn audit(&self, event: AuditEvent) {
        self.service.auth.audit(event);
    }

    /// The caller's accounts; every account for an Admin.
    pub async fn list(&self, authz: &Authz) -> Result<Vec<SteamAccountView>, ApiError> {
        let caller = Self::caller(authz)?;
        let rows = if authz.is_admin() {
            self.repo.list_all().await
        } else {
            self.repo.list_for_owner(caller).await
        }
        .map_err(db_error)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(self.view(row).await?);
        }
        Ok(out)
    }

    /// The account `id`.
    pub async fn get(&self, authz: &Authz, id: &str) -> Result<SteamAccountView, ApiError> {
        let row = self.visible(authz, id, true).await?;
        self.view(row).await
    }

    /// Store a new account owned by the caller.
    pub async fn create(
        &self,
        authz: &Authz,
        request: NewSteamAccount,
    ) -> Result<SteamAccountView, ApiError> {
        let owner = Self::caller(authz)?.to_owned();
        let label = clean_label(&request.label)?;
        let username = username(&request.username)?;
        password(&request.password)?;
        let mode = guard_mode(request.guard_mode.as_deref())?;
        let id = gw_db::new_id();
        let sealed = self
            .service
            .secrets
            .seal_row(&binding(&id), request.password.expose_secret())
            .map_err(ApiError::internal)?;
        let at = timestamp(now());
        let row = SteamAccountRow {
            id: id.clone(),
            owner_id: owner,
            label,
            username,
            password_secret_id: sealed.id.clone(),
            guard_mode: mode.as_str().to_owned(),
            created_at: at.clone(),
            updated_at: at,
        };
        let (secrets, repo, stored) = (
            Arc::clone(&self.service.secrets),
            self.repo.clone(),
            row.clone(),
        );
        self.service
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    secrets.insert_in(tx, &sealed).await?;
                    repo.create_in(tx, &stored).await
                })
            })
            .await
            .map_err(db_error)?;
        self.audit(
            AuditEvent::new("steam_account.create", audit_actor(authz))
                .target("steam_account", &id)
                .summary(format!(
                    "stored Steam account {}",
                    crate::audit::summary::label(&row.label)
                )),
        );
        self.view(row).await
    }

    /// Change the caller's account `id`.
    pub async fn update(
        &self,
        authz: &Authz,
        id: &str,
        patch: SteamAccountPatch,
    ) -> Result<SteamAccountView, ApiError> {
        let current = self.visible(authz, id, false).await?;
        let mut next = current.clone();
        if let Some(label) = &patch.label {
            next.label = clean_label(label)?;
        }
        if let Some(name) = &patch.username {
            next.username = username(name)?;
        }
        if let Some(mode) = &patch.guard_mode {
            guard_mode(Some(mode))?
                .as_str()
                .clone_into(&mut next.guard_mode);
        }
        let sealed = match &patch.password {
            Some(value) => {
                password(value)?;
                let row = self
                    .service
                    .secrets
                    .seal_row(&binding(id), value.expose_secret())
                    .map_err(ApiError::internal)?;
                next.password_secret_id.clone_from(&row.id);
                Some(row)
            }
            None => None,
        };
        next.updated_at = timestamp(now());
        let (secrets, repo, stored, old) = (
            Arc::clone(&self.service.secrets),
            self.repo.clone(),
            next.clone(),
            current.password_secret_id.clone(),
        );
        self.service
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(sealed) = &sealed {
                        secrets.insert_in(tx, sealed).await?;
                    }
                    if !repo.update_in(tx, &stored).await? {
                        return Err(DbError::NotFound);
                    }
                    if stored.password_secret_id != old {
                        secrets.delete_in(tx, &old).await?;
                    }
                    Ok(())
                })
            })
            .await
            .map_err(db_error)?;
        self.audit(
            AuditEvent::new("steam_account.update", audit_actor(authz))
                .target("steam_account", id)
                .summary(crate::audit::summary::changed(
                    &format!(
                        "Steam account {}",
                        crate::audit::summary::label(&next.label)
                    ),
                    &[
                        ("label", next.label != current.label),
                        ("username", next.username != current.username),
                        ("sign-in mode", next.guard_mode != current.guard_mode),
                        ("password", patch.password.is_some()),
                    ],
                )),
        );
        self.view(next).await
    }

    /// Delete account `id` (its owner or an Admin). Servers that used it install anonymously.
    pub async fn delete(&self, authz: &Authz, id: &str) -> Result<(), ApiError> {
        let row = self.visible(authz, id, true).await?;
        if !self.repo.delete(&row.id).await.map_err(db_error)? {
            return Err(ApiError::not_found("no such Steam account"));
        }
        self.audit(
            AuditEvent::new("steam_account.delete", audit_actor(authz))
                .target("steam_account", id)
                .summary(format!(
                    "deleted Steam account {}",
                    crate::audit::summary::label(&row.label)
                )),
        );
        Ok(())
    }

    /// The account server `server_id` installs with. Needs `server.view`.
    pub async fn for_server(
        &self,
        authz: &Authz,
        server_id: &str,
    ) -> Result<ServerSteamAccount, ApiError> {
        let row = self
            .service
            .authorized(authz, server_id, &[Verb::ServerView])
            .await?;
        let account = self.repo.for_server(&row.id).await.map_err(db_error)?;
        Ok(ServerSteamAccount {
            steam_account_id: account.map(|a| a.id),
        })
    }

    /// Select the account server `server_id` installs with, or `None` for an anonymous login.
    /// Needs `server.edit`; the account's owner must be the server's owner.
    pub async fn select(
        &self,
        authz: &Authz,
        server_id: &str,
        request: ServerSteamAccount,
    ) -> Result<ServerSteamAccount, ApiError> {
        let server = self
            .service
            .authorized(authz, server_id, &[Verb::ServerEdit])
            .await?;
        if let Some(account_id) = &request.steam_account_id {
            let game = SqlGameRepo::new(self.service.db.clone())
                .get(&server.game_id)
                .await
                .map_err(ApiError::internal)?;
            if game.source_kind != "steam" {
                return Err(coded(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    NOT_STEAM,
                    "the server's game is not installed through Steam",
                ));
            }
            let account = self.repo.get(account_id).await.map_err(db_error)?;
            let owned = account
                .as_ref()
                .is_some_and(|a| server.owner_id.as_deref() == Some(a.owner_id.as_str()));
            if !owned {
                self.audit(
                    AuditEvent::new("server.steam_account", audit_actor(authz))
                        .target("server", &server.id)
                        .outcome(AuditOutcome::Denied)
                        .summary("the Steam account is not the server owner's"),
                );
                return Err(forbidden_account());
            }
        }
        self.repo
            .select_for_server(&server.id, request.steam_account_id.as_deref())
            .await
            .map_err(db_error)?;
        self.audit(
            AuditEvent::new("server.steam_account", audit_actor(authz))
                .target("server", &server.id)
                .summary(match &request.steam_account_id {
                    Some(id) => format!("installs with Steam account {id}"),
                    None => "installs anonymously".to_owned(),
                }),
        );
        Ok(request)
    }
}

/// Whether the account `account` may be used for `server`.
fn owns(server: &GameServerRow, account: &SteamAccountRow) -> bool {
    server.owner_id.as_deref() == Some(account.owner_id.as_str())
}

/// Refuses an install or update whose server installs with a Steam account its owner does
/// not own (anymore); the password is never opened here.
#[derive(Debug, Clone)]
pub struct OwnershipCheck {
    service: Arc<ServerService>,
}

impl OwnershipCheck {
    /// The check over the servers feature `service`.
    pub fn new(service: Arc<ServerService>) -> Self {
        Self { service }
    }
}

impl PreDispatchAuthorize for OwnershipCheck {
    fn authorize<'a>(
        &'a self,
        command: &'a CommandRow,
    ) -> HookFuture<'a, Result<(), DispatchRefusal>> {
        Box::pin(async move {
            let refuse = |message: &str| DispatchRefusal {
                code: STEAM_ACCOUNT_FORBIDDEN.to_owned(),
                message: message.to_owned(),
            };
            let Some(server_id) = &command.server_id else {
                return Ok(());
            };
            let repo = SqlSteamAccountRepo::new(self.service.db.clone());
            let account = match repo.for_server(server_id).await {
                Ok(Some(account)) => account,
                Ok(None) => return Ok(()),
                Err(error) => {
                    tracing::warn!(%error, server = %server_id, "cannot check the Steam account of an install");
                    return Err(refuse(
                        "the Steam account of the server could not be checked",
                    ));
                }
            };
            match self.service.find(server_id).await {
                Ok(server) if owns(&server, &account) => Ok(()),
                Ok(_) => Err(refuse(
                    "the server's owner does not own its Steam account; select another one",
                )),
                Err(error) => {
                    tracing::warn!(%error, server = %server_id, "cannot check the Steam account of an install");
                    Err(refuse("the server could not be checked"))
                }
            }
        })
    }
}

/// Tells the command queue who owns the Steam account of an install, so its owner may relay
/// Steam Guard codes.
#[derive(Debug, Clone)]
pub struct AccountOwner {
    db: gw_db::Db,
}

impl AccountOwner {
    /// The lookup over `db`.
    pub fn new(db: gw_db::Db) -> Self {
        Self { db }
    }
}

impl SteamAccountOwner for AccountOwner {
    fn is_owner<'a>(
        &'a self,
        command: &'a CommandRow,
        user_id: &'a str,
    ) -> HookFuture<'a, anyhow::Result<bool>> {
        Box::pin(async move {
            let Some(server_id) = &command.server_id else {
                return Ok(false);
            };
            let account = SqlSteamAccountRepo::new(self.db.clone())
                .for_server(server_id)
                .await?;
            Ok(account.is_some_and(|a| a.owner_id == user_id))
        })
    }
}

/// Registers the dispatch check for installs and updates and the Steam Guard owner lookup.
pub fn register(service: &Arc<ServerService>) {
    let hooks = service.woven.commands().hooks();
    let check = Arc::new(OwnershipCheck {
        service: Arc::clone(service),
    });
    hooks.register_pre_dispatch(
        "server_install",
        Arc::clone(&check) as Arc<dyn PreDispatchAuthorize>,
    );
    hooks.register_pre_dispatch("server_update", check as Arc<dyn PreDispatchAuthorize>);
    hooks.register_steam_owner(Arc::new(AccountOwner {
        db: service.db.clone(),
    }));
}

/// The Steam source route, for the Woven listener.
pub fn woven_routes() -> Router<AppState> {
    Router::new().route(STEAM_SOURCE_PATH, post(steam_source))
}

async fn steam_source(
    State(state): State<AppState>,
    peer: Option<Extension<WovenPeer>>,
    Json(request): Json<SteamSourceRequest>,
) -> Result<Response, ApiError> {
    let Some(Extension(peer)) = peer else {
        return Err(ApiError::Unauthorized(
            "a Woven client certificate is required".into(),
        ));
    };
    let service = Arc::clone(state.servers()?);
    let source = resolve_source(&service, &peer.host_id, request.command_id).await?;
    Ok((StatusCode::OK, [(CACHE_CONTROL, "no-store")], Json(source)).into_response())
}

/// The Steam side of command `command_id` for host `host_id`; see the module docs.
pub async fn resolve_source(
    service: &Arc<ServerService>,
    host_id: &str,
    command_id: Uuid,
) -> Result<SteamSource, ApiError> {
    let actor = AuditActor::Woven {
        id: host_id.to_owned(),
    };
    let no_command = || ApiError::Forbidden("this host runs no such install or update".into());
    let command = SqlCommandRepo::new(service.db.clone())
        .get(&command_id.to_string())
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(no_command)?;
    let install = matches!(command.kind.as_str(), "server_install" | "server_update");
    if command.host_id != host_id || !install || !ACTIVE.contains(&command.state.as_str()) {
        return Err(no_command());
    }
    let server_id = command.server_id.clone().ok_or_else(no_command)?;
    let server = service.find(&server_id).await?;
    let game = SqlGameRepo::new(service.db.clone())
        .get(&server.game_id)
        .await
        .map_err(ApiError::internal)?;
    if game.source_kind != "steam" {
        return Err(coded(
            StatusCode::NOT_FOUND,
            NOT_STEAM,
            "the server's game is not installed through Steam",
        ));
    }
    let app_id = game
        .steam_server_app_id
        .or(game.steam_app_id)
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "steam_source_unavailable",
                "the game has no Steam app id",
            )
        })?;
    let account = SqlSteamAccountRepo::new(service.db.clone())
        .for_server(&server.id)
        .await
        .map_err(ApiError::internal)?;
    let login = match account {
        None => SteamLogin::Anonymous,
        Some(account) if !owns(&server, &account) => {
            service.auth.audit(
                AuditEvent::new("steam_account.use", actor)
                    .target("server", &server.id)
                    .outcome(AuditOutcome::Denied)
                    .summary("the server's owner does not own its Steam account"),
            );
            return Err(coded(
                StatusCode::FORBIDDEN,
                STEAM_ACCOUNT_FORBIDDEN,
                "the server's owner does not own its Steam account",
            ));
        }
        Some(account) => {
            let password = service
                .secrets
                .open(&account.password_secret_id, &binding(&account.id))
                .await
                .map_err(ApiError::internal)?;
            let account_id = Uuid::parse_str(&account.id).map_err(ApiError::internal)?;
            let login = SteamLogin::Account {
                account_id,
                username: account.username.clone(),
                password: Sensitive::new(password.expose_secret().to_owned()),
                guard_mode: GuardMode::parse(&account.guard_mode).unwrap_or_default(),
            };
            service.auth.audit(
                AuditEvent::new("steam_account.use", actor)
                    .target("steam_account", &account.id)
                    .summary(format!("handed to the host for server {}", server.id)),
            );
            login
        }
    };
    let os = service.os_of(&server.host_id).await?;
    let branches = SteamBranches::of(&service.db, &game).await;
    let branch = branches.map_err(ApiError::internal)?.for_install(os).await;
    let branch = branch.map_err(ApiError::internal)?;
    // Without a definition the host keeps the one it has.
    let definition = match service.host_state(&server).await {
        Ok(state) if !state.effective.issues.is_empty() => None,
        Ok(state) if ServerService::check_replaceable(&server, &state).is_err() => {
            tracing::warn!(
                server = %server.id,
                "the server should be running, so its new definition waits for an update while \
                 it is stopped"
            );
            None
        }
        Ok(state) => {
            let (repo, id, command, sent) = (
                service.repo().clone(),
                server.id.clone(),
                command_id.to_string(),
                state.to_send(&server, os),
            );
            service
                .db
                .tx(move |tx| {
                    Box::pin(async move { repo.profile_sent_in(tx, &id, &command, &sent).await })
                })
                .await
                .map_err(ApiError::internal)?;
            serde_json::to_value(state.effective.resolved.to_definition()).ok()
        }
        Err(error) => {
            tracing::warn!(%error, server = %server.id, "no definition for the Steam install");
            None
        }
    };
    Ok(SteamSource {
        app_id,
        login,
        branch,
        definition,
        size_estimate_bytes: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_guard_modes_are_checked() {
        assert_eq!(clean_label("  Main ").ok().as_deref(), Some("Main"));
        assert!(clean_label("").is_err());
        assert!(clean_label(&"x".repeat(MAX_LABEL + 1)).is_err());
        assert!(clean_label("a\nb").is_err());
        assert_eq!(guard_mode(None).ok(), Some(GuardMode::None));
        assert_eq!(guard_mode(Some("mobile")).ok(), Some(GuardMode::Mobile));
        assert!(guard_mode(Some("sms")).is_err());
        assert!(username("anonymous").is_err());
        assert!(password(&SecretString::from("a\"b".to_owned())).is_err());
    }
}
