//! Windows calls of the shim: the nested kill-on-close job, console control events, the
//! handles inherited from Woven, and the runtime pipe client.
//!
//! This is the shim's only FFI module. Each `unsafe` block makes one Win32 call (or adopts one
//! handle) and states why it is sound.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle, RawHandle};
use std::ptr;
use std::sync::OnceLock;

use tokio::net::windows::named_pipe::NamedPipeClient;
use windows_sys::Win32::Foundation::{
    GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_TYPE_PIPE, GetFileType, SECURITY_IDENTIFICATION,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use zeroize::Zeroizing;

/// Access the game user holds on Woven's pipe (read data, write data, read attributes,
/// synchronize). `GENERIC_WRITE` would include `FILE_CREATE_PIPE_INSTANCE`, which the pipe
/// DACL does not grant.
pub const PIPE_CLIENT_ACCESS: u32 = 0x0010_0083;

// The nested job of this process. Closing its handle would kill the shim itself, so it stays
// open until the process exits; the OS closes it then and kills what is left of the game tree.
static KILL_ON_CLOSE_JOB: OnceLock<OwnedHandle> = OnceLock::new();

/// Creates an unnamed job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and puts the shim in it,
/// nested inside Woven's per-server job. Processes the shim starts afterwards join it, so
/// when the shim exits or dies the last handle closes and Windows kills the game tree. The
/// handle is kept for the rest of the process; a second call does nothing.
pub fn kill_on_close_job_for_self() -> io::Result<()> {
    if KILL_ON_CLOSE_JOB.get().is_some() {
        return Ok(());
    }
    // SAFETY: null attributes and a null name create an unnamed, non-inheritable job; the
    // returned handle is checked before use.
    let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh job handle this function owns; the OwnedHandle closes it.
    let job = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
        .map_err(io::Error::other)?;
    // SAFETY: the job handle is live; `limits` is a correctly sized, initialised struct of the
    // class passed, and outlives the call.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle().cast(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast::<c_void>(),
            size,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the job handle is live and `GetCurrentProcess` returns a pseudo handle that is
    // always valid for the calling process.
    let ok = unsafe { AssignProcessToJobObject(job.as_raw_handle().cast(), GetCurrentProcess()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = KILL_ON_CLOSE_JOB.set(job);
    Ok(())
}

/// Sends `CTRL_BREAK_EVENT` to the process group `group` (a process started with
/// `CREATE_NEW_PROCESS_GROUP`; its pid is the group id). The caller must share the group's
/// console.
pub fn ctrl_break(group: u32) -> io::Result<()> {
    // SAFETY: plain value arguments; no memory is shared with the call.
    let ok = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, group) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn checked_handle(value: usize) -> io::Result<HANDLE> {
    let handle = value as HANDLE;
    let mut flags = 0_u32;
    // SAFETY: `GetHandleInformation` only reads the handle table entry; an invalid value
    // fails with an error instead of touching memory. `flags` is a live out-parameter.
    let ok = unsafe { GetHandleInformation(handle, &raw mut flags) };
    if ok == 0 {
        return Err(io::Error::other(format!(
            "inherited handle {value} is not valid: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(handle)
}

/// Reads the per-launch secret from the inherited pipe handle `value` (Woven wrote it and
/// closed its end) and closes the handle, so the game never inherits it.
pub fn read_inherited_secret(value: usize, max: usize) -> io::Result<Zeroizing<Vec<u8>>> {
    let handle = checked_handle(value)?;
    // SAFETY: the handle was validated above; `GetFileType` only queries it.
    if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
        return Err(io::Error::other(format!(
            "inherited handle {value} is not a pipe"
        )));
    }
    // SAFETY: Woven passed this handle to this process for the shim to own: it is valid
    // (checked above) and nothing else in the shim uses it, so the File may close it.
    let file = unsafe { File::from_raw_handle(handle as RawHandle) };
    let mut secret = Zeroizing::new(Vec::with_capacity(max));
    file.take(max as u64 + 1).read_to_end(&mut secret)?;
    Ok(secret)
}

/// Clears the inherit flag on Woven's per-server job handle `value` and returns it, so the
/// shim holds it open for its lifetime (a named job loses its name when its last handle
/// closes) without passing it to the game.
pub fn keep_inherited_job_handle(value: usize) -> io::Result<OwnedHandle> {
    let handle = checked_handle(value)?;
    // SAFETY: the handle was validated above; only its inherit flag changes.
    let ok = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Woven passed this handle for the shim to own and nothing else uses it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) })
}

/// Clears the inherit flag on this process's standard handles. Child processes started
/// afterwards inherit every inheritable handle, not only the stdio they are given, so without
/// this the game would also hold the shim's own stdio (and a process waiting for that pipe to
/// close would wait for the game). The children's stdio is unaffected: `std::process`
/// duplicates the handles it passes. Returns the first error; the other handles are still
/// tried.
pub fn stop_inheriting_std_handles() -> io::Result<()> {
    let handles = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    let mut result = Ok(());
    for raw in handles {
        let handle = raw as HANDLE;
        // A process without a console or redirection has null or invalid standard handles.
        if handle.is_null() || handle as isize == -1 {
            continue;
        }
        if let Err(error) = clear_inherit(handle)
            && result.is_ok()
        {
            result = Err(error);
        }
    }
    result
}

// `handle` must be a live handle of this process whose inherit flag nothing else relies on.
fn clear_inherit(handle: HANDLE) -> io::Result<()> {
    // SAFETY: per the contract above, only the handle's inherit flag changes; an invalid
    // value fails with an error instead of touching memory.
    let ok = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Opens Woven's runtime pipe with exactly [`PIPE_CLIENT_ACCESS`], overlapped, at the
/// identification impersonation level. Must run inside a Tokio runtime.
pub fn open_pipe_client(name: &str) -> io::Result<NamedPipeClient> {
    let file = OpenOptions::new()
        .access_mode(PIPE_CLIENT_ACCESS)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name)?;
    let raw = OwnedHandle::from(file).into_raw_handle();
    // SAFETY: `raw` is a pipe handle this function owns, opened with FILE_FLAG_OVERLAPPED as
    // tokio requires; ownership moves to the NamedPipeClient (on error tokio closes it).
    unsafe { NamedPipeClient::from_raw_handle(raw) }
}

/// An anonymous pipe holding `secret`, with an inheritable read end for the shim's
/// `--secret-handle` and the write end already closed. For launchers and tests; a real
/// launch limits inheritance to this handle with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`.
pub fn inheritable_secret_pipe(secret: &[u8]) -> io::Result<OwnedHandle> {
    let (reader, mut writer) = std::io::pipe()?;
    writer.write_all(secret)?;
    drop(writer);
    let handle = OwnedHandle::from(reader);
    // SAFETY: the handle belongs to `handle`, which outlives the call; only the inherit flag
    // changes.
    let ok = unsafe {
        SetHandleInformation(
            handle.as_raw_handle().cast(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inherits(handle: HANDLE) -> bool {
        let mut flags = 0_u32;
        // SAFETY: the handle is owned by the test and alive; `flags` is a live out-parameter.
        let ok = unsafe { GetHandleInformation(handle, &raw mut flags) };
        assert_ne!(ok, 0, "{}", io::Error::last_os_error());
        flags & HANDLE_FLAG_INHERIT != 0
    }

    #[test]
    fn clearing_the_inherit_flag_keeps_the_handle_usable() {
        let pipe = inheritable_secret_pipe(&[7; 32]).unwrap();
        let handle = pipe.as_raw_handle() as HANDLE;
        assert!(inherits(handle));
        clear_inherit(handle).unwrap();
        assert!(!inherits(handle));
        let mut read = File::from(pipe);
        let mut bytes = Vec::new();
        read.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, vec![7; 32]);
    }

    #[test]
    fn standard_handles_stop_being_inherited() {
        stop_inheriting_std_handles().unwrap();
        for raw in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
            let handle = raw as HANDLE;
            if !handle.is_null() && handle as isize != -1 {
                assert!(!inherits(handle));
            }
        }
    }
}
