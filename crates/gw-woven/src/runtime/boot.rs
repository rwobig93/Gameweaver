//! Brings up the native runtime at Woven start: isolation checks and host warnings, the
//! runtime endpoint, the shim event sink and the [`NativeRuntime`] over the isolation
//! launcher.

use std::sync::Arc;

use gw_protocol::envelope::Body;
use gw_protocol::event::{Event, LogLevel};
use gw_protocol::inventory::{HostWarning, WARNING_ISOLATION_NONE, WARNING_OWNERSHIP_DRIFT};
use gw_protocol::limits::Validate;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::host::IsolatedHost;
use super::ipc_auth::OsPeerLookup;
use super::ipc_server::{IpcServerConfig, RuntimeIpc};
use super::isolation::{IsolationConfig, IsolationLauncher, IsolationMode, check_drift};
use super::launch_values::StoredLaunchValues;
use super::native::{NativeConfig, NativeParts, NativeRuntime};
use super::state::Observed;
use super::supervisor::Supervisor;
use crate::config::WovenConfig;
use crate::paths::WovenPaths;
use crate::state::{Outbox, OutboxClass, StateStore, unix_now};

/// The running native runtime and what serves it.
#[derive(Debug)]
pub struct RuntimeStack {
    /// The runtime.
    pub runtime: Arc<NativeRuntime>,
    /// The shim event sink; console output is read from its feed.
    pub supervisor: Arc<Supervisor>,
    /// The runtime endpoint; ends when the token given to [`start`] is cancelled, after the
    /// console capture wrote what the endpoint delivered.
    pub ipc: JoinHandle<()>,
    /// Console input, RCON and the capture's outbox.
    pub console: crate::console::Console,
}

/// Checks isolation, reports host warnings and starts serving shims until `ipc_stop`.
/// Fails when game servers cannot run safely on this host; Woven then runs without a
/// runtime and leaves running game servers alone.
pub async fn start(
    paths: &WovenPaths,
    config: &WovenConfig,
    state: &StateStore,
    ipc_stop: CancellationToken,
) -> Result<RuntimeStack, String> {
    let isolation = IsolationConfig::from_woven(paths, config);
    let mut standing = Vec::new();
    if let Some(warning) = isolation.mode.host_warning() {
        host_warning(&state.outbox, None, warning.to_owned()).await;
        standing.push(HostWarning {
            kind: WARNING_ISOLATION_NONE.to_owned(),
            message: warning.to_owned(),
        });
    }
    for finding in check_drift(&isolation) {
        let message = format!("isolation drift: {finding}");
        host_warning(&state.outbox, None, message.clone()).await;
        standing.push(HostWarning {
            kind: WARNING_OWNERSHIP_DRIFT.to_owned(),
            message,
        });
    }
    crate::inventory::set_standing_warnings(standing);
    let mode = isolation.mode;
    let launcher = IsolationLauncher::new(isolation)
        .map_err(|e| format!("game servers cannot run on this host: {e}"))?;

    let mut ipc_config = IpcServerConfig::platform_default();
    if mode == IsolationMode::Dedicated {
        let account = super::isolation::GameAccount::lookup().map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            super::isolation::prepare_runtime_dir(
                std::path::Path::new(super::isolation::LINUX_RUNTIME_DIR),
                account.gid,
            )
            .map_err(|e| format!("cannot prepare the runtime directory: {e}"))?;
            ipc_config.socket_group = Some(account.gid);
        }
        #[cfg(windows)]
        {
            ipc_config.game_sid = Some(account.sid().to_owned());
        }
    }
    let endpoint = ipc_config.endpoint.clone();

    let observed = Observed::default();
    let supervisor = Arc::new(Supervisor::new(observed.clone(), state.clone()));
    let ipc = RuntimeIpc::bind(
        ipc_config,
        state.runtime.clone(),
        Arc::new(OsPeerLookup),
        Arc::clone(&supervisor) as Arc<dyn super::ipc_server::ShimEventSink>,
    )
    .map_err(|e| e.to_string())?;
    let handle = ipc.handle();
    let host = IsolatedHost::new(launcher, state.runtime.clone()).map_err(|e| e.to_string())?;
    let console_link = (handle.clone(), observed.clone());
    let mut parts = NativeParts::new(
        state.clone(),
        Arc::new(host),
        Arc::new(handle),
        observed,
        NativeConfig::new(endpoint, config.runtime.interpreters.clone()),
    );
    parts.values = Arc::new(StoredLaunchValues::new(state));
    let (console, capture) = crate::console::Console::start(
        state,
        console_link.0,
        console_link.1,
        Arc::clone(&parts.values),
        supervisor.console_feed(),
    );
    parts.rcon = Some(console.rcon_stop());
    let runtime = NativeRuntime::new(parts);
    let ipc = tokio::spawn(ipc.serve(ipc_stop));
    let ipc = capture.after(ipc);
    Ok(RuntimeStack {
        runtime: Arc::new(runtime),
        supervisor,
        ipc,
        console,
    })
}

/// Logs `message` and queues it as a host warning for the server.
pub async fn host_warning(outbox: &Outbox, server_id: Option<Uuid>, message: String) {
    tracing::warn!(server = ?server_id, "{message}");
    let event = Event::Log {
        level: LogLevel::Warn,
        message,
        server_id,
    };
    if event.validate().is_err() {
        return;
    }
    let Ok(json) = serde_json::to_string(&Body::Event(event)) else {
        return;
    };
    if let Err(error) = outbox.push(OutboxClass::Event, &json, unix_now()).await {
        tracing::warn!(%error, "cannot queue a host warning");
    }
}
