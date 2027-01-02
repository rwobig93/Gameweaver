//! systemd integration: `Type=notify` readiness and the `service` subcommands, which delegate to
//! `systemctl` because the package owns the unit file.

use std::process::Command;

use anyhow::{Context, bail};
use sd_notify::NotifyState;
use tokio_util::sync::CancellationToken;

use super::{Phase, RunContext, SYSTEMD_UNIT, ServiceHost, StatusSink, Woven};
use crate::cli::ServiceAction;

/// Reports readiness and stopping to systemd; a no-op outside a `Type=notify` unit.
#[derive(Debug, Default)]
pub struct NotifySink;

impl StatusSink for NotifySink {
    fn report(&self, phase: Phase) {
        let states: &[NotifyState] = match phase {
            Phase::StartPending => &[NotifyState::Status("starting")],
            Phase::Running => &[NotifyState::Ready, NotifyState::Status("running")],
            Phase::StopPending => &[NotifyState::Stopping, NotifyState::Status("stopping")],
            Phase::Stopped { .. } => return,
        };
        if let Err(error) = sd_notify::notify(states) {
            tracing::warn!(%error, "cannot notify systemd");
        }
    }
}

/// Run under systemd: SIGTERM stops Woven.
pub fn run(context: RunContext) -> anyhow::Result<()> {
    let woven = Woven::new(context.paths, context.config, context.principal)?.with_native_runtime();
    ServiceHost::new(CancellationToken::new(), true).run(woven, &NotifySink)
}

/// The `service` subcommands.
pub fn manage(action: ServiceAction) -> anyhow::Result<()> {
    let verb = match action {
        ServiceAction::Install
        | ServiceAction::Uninstall
        | ServiceAction::Prepare
        | ServiceAction::PrepareUpdates => bail!(
            "on Linux the package installs and removes {SYSTEMD_UNIT}; use your package manager"
        ),
        ServiceAction::Start => "start",
        ServiceAction::Stop => "stop",
        ServiceAction::Status => "status",
    };
    let mut command = Command::new("systemctl");
    if action == ServiceAction::Status {
        command.arg("--no-pager");
    }
    let status = command
        .arg(verb)
        .arg(SYSTEMD_UNIT)
        .status()
        .context("cannot run systemctl")?;
    if !status.success() {
        bail!("systemctl {verb} {SYSTEMD_UNIT} failed: {status}");
    }
    Ok(())
}
