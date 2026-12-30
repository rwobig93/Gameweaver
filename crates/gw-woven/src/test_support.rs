//! Helpers that several unit tests share.
#![allow(clippy::unwrap_used)]

use std::path::Path;

/// Creates a directory link (a symlink on Unix, a junction on Windows, which needs no
/// privilege).
pub(crate) fn dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd.exe")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
    }
}

/// Makes a named pipe, as a game can in its own folder. Nobody holds its other end, so a
/// blocking open of it never returns.
#[cfg(unix)]
pub(crate) fn fifo(path: &std::path::Path) {
    let (kind, mode) = (rustix::fs::FileType::Fifo, rustix::fs::Mode::RUSR);
    rustix::fs::mknodat(rustix::fs::CWD, path, kind, mode, 0).unwrap();
}
