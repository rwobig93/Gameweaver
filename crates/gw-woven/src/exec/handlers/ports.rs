//! `launch_values_set` and `port_status`.
//!
//! `launch_values_set` replaces the sealed launch values of a server (ports, name, passwords,
//! limits). They take effect at the next start; a running server is not touched.
//! `port_status` reports, for each port the stored values name for the game definition's
//! roles, whether something on this host holds it, read from the host socket tables.

use futures_util::future::BoxFuture;
use gw_protocol::command::CommandKind;
use gw_protocol::event::ResultData;

use super::start_profile::StartProfiles;
use super::{CommandContext, Handler, HandlerResult};
use crate::exec::{CommandError, codes};
use crate::runtime::launch;
use crate::runtime::launch_values::{LaunchValueStore, StoredValues};
use crate::runtime::port_check;
use crate::runtime::readiness::SocketTable;

/// The `launch_values_set` handler.
#[derive(Debug, Default, Clone, Copy)]
pub struct LaunchValuesSet;

/// The `port_status` handler.
#[derive(Debug, Default, Clone, Copy)]
pub struct PortStatus;

fn wrong_kind() -> CommandError {
    CommandError::new(codes::UNSUPPORTED_COMMAND, "not a ports command")
}

impl Handler for LaunchValuesSet {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        Box::pin(async move {
            let CommandKind::LaunchValuesSet { server_id, values } = kind else {
                return Err(wrong_kind());
            };
            let id = server_id.to_string();
            // The executor only runs commands of managed servers; a record deleted since is
            // not given values that nothing would ever remove.
            if ctx
                .state()
                .servers
                .get(&id)
                .await
                .map_err(|e| CommandError::state(&e))?
                .is_none()
            {
                return Err(CommandError::new(
                    codes::UNKNOWN_SERVER,
                    format!("server {id} is not managed by this host"),
                ));
            }
            StartProfiles::new(ctx.state()).finish(&id).await?;
            LaunchValueStore::new(ctx.state())
                .put(&id, &StoredValues::from_wire(&values))
                .await
                .map_err(|e| CommandError::state(&e))?;
            Ok(None)
        })
    }
}

impl Handler for PortStatus {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        Box::pin(async move {
            let CommandKind::PortStatus { server_id } = kind else {
                return Err(wrong_kind());
            };
            let id = server_id.to_string();
            let record = ctx
                .state()
                .servers
                .get(&id)
                .await
                .map_err(|e| CommandError::state(&e))?
                .ok_or_else(|| {
                    CommandError::new(
                        codes::UNKNOWN_SERVER,
                        format!("server {id} is not managed by this host"),
                    )
                })?;
            let definition = launch::definition(&record)
                .map_err(|e| CommandError::new(codes::RUNTIME_FAILED, e.to_string()))?;
            let stored = LaunchValueStore::new(ctx.state())
                .get(&id)
                .await
                .map_err(|e| CommandError::state(&e))?;
            let ports = match stored {
                Some(stored) => {
                    let values = stored
                        .launch_values(&record.install_dir)
                        .map_err(|e| CommandError::new(codes::RUNTIME_FAILED, e))?;
                    let needs = port_check::needs(&definition, &values);
                    tokio::task::spawn_blocking(move || port_check::status(&SocketTable, &needs))
                        .await
                        .map_err(|_| {
                            CommandError::new(codes::WOVEN_TASK_CRASHED, "port check failed")
                        })?
                }
                None => Vec::new(),
            };
            Ok(Some(ResultData::PortStatus { ports }))
        })
    }
}
