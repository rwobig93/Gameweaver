//! OS specifics of running the game: its process group, graceful signal, kill and exit status.

use std::io;
use std::process::ExitStatus;

use tokio::process::{Child, Command};

use crate::spec::StopSignal;

/// Puts the game in its own process group, so the graceful signal reaches its whole group and
/// never the shim: `setpgid(0, 0)` on Linux, `CREATE_NEW_PROCESS_GROUP` on Windows.
pub fn own_process_group(command: &mut Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
}

/// The graceful stop signal: `signal` to the game's process group on Linux,
/// `CTRL_BREAK_EVENT` to it on Windows.
pub fn graceful_signal(game_pid: u32, signal: StopSignal) -> io::Result<()> {
    #[cfg(unix)]
    {
        let signal = match signal {
            StopSignal::Sigterm => rustix::process::Signal::TERM,
            StopSignal::Sigint => rustix::process::Signal::INT,
        };
        let pid =
            rustix::process::Pid::from_raw(i32::try_from(game_pid).map_err(io::Error::other)?)
                .ok_or_else(|| io::Error::other("game pid is zero"))?;
        rustix::process::kill_process_group(pid, signal).map_err(io::Error::from)
    }
    #[cfg(windows)]
    {
        let _ = signal;
        crate::ffi_windows::ctrl_break(game_pid)
    }
}

/// Kills the game at once: SIGKILL to its process group on Linux, `TerminateProcess` on
/// Windows (the rest of the tree dies with the shim's kill-on-close job).
pub fn kill_game(child: &mut Child) -> io::Result<()> {
    #[cfg(unix)]
    {
        if let Some(pid) = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            match rustix::process::kill_process_group(pid, rustix::process::Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        child.start_kill()
    }
}

/// Exit code and terminating signal of `status`.
pub fn exit_parts(status: ExitStatus) -> (Option<i32>, Option<i32>) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        (status.code(), status.signal())
    }
    #[cfg(windows)]
    {
        (status.code(), None)
    }
}
