//! The launch values a server pushes to its host: ports, name, passwords and the licence flag.
//!
//! Woven stores them sealed and starts the game from them, so a restart by its reconciler after
//! a crash or a host reboot needs no connection to the server. They are queued as a
//! `launch_values_set` command before every start and restart, and again after a change to
//! what they hold (name, licence, a password, the ports). The command carries the complete set,
//! so a value that is gone is removed on the host.

use std::sync::Arc;

use gw_db::repo::game_servers::GameServerRow;
use gw_protocol::command::CommandKind;
use uuid::Uuid;

use super::config::ConfigBuilder;
use super::service::ServerService;
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::woven::commands::{CommandActor, NewCommand, PreparedCommand};

impl ServerService {
    fn launch_kind(
        row: &GameServerRow,
        values: Vec<gw_protocol::launch::LaunchValue>,
    ) -> Result<CommandKind, ApiError> {
        Ok(CommandKind::LaunchValuesSet {
            server_id: Uuid::parse_str(&row.id).map_err(ApiError::internal)?,
            values,
        })
    }

    async fn launch_kind_of(&self, row: &GameServerRow) -> Result<CommandKind, ApiError> {
        let values = ConfigBuilder::new(Arc::clone(&self.secrets), 0)
            .launch_values(row)
            .await?;
        Self::launch_kind(row, values)
    }

    /// The prepared `launch_values_set` for `row`, to be stored in a transaction with the
    /// commands that follow it.
    pub(super) async fn launch_command(
        &self,
        authz: &Authz,
        row: &GameServerRow,
    ) -> Result<PreparedCommand, ApiError> {
        let kind = self.launch_kind_of(row).await?;
        Ok(self.commands().prepare(NewCommand::new(
            row.host_id.clone(),
            kind,
            CommandActor::of(authz),
        ))?)
    }

    /// Queue the current launch values of `row` for its host. Best effort: a server whose
    /// files are not on the host yet has nothing to push (the next start does it), and a
    /// failure is logged without values and shows up at the next start.
    pub(super) async fn push_launch_values(&self, authz: &Authz, row: &GameServerRow) {
        let queued = async {
            let fresh = self.find(&row.id).await?;
            if !Self::has_files(&fresh) {
                return Ok(());
            }
            let kind = self.launch_kind_of(&fresh).await?;
            self.commands()
                .enqueue(NewCommand::new(
                    fresh.host_id.clone(),
                    kind,
                    CommandActor::of(authz),
                ))
                .await?;
            Ok::<(), ApiError>(())
        }
        .await;
        if let Err(error) = queued {
            tracing::warn!(%error, server = %row.id, "the launch values are not pushed");
        }
    }
}
