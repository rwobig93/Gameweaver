//! Windows service dispatcher and control handler registration.
//!
//! This is an FFI module: `define_windows_service!` expands to the `extern "system"` service
//! entry point the SCM calls and to `unsafe` parsing of its raw arguments. The rest of the crate
//! uses the safe functions below and stays free of `unsafe`.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::sync::OnceLock;

use windows_service::service::ServiceControl;
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::{define_windows_service, service_dispatcher};

/// The safe service main function the generated entry point forwards to.
static ENTRY: OnceLock<fn(Vec<OsString>)> = OnceLock::new();

define_windows_service!(ffi_service_main, forward_service_main);

fn forward_service_main(arguments: Vec<OsString>) {
    if let Some(entry) = ENTRY.get() {
        entry(arguments);
    }
}

/// Connect this process to the SCM as service `name` and run `entry` as its service main
/// function. Blocks until the service has stopped. Fails with error 1063 when the process was
/// not started by the SCM.
pub fn run_dispatcher(name: &str, entry: fn(Vec<OsString>)) -> windows_service::Result<()> {
    // The first entry wins; a process hosts one service.
    let _ = ENTRY.set(entry);
    service_dispatcher::start(name, ffi_service_main)
}

/// Register the control handler for service `name`. `on_stop` runs on the dispatcher thread for
/// stop requests, `on_host_shutdown` for the pre-shutdown notice (and a late shutdown
/// notice); both must return quickly.
pub fn register_stop_handler(
    name: &str,
    on_stop: impl Fn() + Send + 'static,
    on_host_shutdown: impl Fn() + Send + 'static,
) -> windows_service::Result<ServiceStatusHandle> {
    service_control_handler::register(name, move |control| match control {
        ServiceControl::Stop => {
            on_stop();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Preshutdown | ServiceControl::Shutdown => {
            on_host_shutdown();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })
}
