//! Hiding what is typed on the console, for the enrollment token prompt.
//!
//! This is an FFI module. Its two `unsafe` blocks read and set the mode of a console input
//! handle that the caller keeps open, and state why they are sound.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};

use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_ECHO_INPUT, GetConsoleMode, SetConsoleMode,
};

/// Console echo is off while this lives.
pub(super) struct HiddenInput<'a> {
    console: BorrowedHandle<'a>,
    saved: CONSOLE_MODE,
}

impl<'a> HiddenInput<'a> {
    /// Turn the echo of `console` off; an error when it is not a console.
    pub(super) fn new(console: BorrowedHandle<'a>) -> io::Result<Self> {
        let saved = mode(console)?;
        set_mode(console, saved & !ENABLE_ECHO_INPUT)?;
        Ok(Self { console, saved })
    }
}

impl Drop for HiddenInput<'_> {
    fn drop(&mut self) {
        let _ = set_mode(self.console, self.saved);
    }
}

fn mode(console: BorrowedHandle<'_>) -> io::Result<CONSOLE_MODE> {
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: the borrow keeps the handle open for the call, and `mode` is a valid place for
    // the one value the function writes. A handle that is not a console makes it fail.
    let ok = unsafe { GetConsoleMode(console.as_raw_handle(), &raw mut mode) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mode)
}

fn set_mode(console: BorrowedHandle<'_>, mode: CONSOLE_MODE) -> io::Result<()> {
    // SAFETY: the borrow keeps the handle open for the call; the mode is passed by value.
    let ok = unsafe { SetConsoleMode(console.as_raw_handle(), mode) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::windows::io::AsHandle;

    use super::*;

    #[test]
    fn a_file_is_not_a_console() {
        let file = tempfile::tempfile().unwrap();
        assert!(HiddenInput::new(file.as_handle()).is_err());
    }

    #[test]
    fn console_echo_is_turned_off_and_back_on() {
        // There is no console to open when the tests run without one.
        let Ok(console) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONIN$")
        else {
            return;
        };
        let before = mode(console.as_handle()).unwrap();
        let hidden = HiddenInput::new(console.as_handle()).unwrap();
        assert_eq!(mode(console.as_handle()).unwrap() & ENABLE_ECHO_INPUT, 0);
        drop(hidden);
        assert_eq!(mode(console.as_handle()).unwrap(), before);
    }
}
