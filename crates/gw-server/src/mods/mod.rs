//! Mods of game servers: which mods a server has, installing, updating and removing them on
//! its host, and tracking the newest version of each mod.
//!
//! - A game supports mods when its default definition has a `mods` spec: the resource that is
//!   the mod root and, for workshop mods, the Steam app the items belong to.
//! - Sources: Steam Workshop items (by id or link, details from the Steam Web API) and files
//!   of the game's file store (`manual`). Vendor URLs and Modrinth are not supported yet.
//! - Each change is a Woven command (`mod_install`, `mod_uninstall`) that stops the server
//!   first; Woven starts it again when it should run. Woven places files only inside the mod's
//!   folder, never over files it did not place, and an uninstall removes exactly the files it
//!   recorded.
//! - The rows follow the commands: [`start`] settles them when a command finishes, and listing
//!   settles any a restart missed.
//! - Updates are never installed by themselves: the `mods.update_check` job records newer
//!   versions and tells the owners; "update mods" installs them.

pub mod manual;
pub mod update_check;
pub mod workshop;

use std::net::IpAddr;
use std::sync::Arc;

use axum::http::StatusCode;
use gw_db::repo::commands::{
    ACTIVE, CANCELED, CommandRepo, CommandRow, EXPIRED, FAILED, SUCCEEDED, SqlCommandRepo,
};
use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::game_servers::{GameServerRow, STATE_NOT_INSTALLED};
use gw_db::repo::hosts::{HostRepo, SqlHostRepo};
use gw_db::repo::mods::{
    ModRepo, ModRow, SOURCE_MANUAL, SOURCE_WORKSHOP, STATE_FAILED, STATE_INSTALLED,
    STATE_INSTALLING, STATE_UNINSTALLING, ServerModRow, ServerModView, SqlModRepo,
};
use gw_db::{Db, DbError, new_id};
use gw_gamedef::{ModFileLayout, ModSpec, Os};
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;
use gw_protocol::install::ArtifactSource;
use gw_protocol::mods::{ModInstallPlan, ModSource, check_target_dir};
use uuid::Uuid;

use self::workshop::{WorkshopClient, WorkshopItem};
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::auth::{AuthState, now, timestamp};
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::manage::audit_actor;
use crate::servers::ServerService;
use crate::servers::config::host_os;
use crate::woven::WovenState;
use crate::woven::commands::{
    CommandActor, CommandError, CommandService, NewCommand, PreparedCommand, stored_kind,
};
use crate::woven::downloads::{DownloadGate, DownloadGates, GateFuture};

/// Longest message kept from a failed command.
const MAX_ERROR: usize = 500;
/// Lowest and highest load order.
pub const LOAD_ORDER_RANGE: std::ops::RangeInclusive<i64> = -10_000..=10_000;

pub(crate) fn coded_conflict(code: &'static str, message: &str) -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code,
        message: message.to_owned(),
    }
}

/// What to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModRequest {
    /// A workshop item id or link.
    Workshop(String),
    /// A file of the server's game.
    File(String),
}

/// A server's mod as the API shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerMod {
    /// The row with its mod.
    pub view: ServerModView,
    /// A newer version than the installed one is known.
    pub update_available: bool,
}

/// Whether `latest` is newer than `installed` for a mod of `source`.
pub fn is_newer(source: &str, installed: &str, latest: &str) -> bool {
    if installed.is_empty() || latest.is_empty() {
        return false;
    }
    if source == SOURCE_WORKSHOP {
        return match (installed.parse::<u64>(), latest.parse::<u64>()) {
            (Ok(installed), Ok(latest)) => latest > installed,
            _ => installed != latest,
        };
    }
    installed != latest
}

/// The mods feature over the state of a running server.
pub struct Mods {
    db: Db,
    repo: SqlModRepo,
    servers: Arc<ServerService>,
    woven: Arc<WovenState>,
    auth: Arc<AuthState>,
}

impl std::fmt::Debug for Mods {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mods").finish_non_exhaustive()
    }
}

fn db_error(error: DbError) -> ApiError {
    match error {
        DbError::NotFound => ApiError::NotFound("not found".into()),
        other => ApiError::internal(other),
    }
}

impl Mods {
    /// The feature over `state`; fails when the database, Woven or servers are not attached.
    pub fn of(state: &AppState) -> Result<Self, ApiError> {
        let db = state
            .db
            .clone()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no database is attached")))?;
        let woven = state
            .woven
            .clone()
            .ok_or_else(|| ApiError::internal(anyhow::anyhow!("no Woven state is attached")))?;
        Ok(Self {
            repo: SqlModRepo::new(db.clone()),
            db,
            servers: Arc::clone(state.servers()?),
            woven,
            auth: Arc::clone(&state.auth),
        })
    }

    fn commands(&self) -> &Arc<CommandService> {
        self.woven.commands()
    }

    /// The mods of `row`, by load order, after settling rows whose command has finished.
    pub async fn list(&self, row: &GameServerRow) -> Result<Vec<ServerMod>, ApiError> {
        let views = self.repo.for_server(&row.id).await.map_err(db_error)?;
        let mut settled = false;
        for view in &views {
            if let Some(command) = view.server_mod.command_id.as_deref()
                && matches!(
                    view.server_mod.state.as_str(),
                    STATE_INSTALLING | STATE_UNINSTALLING
                )
            {
                settled |= settle_command(&self.db, command).await.unwrap_or(false);
            }
        }
        let views = if settled {
            self.repo.for_server(&row.id).await.map_err(db_error)?
        } else {
            views
        };
        Ok(views
            .into_iter()
            .map(|view| ServerMod {
                update_available: view.server_mod.state == STATE_INSTALLED
                    && is_newer(
                        &view.source,
                        &view.server_mod.installed_version,
                        &view.latest_version,
                    ),
                view,
            })
            .collect())
    }

    /// One mod of `row`; 404 when the server does not have it.
    pub async fn get(&self, row: &GameServerRow, mod_id: &str) -> Result<ServerMod, ApiError> {
        self.list(row)
            .await?
            .into_iter()
            .find(|m| m.view.server_mod.mod_id == mod_id)
            .ok_or_else(|| ApiError::NotFound("the server has no such mod".into()))
    }

    /// The mod spec of `row`'s game and the mod root on its host.
    async fn mod_root(&self, row: &GameServerRow) -> Result<(ModSpec, String), ApiError> {
        if row.delete_requested_at.is_some() {
            return Err(coded_conflict(
                "server_deleting",
                "the server is being deleted",
            ));
        }
        if row.actual_state == STATE_NOT_INSTALLED {
            return Err(coded_conflict(
                "server_not_installed",
                "install the server before adding mods",
            ));
        }
        let effective = self.servers.effective_config(row).await?;
        let Some(spec) = effective.resolved.mods.clone() else {
            return Err(coded_conflict(
                "mods_not_supported",
                "the game's definition does not support mods",
            ));
        };
        let host = SqlHostRepo::new(self.db.clone())
            .get(&row.host_id)
            .await
            .map_err(ApiError::internal)?;
        let os = host_os(&host.os).ok_or_else(|| {
            coded_conflict(
                "host_os_unknown",
                "the host has not reported its operating system yet; wait until it connects",
            )
        })?;
        let unusable = || {
            coded_conflict(
                "mod_dir_unusable",
                "the game's definition names no usable mod directory for the host's operating system",
            )
        };
        let root = effective
            .resolved
            .resources
            .iter()
            .find(|r| r.key == spec.mod_dir)
            .and_then(|r| match os {
                Os::Windows => r.path_windows.as_deref(),
                Os::Linux => r.path_linux.as_deref(),
            })
            .map(|p| {
                p.replace('\\', "/")
                    .trim_start_matches("./")
                    .trim_end_matches('/')
                    .to_owned()
            })
            .filter(|p| !p.is_empty())
            .ok_or_else(unusable)?;
        check_target_dir(&root).map_err(|_| unusable())?;
        Ok((spec, root))
    }

    /// Where a mod goes: the mod root, plus its own folder unless the game wants mods flat.
    fn target(spec: &ModSpec, root: &str, folder: &str) -> Result<String, ApiError> {
        let target = match spec.file_layout {
            ModFileLayout::Folder => format!("{root}/{folder}"),
            ModFileLayout::Flat => root.to_owned(),
        };
        check_target_dir(&target).map_err(|_| {
            coded_conflict(
                "mod_dir_unusable",
                "the mod's folder name cannot be used on the host",
            )
        })?;
        Ok(target)
    }

    /// Find the mod or describe a new row for it, and build its install source and folder.
    async fn resolve(
        &self,
        row: &GameServerRow,
        spec: &ModSpec,
        request: &ModRequest,
    ) -> Result<(ModRow, bool, ModSource, String), ApiError> {
        let at = timestamp(now());
        match request {
            ModRequest::Workshop(input) => {
                let app_id = spec.workshop_app_id.ok_or_else(|| {
                    coded_conflict(
                        "workshop_not_supported",
                        "the game's definition does not take workshop mods",
                    )
                })?;
                let item_id = workshop::parse_item(input).ok_or_else(|| {
                    ApiError::Validation(
                        "workshop: must be a workshop item id or a steamcommunity.com item link"
                            .into(),
                    )
                })?;
                let item = self.workshop_item(item_id).await?;
                if item.app_id.is_some_and(|id| id != app_id) {
                    return Err(ApiError::Validation(
                        "workshop: the item belongs to another game".into(),
                    ));
                }
                let external = item_id.to_string();
                let source = ModSource::Workshop { app_id, item_id };
                let found = self
                    .repo
                    .find(&row.game_id, SOURCE_WORKSHOP, &external)
                    .await
                    .map_err(db_error)?;
                let (mod_row, new) = match found {
                    Some(existing) => (existing, false),
                    None => (
                        ModRow {
                            id: new_id(),
                            game_id: row.game_id.clone(),
                            source: SOURCE_WORKSHOP.to_owned(),
                            external_id: external.clone(),
                            name: item.title.clone(),
                            latest_version: item.time_updated.to_string(),
                            latest_checked_at: Some(at.clone()),
                            file_id: None,
                            created_at: at.clone(),
                            updated_at: at,
                        },
                        true,
                    ),
                };
                Ok((mod_row, new, source, external))
            }
            ModRequest::File(file_id) => {
                let file = match SqlGameFileRepo::new(self.db.clone())
                    .get(&row.game_id, file_id)
                    .await
                {
                    Ok(file) => file,
                    Err(DbError::NotFound) => {
                        return Err(ApiError::Validation(
                            "file_id: not a file of the server's game".into(),
                        ));
                    }
                    Err(other) => return Err(ApiError::internal(other)),
                };
                let name = manual::usable_name(&file)?.to_owned();
                let found = self
                    .repo
                    .find(&row.game_id, SOURCE_MANUAL, &name)
                    .await
                    .map_err(db_error)?;
                let newest = manual::newest(&self.db, &row.game_id, &name)
                    .await?
                    .unwrap_or(file);
                self.servers
                    .check_format(&row.host_id, &newest.format)
                    .await?;
                let source = manual::source_of(&newest)?;
                let folder = manual::folder_of(&name, manual::is_archive(&newest)).to_owned();
                let (mod_row, new) = match found {
                    Some(existing) => (existing, false),
                    None => (
                        ModRow {
                            id: new_id(),
                            game_id: row.game_id.clone(),
                            source: SOURCE_MANUAL.to_owned(),
                            external_id: name.clone(),
                            name,
                            latest_version: newest.version.clone(),
                            latest_checked_at: Some(at.clone()),
                            file_id: Some(newest.id.clone()),
                            created_at: at.clone(),
                            updated_at: at,
                        },
                        true,
                    ),
                };
                Ok((mod_row, new, source, folder))
            }
        }
    }

    async fn workshop_item(&self, item_id: u64) -> Result<WorkshopItem, ApiError> {
        let unreachable = |e: &dyn std::fmt::Display| {
            tracing::warn!(error = %e, "workshop lookup failed");
            ApiError::Coded {
                status: StatusCode::BAD_GATEWAY,
                code: "workshop_unreachable",
                message: "the Steam Web API cannot be reached; try again later".into(),
            }
        };
        let client = WorkshopClient::shared().map_err(|e| unreachable(&e))?;
        client
            .details(&[item_id])
            .await
            .map_err(|e| unreachable(&e))?
            .into_iter()
            .find(|item| item.item_id == item_id)
            .ok_or_else(|| {
                ApiError::Validation("workshop: no public workshop item has that id".into())
            })
    }

    /// The install source of an existing mod, at its newest version.
    async fn source_of(
        &self,
        row: &GameServerRow,
        spec: &ModSpec,
        mod_row: &ModRow,
    ) -> Result<(ModSource, String), ApiError> {
        match mod_row.source.as_str() {
            SOURCE_WORKSHOP => {
                let app_id = spec.workshop_app_id.ok_or_else(|| {
                    coded_conflict(
                        "workshop_not_supported",
                        "the game's definition does not take workshop mods",
                    )
                })?;
                let item_id = workshop::parse_item(&mod_row.external_id)
                    .ok_or_else(|| ApiError::internal(anyhow::anyhow!("stored workshop id")))?;
                Ok((
                    ModSource::Workshop { app_id, item_id },
                    mod_row.external_id.clone(),
                ))
            }
            SOURCE_MANUAL => {
                let file = manual::newest(&self.db, &mod_row.game_id, &mod_row.external_id)
                    .await?
                    .ok_or_else(|| {
                        coded_conflict(
                            "mod_file_missing",
                            "the game has no file of this mod any more",
                        )
                    })?;
                self.servers
                    .check_format(&row.host_id, &file.format)
                    .await?;
                let folder =
                    manual::folder_of(&mod_row.external_id, manual::is_archive(&file)).to_owned();
                Ok((manual::source_of(&file)?, folder))
            }
            _ => Err(coded_conflict(
                "mod_source_unsupported",
                "this mod's source cannot be installed",
            )),
        }
    }

    fn check_idle(existing: Option<&ServerModView>) -> Result<(), ApiError> {
        if existing.is_some_and(|v| {
            matches!(
                v.server_mod.state.as_str(),
                STATE_INSTALLING | STATE_UNINSTALLING
            )
        }) {
            return Err(coded_conflict(
                "mod_busy",
                "the mod is being installed or removed; wait until that finishes",
            ));
        }
        Ok(())
    }

    /// Queue the install of a new mod on `row`.
    pub async fn install(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        request: &ModRequest,
        ip: IpAddr,
    ) -> Result<(String, String), ApiError> {
        let (spec, root) = self.mod_root(row).await?;
        let (mod_row, new, source, folder) = self.resolve(row, &spec, request).await?;
        let existing = self
            .repo
            .server_mod(&row.id, &mod_row.id)
            .await
            .map_err(db_error)?;
        Self::check_idle(existing.as_ref())?;
        let target = Self::target(&spec, &root, &folder)?;
        let activity = self
            .queue_install(authz, row, &mod_row, new, source, target, ip)
            .await?;
        Ok((activity, mod_row.id))
    }

    /// Queue an install of the newest version of every enabled mod of `row` that has one.
    pub async fn update_all(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        ip: IpAddr,
    ) -> Result<Vec<String>, ApiError> {
        let mods = self.list(row).await?;
        let (spec, root) = self.mod_root(row).await?;
        let mut activities = Vec::new();
        for m in mods
            .into_iter()
            .filter(|m| m.update_available && m.view.server_mod.enabled)
        {
            let mod_row = self
                .repo
                .get(&m.view.server_mod.mod_id)
                .await
                .map_err(db_error)?
                .ok_or_else(|| ApiError::NotFound("no such mod".into()))?;
            let (source, folder) = self.source_of(row, &spec, &mod_row).await?;
            let target = Self::target(&spec, &root, &folder)?;
            activities.push(
                self.queue_install(authz, row, &mod_row, false, source, target, ip)
                    .await?,
            );
        }
        Ok(activities)
    }

    #[allow(clippy::too_many_arguments)]
    async fn queue_install(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        mod_row: &ModRow,
        new: bool,
        source: ModSource,
        target_dir: String,
        ip: IpAddr,
    ) -> Result<String, ApiError> {
        let plan = ModInstallPlan {
            mod_id: Uuid::parse_str(&mod_row.id).map_err(ApiError::internal)?,
            source,
            target_dir,
            stop_first: true,
        };
        let kind = CommandKind::ModInstall {
            server_id: Uuid::parse_str(&row.id).map_err(ApiError::internal)?,
            plan: Box::new(plan),
        };
        let prepared = self.prepare(authz, row, kind)?;
        let at = timestamp(now());
        let server_mod = ServerModRow {
            server_id: row.id.clone(),
            mod_id: mod_row.id.clone(),
            state: STATE_INSTALLING.to_owned(),
            installed_version: String::new(),
            enabled: true,
            load_order: 0,
            command_id: Some(prepared.row().id.clone()),
            last_error: String::new(),
            created_at: at.clone(),
            updated_at: at,
        };
        let created = new.then(|| mod_row.clone());
        self.commit(&prepared, created, Some(server_mod)).await?;
        self.audit(
            authz,
            row,
            "server.mod.install",
            ip,
            &format!(
                "install mod {} on server {}",
                crate::audit::summary::label(&mod_row.name),
                crate::audit::summary::label(&row.name)
            ),
        );
        Ok(prepared.row().id.clone())
    }

    /// Queue the removal of mod `mod_id` from `row`.
    pub async fn uninstall(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        mod_id: &str,
        ip: IpAddr,
    ) -> Result<String, ApiError> {
        let existing = self.get(row, mod_id).await?;
        Self::check_idle(Some(&existing.view))?;
        if row.delete_requested_at.is_some() {
            return Err(coded_conflict(
                "server_deleting",
                "the server is being deleted",
            ));
        }
        let kind = CommandKind::ModUninstall {
            server_id: Uuid::parse_str(&row.id).map_err(ApiError::internal)?,
            mod_id: Uuid::parse_str(mod_id).map_err(ApiError::internal)?,
            stop_first: true,
        };
        let prepared = self.prepare(authz, row, kind)?;
        let mut server_mod = existing.view.server_mod.clone();
        STATE_UNINSTALLING.clone_into(&mut server_mod.state);
        server_mod.command_id = Some(prepared.row().id.clone());
        server_mod.last_error.clear();
        server_mod.updated_at = timestamp(now());
        self.commit(&prepared, None, Some(server_mod)).await?;
        self.audit(
            authz,
            row,
            "server.mod.uninstall",
            ip,
            &format!(
                "remove mod {} from server {}",
                crate::audit::summary::label(&existing.view.name),
                crate::audit::summary::label(&row.name)
            ),
        );
        Ok(prepared.row().id.clone())
    }

    /// Set whether mod `mod_id` of `row` is enabled and where it loads.
    pub async fn set_options(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        mod_id: &str,
        enabled: Option<bool>,
        load_order: Option<i64>,
        ip: IpAddr,
    ) -> Result<ServerMod, ApiError> {
        if load_order.is_some_and(|o| !LOAD_ORDER_RANGE.contains(&o)) {
            return Err(ApiError::Validation(format!(
                "load_order: must lie in {}..={}",
                LOAD_ORDER_RANGE.start(),
                LOAD_ORDER_RANGE.end()
            )));
        }
        let existing = self.get(row, mod_id).await?;
        let current = &existing.view.server_mod;
        self.repo
            .set_options(
                &row.id,
                mod_id,
                enabled.unwrap_or(current.enabled),
                load_order.unwrap_or(current.load_order),
                &timestamp(now()),
            )
            .await
            .map_err(db_error)?;
        self.audit(
            authz,
            row,
            "server.mod.options",
            ip,
            &format!(
                "change mod {} of server {}",
                crate::audit::summary::label(&existing.view.name),
                crate::audit::summary::label(&row.name)
            ),
        );
        self.get(row, mod_id).await
    }

    fn prepare(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        kind: CommandKind,
    ) -> Result<PreparedCommand, ApiError> {
        Ok(self.commands().prepare(NewCommand::new(
            row.host_id.clone(),
            kind,
            CommandActor::of(authz),
        ))?)
    }

    async fn commit(
        &self,
        prepared: &PreparedCommand,
        created: Option<ModRow>,
        server_mod: Option<ServerModRow>,
    ) -> Result<(), ApiError> {
        let (repo, commands, insert) = (
            self.repo.clone(),
            Arc::clone(self.commands()),
            prepared.clone(),
        );
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    if let Some(created) = &created {
                        repo.create_in(tx, created).await?;
                    }
                    if let Some(server_mod) = &server_mod {
                        repo.put_in(tx, server_mod).await?;
                    }
                    commands.insert_in(tx, &insert).await
                })
            })
            .await
            .map_err(|e| match e {
                // A concurrent request added the same mod first.
                DbError::Conflict => {
                    coded_conflict("mod_busy", "the mod changed meanwhile; try again")
                }
                other => ApiError::from(CommandError::from(other)),
            })?;
        self.commands().enqueued(prepared);
        Ok(())
    }

    fn audit(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        action: &'static str,
        ip: IpAddr,
        summary: &str,
    ) {
        self.auth.audit(
            AuditEvent::new(action, audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(summary.to_owned()),
        );
    }
}

/// Settle the `server_mods` row of command `command_id` when the command has finished;
/// `true` when a row changed.
pub async fn settle_command(db: &Db, command_id: &str) -> Result<bool, DbError> {
    let Some(command) = SqlCommandRepo::new(db.clone()).get(command_id).await? else {
        return Ok(false);
    };
    settle(db, &command).await
}

fn failure_of(command: &CommandRow) -> String {
    let text = match (&command.error_code, &command.message) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (Some(code), None) => code.clone(),
        (None, Some(message)) => message.clone(),
        (None, None) => format!("the command ended {}", command.state),
    };
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_ERROR)
        .collect()
}

async fn settle(db: &Db, command: &CommandRow) -> Result<bool, DbError> {
    let state = command.state.as_str();
    if ![SUCCEEDED, FAILED, CANCELED, EXPIRED].contains(&state) {
        return Ok(false);
    }
    let repo = SqlModRepo::new(db.clone());
    let at = timestamp(now());
    match stored_kind(command) {
        Some(CommandKind::ModInstall { .. }) if state == SUCCEEDED => {
            let version = command
                .result_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<ResultData>(json).ok())
                .and_then(|data| match data {
                    ResultData::ModInstalled { version, .. } => Some(version),
                    _ => None,
                });
            repo.settle(&command.id, STATE_INSTALLED, version.as_deref(), "", &at)
                .await
        }
        Some(CommandKind::ModUninstall { .. }) if state == SUCCEEDED => {
            repo.delete_by_command(&command.id).await
        }
        Some(CommandKind::ModInstall { .. } | CommandKind::ModUninstall { .. }) => {
            repo.settle(&command.id, STATE_FAILED, None, &failure_of(command), &at)
                .await
        }
        _ => Ok(false),
    }
}

/// Admits a host that runs a `mod_install` of a file of the game.
#[derive(Debug, Clone)]
struct ModGate {
    db: Db,
}

impl ModGate {
    async fn check(&self, host_id: &str, game_id: &str) -> Result<bool, DbError> {
        let files = SqlGameFileRepo::new(self.db.clone());
        for command in SqlCommandRepo::new(self.db.clone())
            .open_of_kind(host_id, "mod_install")
            .await?
        {
            if !ACTIVE.contains(&command.state.as_str()) {
                continue;
            }
            let Some(CommandKind::ModInstall { plan, .. }) = stored_kind(&command) else {
                continue;
            };
            let ModSource::File { artifact, .. } = &plan.source else {
                continue;
            };
            let ArtifactSource::ServerFile { file_id } = &artifact.source else {
                continue;
            };
            match files.get(game_id, &file_id.to_string()).await {
                Ok(_) => return Ok(true),
                Err(DbError::NotFound) => {}
                Err(other) => return Err(other),
            }
        }
        Ok(false)
    }
}

impl DownloadGate for ModGate {
    fn allows<'a>(&'a self, host_id: &'a str, game_id: &'a str) -> GateFuture<'a> {
        Box::pin(async move {
            match self.check(host_id, game_id).await {
                Err(_) if closed(&self.db) => Ok(false),
                other => other,
            }
        })
    }
}

fn closed(db: &Db) -> bool {
    match db {
        Db::Sqlite(pools) => pools.reader.is_closed() || pools.writer.is_closed(),
        Db::Postgres(pools) => pools.pool.is_closed(),
    }
}

/// Start the mods feature: let hosts download mod files while they install them, and settle
/// mod rows when their commands finish. Needs the database and Woven attached.
pub fn start(state: &AppState) -> anyhow::Result<()> {
    let db = state
        .db
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no database is attached"))?;
    let woven = state
        .woven
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no Woven state is attached"))?;
    DownloadGates::register(Arc::new(ModGate { db: db.clone() }));
    let mut finished = woven.commands().subscribe_finished();
    let shutdown = state.shutdown.clone();
    drop(tokio::spawn(async move {
        settle_open(&db).await;
        loop {
            let done = tokio::select! {
                () = shutdown.cancelled() => return,
                next = finished.recv() => next,
            };
            match done {
                Ok(done) => {
                    if !matches!(
                        done.data,
                        None | Some(
                            ResultData::ModInstalled { .. } | ResultData::ModUninstalled { .. }
                        )
                    ) {
                        continue;
                    }
                    if let Err(error) = settle_command(&db, &done.command_id).await
                        && !closed(&db)
                    {
                        tracing::warn!(%error, "cannot settle a mod command");
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => settle_open(&db).await,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    }));
    Ok(())
}

/// Settle every row whose command finished while nobody listened.
async fn settle_open(db: &Db) {
    let rows = match SqlModRepo::new(db.clone()).unsettled().await {
        Ok(rows) => rows,
        Err(error) => {
            if !closed(db) {
                tracing::warn!(%error, "cannot list unsettled mod commands");
            }
            return;
        }
    };
    for row in rows {
        if let Some(command) = row.command_id.as_deref()
            && let Err(error) = settle_command(db, command).await
        {
            tracing::warn!(%error, "cannot settle a mod command");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workshop_versions_compare_as_times() {
        assert!(is_newer(SOURCE_WORKSHOP, "1700", "1800"));
        assert!(!is_newer(SOURCE_WORKSHOP, "1800", "1700"));
        assert!(!is_newer(SOURCE_WORKSHOP, "1800", "1800"));
        assert!(!is_newer(SOURCE_WORKSHOP, "", "1800"));
        assert!(is_newer(SOURCE_MANUAL, "1.0", "1.1"));
        assert!(!is_newer(SOURCE_MANUAL, "1.1", "1.1"));
    }
}
