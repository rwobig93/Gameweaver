//! Windows service hosting. One of the `gw-common` modules that may use FFI, alongside `dpapi`.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::time::Duration;

use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

const SERVICE_NAME: &str = "gw-probe";

define_windows_service!(ffi_service_main, service_main);

/// Runs the service dispatcher; blocks until the service stops.
pub fn run() -> Result<(), windows_service::Error> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
}

fn service_main(_arguments: Vec<OsString>) {
    let _ = run_service();
}

fn run_service() -> Result<(), windows_service::Error> {
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let handler = move |control| match control {
        ServiceControl::Stop => {
            let _ = stop_tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status_handle = service_control_handler::register(SERVICE_NAME, handler)?;
    let status = |state, accept| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    };
    status_handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP))?;
    let _ = stop_rx.recv();
    status_handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()))
}
