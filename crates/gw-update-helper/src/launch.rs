//! Starting the helper from the component's own account, through the narrow grant the
//! installers set up: on Linux `systemctl start` of exactly `gameweaver-update@<component>`
//! (the polkit rule allows only that verb on that unit for that account); on Windows
//! `StartService` on `GameweaverUpdate<Component>` (its DACL grants start to the component's
//! service SID). Nothing is passed: the helper reads the request from the spool.
//!
//! This module runs unprivileged inside the server or Woven, never inside the helper.

use crate::platform::PlatformError;
use crate::request::HelperComponent;

/// The helper's systemd unit instance for `component`.
pub fn helper_unit(component: HelperComponent) -> String {
    format!("gameweaver-update@{}.service", component.as_str())
}

/// Starts the helper for `component` without waiting for it to finish: the helper stops the
/// component itself, so the caller must not block on it.
pub fn start(component: HelperComponent) -> Result<(), PlatformError> {
    imp::start(component)
}

/// Whether the helper for `component` is running (starting or active).
pub fn is_running(component: HelperComponent) -> Result<bool, PlatformError> {
    imp::is_running(component)
}

#[cfg(unix)]
mod imp {
    use std::time::Duration;

    use super::helper_unit;
    use crate::platform::{PlatformError, output_bounded, run_bounded};
    use crate::request::HelperComponent;

    const SYSTEMCTL: &str = "/usr/bin/systemctl";
    const TIMEOUT: Duration = Duration::from_secs(30);

    fn systemctl() -> std::process::Command {
        let mut command = std::process::Command::new(SYSTEMCTL);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C");
        command
    }

    pub(super) fn start(component: HelperComponent) -> Result<(), PlatformError> {
        let mut command = systemctl();
        command
            .args(["start", "--no-block", "--no-ask-password"])
            .arg(helper_unit(component));
        run_bounded(command, TIMEOUT, "systemctl start")
    }

    pub(super) fn is_running(component: HelperComponent) -> Result<bool, PlatformError> {
        let mut command = systemctl();
        command
            .args(["show", "--property=ActiveState", "--value"])
            .arg(helper_unit(component));
        let state = output_bounded(command, TIMEOUT, "systemctl show")?;
        Ok(matches!(
            state.trim(),
            "active" | "activating" | "reloading" | "deactivating"
        ))
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;

    use windows_service::service::{ServiceAccess, ServiceState};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    use crate::platform::PlatformError;
    use crate::request::HelperComponent;

    fn service(
        component: HelperComponent,
        access: ServiceAccess,
    ) -> Result<windows_service::service::Service, PlatformError> {
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|e| PlatformError::new(format!("cannot open the service manager: {e}")))?
            .open_service(component.helper_service(), access)
            .map_err(|e| {
                PlatformError::new(format!("cannot open {}: {e}", component.helper_service()))
            })
    }

    fn state(service: &windows_service::service::Service) -> Result<ServiceState, PlatformError> {
        service
            .query_status()
            .map(|s| s.current_state)
            .map_err(|e| PlatformError::new(e.to_string()))
    }

    pub(super) fn start(component: HelperComponent) -> Result<(), PlatformError> {
        let service = service(
            component,
            ServiceAccess::START | ServiceAccess::QUERY_STATUS,
        )?;
        if matches!(
            state(&service)?,
            ServiceState::Running | ServiceState::StartPending
        ) {
            return Ok(());
        }
        service
            .start::<&OsStr>(&[])
            .map_err(|e| PlatformError::new(format!("cannot start the update helper: {e}")))
    }

    pub(super) fn is_running(component: HelperComponent) -> Result<bool, PlatformError> {
        let service = service(component, ServiceAccess::QUERY_STATUS)?;
        Ok(!matches!(state(&service)?, ServiceState::Stopped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_match_the_polkit_rules() {
        assert_eq!(
            helper_unit(HelperComponent::Server),
            "gameweaver-update@server.service"
        );
        assert_eq!(
            helper_unit(HelperComponent::Woven),
            "gameweaver-update@woven.service"
        );
    }
}
