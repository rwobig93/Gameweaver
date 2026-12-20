//! Windows service hosting. One of the `gw-common` modules that may use FFI, alongside `acl`.
//!
//! `define_windows_service!` expands to the `extern "system"` entry point the SCM calls and to
//! `unsafe` parsing of its raw arguments; callers use the safe functions below.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::sync::OnceLock;
use std::time::Duration;

use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::{define_windows_service, service_dispatcher};

const SERVICE_NAME: &str = "gw-probe";

/// The safe service main function the generated entry point forwards to.
static ENTRY: OnceLock<fn(Vec<OsString>)> = OnceLock::new();

define_windows_service!(ffi_service_main, forward_service_main);

fn forward_service_main(arguments: Vec<OsString>) {
    if let Some(entry) = ENTRY.get() {
        entry(arguments);
    }
}

/// Runs the probe service dispatcher; blocks until the service stops.
pub fn run() -> Result<(), windows_service::Error> {
    run_dispatcher(SERVICE_NAME, probe_main)
}

/// Connects this process to the SCM as service `name` and runs `entry` as its service main
/// function. Blocks until the service has stopped. Fails with error 1063 when the process was
/// not started by the SCM. A process hosts one service, so the first `entry` wins.
pub fn run_dispatcher(name: &str, entry: fn(Vec<OsString>)) -> windows_service::Result<()> {
    let _ = ENTRY.set(entry);
    service_dispatcher::start(name, ffi_service_main)
}

/// Registers the control handler for service `name`. `on_stop` runs on the dispatcher thread
/// for stop and shutdown requests and must return quickly.
pub fn register_stop_handler(
    name: &str,
    on_stop: impl Fn() + Send + 'static,
) -> windows_service::Result<ServiceStatusHandle> {
    service_control_handler::register(name, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            on_stop();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })
}

/// A plain own-process status with no checkpoint, for services without pending phases.
pub fn simple_status(
    state: ServiceState,
    accept: ServiceControlAccept,
    exit_code: ServiceExitCode,
) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    }
}

fn probe_main(_arguments: Vec<OsString>) {
    let _ = run_probe();
}

fn run_probe() -> Result<(), windows_service::Error> {
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let status_handle = register_stop_handler(SERVICE_NAME, move || {
        let _ = stop_tx.send(());
    })?;
    let ok = ServiceExitCode::Win32(0);
    status_handle.set_service_status(simple_status(
        ServiceState::Running,
        ServiceControlAccept::STOP,
        ok,
    ))?;
    let _ = stop_rx.recv();
    status_handle.set_service_status(simple_status(
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        ok,
    ))
}
