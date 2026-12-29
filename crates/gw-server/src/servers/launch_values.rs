//! The launch values a server pushes to its host: ports, name, passwords, limits and the
//! license flag.
//!
//! Woven stores them sealed and starts the game from them, so a restart by its reconciler after
//! a crash or a host reboot needs no connection to the server. They are queued as a
//! `launch_values_set` command before every start and restart, and again after a change to
//! what they hold (name, license, a password, the ports, the limits, a profile). The command
//! carries the complete set, so a value that is gone is removed on the host.
//!
//! Woven reports a hash of the set it holds with its inventory; [`super::launch_drift`] pushes
//! the set again when that hash differs from `ServerService::launch_hash`.

use std::sync::Arc;

use gw_db::repo::game_servers::GameServerRow;
use gw_protocol::command::CommandKind;
use gw_protocol::launch::{LaunchValue, launch_values_hash};
use uuid::Uuid;

use super::config::ConfigBuilder;
use super::service::ServerService;
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::woven::commands::{CommandActor, NewCommand, PreparedCommand};

impl ServerService {
    fn launch_kind(row: &GameServerRow, values: Vec<LaunchValue>) -> Result<CommandKind, ApiError> {
        Ok(CommandKind::LaunchValuesSet {
            server_id: Uuid::parse_str(&row.id).map_err(ApiError::internal)?,
            values,
        })
    }

    /// The values `row` is launched with now.
    pub(super) async fn launch_values_of(
        &self,
        row: &GameServerRow,
    ) -> Result<Vec<LaunchValue>, ApiError> {
        ConfigBuilder::new(Arc::clone(&self.secrets), 0)
            .launch_values(row)
            .await
    }

    async fn launch_kind_of(&self, row: &GameServerRow) -> Result<CommandKind, ApiError> {
        Self::launch_kind(row, self.launch_values_of(row).await?)
    }

    /// The prepared `launch_values_set` for `row`, to be stored in a transaction with the
    /// commands that follow it.
    pub(super) async fn launch_command(
        &self,
        actor: CommandActor,
        row: &GameServerRow,
    ) -> Result<PreparedCommand, ApiError> {
        let kind = self.launch_kind_of(row).await?;
        Ok(self
            .commands()
            .prepare(NewCommand::new(row.host_id.clone(), kind, actor))?)
    }

    /// The hash of the launch values `row` should have on its host, as Woven reports it for the
    /// set it holds. It is derived from the passwords: compare it with
    /// [`gw_protocol::launch::hashes_match`], never log or store it.
    pub(super) async fn launch_hash(&self, row: &GameServerRow) -> Result<String, ApiError> {
        let values = ConfigBuilder::new(Arc::clone(&self.secrets), 0)
            .launch_values(row)
            .await?;
        Ok(launch_values_hash(
            values
                .iter()
                .map(|v| (v.name.as_str(), v.value.expose().as_str())),
        ))
    }

    /// Queue the current launch values of `row` for its host. Best effort: a server whose
    /// files are not on the host yet has nothing to push (the next start does it), and a
    /// failure is logged without values and shows up at the next start.
    pub(super) async fn push_launch_values(&self, authz: &Authz, row: &GameServerRow) {
        self.push_launch_values_as(CommandActor::of(authz), row)
            .await;
    }

    /// [`Self::push_launch_values`] on behalf of `actor`.
    pub(super) async fn push_launch_values_as(&self, actor: CommandActor, row: &GameServerRow) {
        let queued = async {
            let fresh = self.find(&row.id).await?;
            if !Self::has_files(&fresh) {
                return Ok(());
            }
            // Values such as ports belong to configuration files the host does not get either.
            if self
                .host_state(&fresh)
                .await
                .is_ok_and(|state| state.update_needed())
            {
                return Ok(());
            }
            let kind = self.launch_kind_of(&fresh).await?;
            self.commands()
                .enqueue(NewCommand::new(fresh.host_id.clone(), kind, actor))
                .await?;
            Ok::<(), ApiError>(())
        }
        .await;
        if let Err(error) = queued {
            tracing::warn!(%error, server = %row.id, "the launch values are not pushed");
        }
    }
}
