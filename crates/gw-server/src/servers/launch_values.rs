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
use semver::Version;
use uuid::Uuid;

use super::config::ConfigBuilder;
use super::service::ServerService;
use crate::catalog::collection::satisfies;
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::woven::commands::{CommandActor, NewCommand, PreparedCommand};

/// The launch value that a Woven before [`TOKEN_WOVEN`] does not know. It drops the whole message
/// with it, so the start behind it waits until the command expires.
const GAME_TOKEN: &str = "game_token";
const TOKEN_WOVEN: Version = Version::new(0, 3, 0);

/// Whether a Woven of this version knows a token. One without a readable version does not.
fn knows_token(woven_version: &str) -> bool {
    Version::parse(woven_version).is_ok_and(|own| satisfies(&own, &TOKEN_WOVEN))
}

/// Takes the token out of `values` for a Woven that does not know it.
fn drop_unknown(values: &mut Vec<LaunchValue>, woven_version: &str) {
    if !knows_token(woven_version) {
        values.retain(|value| value.name != GAME_TOKEN);
    }
}

/// Takes the launch values out of `kind` that the connected Woven does not know. It can be older
/// than the one the command was queued for.
pub(crate) fn drop_unknown_values(kind: &mut CommandKind, woven_version: &str) {
    match kind {
        CommandKind::LaunchValuesSet { values, .. } => drop_unknown(values, woven_version),
        CommandKind::ServerStart { profile, .. } | CommandKind::ServerRestart { profile, .. } => {
            if let Some(profile) = profile {
                drop_unknown(&mut profile.values, woven_version);
            }
        }
        _ => {}
    }
}

impl ServerService {
    fn launch_kind(row: &GameServerRow, values: Vec<LaunchValue>) -> Result<CommandKind, ApiError> {
        Ok(CommandKind::LaunchValuesSet {
            server_id: Uuid::parse_str(&row.id).map_err(ApiError::internal)?,
            values,
        })
    }

    /// The values `row` is launched with now, as far as the Woven of its host knows them.
    pub(super) async fn launch_values_of(
        &self,
        row: &GameServerRow,
    ) -> Result<Vec<LaunchValue>, ApiError> {
        let mut values = ConfigBuilder::new(Arc::clone(&self.secrets), 0)
            .launch_values(row)
            .await?;
        drop_unknown(&mut values, &self.host(&row.host_id).await?.woven_version);
        Ok(values)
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
        let values = self.launch_values_of(row).await?;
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
                .is_ok_and(|state| state.is_held())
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
