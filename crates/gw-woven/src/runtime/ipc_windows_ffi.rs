//! Windows calls of the runtime IPC server: pipe instances with an explicit DACL, the pipe
//! client's process id, and a process's creation time.
//!
//! This is an FFI module. Each `unsafe` block makes one Win32 call on handles and buffers
//! this module owns for the duration of the call, and states why it is sound.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};
use windows_sys::Win32::Foundation::{FILETIME, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// A security descriptor from `ConvertStringSecurityDescriptorToSecurityDescriptorW`,
/// released with `LocalFree`.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the pointer came from the conversion call, which allocates with LocalAlloc,
        // and is freed exactly once here.
        unsafe {
            LocalFree(self.0.cast());
        }
    }
}

fn descriptor(sddl: &str) -> io::Result<Descriptor> {
    let wide: Vec<u16> = std::ffi::OsStr::new(sddl)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; `sd` is a live
    // out-parameter; the size out-parameter is optional and passed as null.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut sd,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Descriptor(sd))
}

/// Creates one instance of the byte-mode pipe `name` with the DACL in `sddl`, refusing
/// remote clients. With `first`, creation fails when any instance of the name already
/// exists (`FILE_FLAG_FIRST_PIPE_INSTANCE`), which is how a squatter is detected.
pub fn create_pipe_instance(name: &str, first: bool, sddl: &str) -> io::Result<NamedPipeServer> {
    let sd = descriptor(sddl)?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(io::Error::other)?,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: 0,
    };
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .pipe_mode(PipeMode::Byte);
    // SAFETY: `attributes` is a valid SECURITY_ATTRIBUTES whose descriptor (`sd`) stays alive
    // until after the call; tokio only reads it during CreateNamedPipeW.
    let server = unsafe {
        options.create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>())
    };
    drop(sd);
    server
}

/// The process id of the client connected to `server`.
pub fn client_pid(server: &NamedPipeServer) -> io::Result<u32> {
    let mut pid = 0_u32;
    // SAFETY: the handle belongs to `server`, which outlives the call; `pid` is a live
    // out-parameter.
    let ok = unsafe { GetNamedPipeClientProcessId(server.as_raw_handle().cast(), &raw mut pid) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// The creation time of process `pid` as a `FILETIME` value (100 ns since 1601).
pub fn process_created_at(pid: u32) -> io::Result<i64> {
    // SAFETY: plain value arguments; the returned handle is checked before use.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh process handle this function owns; the OwnedHandle closes it.
    let process = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the handle is live and holds query access; the four out-parameters are live,
    // correctly typed locals.
    let ok = unsafe {
        GetProcessTimes(
            process.as_raw_handle().cast(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let value = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    i64::try_from(value).map_err(io::Error::other)
}
