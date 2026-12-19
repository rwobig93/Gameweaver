//! Background processing mode for the backup task.
//!
//! This is an FFI module. The one `unsafe` block calls one Win32 function on the pseudo
//! handle of the current process and states why it is sound.
#![allow(unsafe_code)]

use std::io;

use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
};

/// Lower the CPU, IO and memory priority of this process for the rest of its life.
pub(super) fn enter_background_mode() -> io::Result<()> {
    // SAFETY: `GetCurrentProcess` returns a pseudo handle that is always valid for the calling
    // process and needs no closing; `SetPriorityClass` only reads its two arguments.
    let ok = unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
