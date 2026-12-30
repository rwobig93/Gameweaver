//! `gw-woven steam-task`: the program of `gw-steam@.service` (Linux), running as
//! `gameweaver-steam` with its connection to Woven as stdin and stdout.
//!
//! It reads one [`SteamTaskRequest`] line, makes sure the login's home holds `SteamCMD`
//! (unpacking the archive Woven verified), runs `steamcmd.sh +runscript <file>` from the home
//! with `HOME` set to it, relays Woven's bytes to `SteamCMD`'s stdin and sends its output back
//! as [`SteamFrame`]s. When Woven closes the connection the run is killed. After `SteamCMD`
//! ends, the Steam client libraries that came with it are published for Woven
//! ([`super::client`]) and files it created in the install directory get group read and write, so the game
//! account can use them through the shared group, then the exit status is sent.
//!
//! The program, its arguments and its environment are fixed here; Woven only names a home
//! and a runscript, both checked against strict patterns.

use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use gw_common::archive::{self, ArchiveKind, ExtractOptions};
use gw_common::paths::Confined;
use rustix::fs::{FileType, Mode, OFlags};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::layout::SteamLayout;
use crate::runtime::isolation::{
    LINUX_STEAM_ROOT, MAX_STEAM_FRAME, MAX_STEAM_REQUEST, SteamFrame, SteamTaskRequest, TaskExit,
};

/// Entries the mode hand-over visits at most.
const MAX_HANDOVER_ENTRIES: usize = 500_000;
/// How long output is drained after `SteamCMD` exits.
const DRAIN: Duration = Duration::from_secs(5);

/// Entry point of `gw-woven steam-task`: serves the connection on stdin and stdout.
pub fn main() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let fd = io::stdin().as_fd().try_clone_to_owned()?;
    runtime.block_on(async move {
        let socket = std::os::unix::net::UnixStream::from(fd);
        serve(socket, Path::new(LINUX_STEAM_ROOT)).await
    })
}

/// Serves one connection: request, run, frames. `root` is the `SteamCMD` root.
pub async fn serve(socket: std::os::unix::net::UnixStream, root: &Path) -> anyhow::Result<()> {
    // The request is read with blocking calls, off the runtime thread.
    let (socket, request) = tokio::task::spawn_blocking(move || {
        let request = read_request(socket.as_fd());
        (socket, request)
    })
    .await?;
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            let mut stream = socket;
            let _ =
                io::Write::write_all(&mut stream, &SteamFrame::Failed(error.to_string()).encode());
            return Err(error.into());
        }
    };
    socket.set_nonblocking(true)?;
    let mut stream = tokio::net::UnixStream::from_std(socket)?;
    match run(&request, root, &mut stream).await {
        Ok(exit) => {
            stream.write_all(&SteamFrame::Exit(exit).encode()).await?;
        }
        Err(RunError::Closed) => {}
        Err(RunError::Failed(message)) => {
            stream
                .write_all(&SteamFrame::Failed(message).encode())
                .await?;
        }
    }
    let _ = stream.shutdown().await;
    Ok(())
}

// Reads the request line a byte at a time, so nothing meant for `SteamCMD`'s stdin is
// consumed.
fn read_request(fd: std::os::fd::BorrowedFd<'_>) -> io::Result<SteamTaskRequest> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        let n = rustix::io::read(fd, &mut byte)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the connection closed before the request",
            ));
        }
        if byte[0] == b'\n' {
            break;
        }
        if line.len() >= MAX_STEAM_REQUEST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the request is too long",
            ));
        }
        line.push(byte[0]);
    }
    SteamTaskRequest::decode(&line)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

#[derive(Debug)]
enum RunError {
    // Woven closed the connection; nobody to report to.
    Closed,
    Failed(String),
}

async fn run(
    request: &SteamTaskRequest,
    root: &Path,
    stream: &mut tokio::net::UnixStream,
) -> Result<TaskExit, RunError> {
    let home = request.home_dir(root);
    let program = home.join(SteamLayout::PROGRAM);
    ensure_home(root, &request.home).map_err(RunError::Failed)?;
    let mut child = tokio::process::Command::new(&program)
        .arg("+runscript")
        .arg(request.runscript_path(root))
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| RunError::Failed(format!("start {}: {e}", program.display())))?;
    let pgid = child.id();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(16);
    for output in [
        child
            .stdout
            .take()
            .map(|s| Box::pin(s) as std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>>),
        child
            .stderr
            .take()
            .map(|s| Box::pin(s) as std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut output = output;
            let mut chunk = vec![0_u8; MAX_STEAM_FRAME.min(16 * 1024)];
            while let Ok(n) = output.read(&mut chunk).await {
                if n == 0 || tx.send(chunk[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut stdin = child.stdin.take();
    let (mut reader, mut writer) = stream.split();
    let mut incoming = vec![0_u8; 1024];
    let status = loop {
        tokio::select! {
            read = reader.read(&mut incoming) => match read {
                Ok(0) | Err(_) => {
                    kill_group(pgid);
                    return Err(RunError::Closed);
                }
                Ok(n) => {
                    if let Some(input) = stdin.as_mut()
                        && (input.write_all(&incoming[..n]).await.is_err() || input.flush().await.is_err())
                    {
                        stdin = None;
                    }
                }
            },
            output = rx.recv() => {
                if let Some(bytes) = output
                    && writer.write_all(&SteamFrame::Output(bytes).encode()).await.is_err()
                {
                    kill_group(pgid);
                    return Err(RunError::Closed);
                }
            }
            status = child.wait() => break status,
        }
    };
    kill_group(pgid);
    let drained = tokio::time::timeout(DRAIN, async {
        while let Some(bytes) = rx.recv().await {
            if writer
                .write_all(&SteamFrame::Output(bytes).encode())
                .await
                .is_err()
            {
                return Err(RunError::Closed);
            }
        }
        Ok(())
    })
    .await;
    if let Ok(Err(closed)) = drained {
        return Err(closed);
    }
    let status = status.map_err(|e| RunError::Failed(format!("wait for SteamCMD: {e}")))?;
    if status.success() {
        let (root, name) = (root.to_path_buf(), request.home.clone());
        let published = move || super::client::publish(&root, &name);
        if let Ok(Err(error)) = tokio::task::spawn_blocking(published).await {
            let message =
                format!("\nGameweaver: could not publish the Steam client library: {error}\n");
            let _ = writer
                .write_all(&SteamFrame::Output(message.into_bytes()).encode())
                .await;
        }
    }
    if let Some(dir) = &request.install_dir {
        let dir = dir.clone();
        if let Ok(Err(error)) = tokio::task::spawn_blocking(move || hand_over(&dir)).await {
            let message =
                format!("\nGameweaver: could not open new files to the game group: {error}\n");
            let _ = writer
                .write_all(&SteamFrame::Output(message.into_bytes()).encode())
                .await;
        }
    }
    Ok(TaskExit {
        code: status.code(),
        signal: status.signal(),
    })
}

fn kill_group(pgid: Option<u32>) {
    if let Some(pid) = pgid
        .and_then(|p| i32::try_from(p).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

/// Makes sure the home `name` below `root` holds `SteamCMD`: a missing home is unpacked from
/// the archive in `<root>/steamcmd` and made private (0700).
pub fn ensure_home(root: &Path, name: &str) -> Result<(), String> {
    let home = root.join(name);
    if home.join(SteamLayout::PROGRAM).is_file() {
        return Ok(());
    }
    let confined =
        Confined::open_root(root).map_err(|e| format!("open {}: {e}", root.display()))?;
    if confined.kind(name).map_err(|e| e.to_string())?.is_some() {
        return Err(format!(
            "{} exists without {}; remove it so it is unpacked again",
            home.display(),
            SteamLayout::PROGRAM
        ));
    }
    let archive_path = root.join("steamcmd").join(SteamLayout::ARCHIVE);
    let archive = std::fs::File::open(&archive_path).map_err(|e| {
        format!(
            "{} is missing ({e}); Woven downloads it before the first run",
            archive_path.display()
        )
    })?;
    archive::extract(
        archive,
        ArchiveKind::TarGz,
        &confined,
        name,
        &ExtractOptions::default(),
    )
    .map_err(|e| format!("unpack SteamCMD into {}: {e}", home.display()))?;
    std::fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .map_err(|e| format!("secure {}: {e}", home.display()))?;
    Ok(())
}

/// Gives every regular file below `dir` that this account owns group read and write and no
/// access for others, without following links; the set-group-id server directories already
/// gave it the group `gameweaver-game`. Directories are left alone: the unit's `UMask=0007`
/// creates them group-writable, and `RestrictSUIDSGID=` forbids a mode change that keeps
/// their set-group-id bit.
pub fn hand_over(dir: &Path) -> io::Result<()> {
    let me = rustix::process::geteuid().as_raw();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = rustix::fs::open(dir, flags, Mode::empty())?;
    let mut stack: Vec<OwnedFd> = vec![root];
    let mut visited = 0_usize;
    while let Some(fd) = stack.pop() {
        for entry in rustix::fs::Dir::read_from(&fd)? {
            visited += 1;
            if visited > MAX_HANDOVER_ENTRIES {
                return Err(io::Error::other(format!(
                    "stopped after {MAX_HANDOVER_ENTRIES} entries"
                )));
            }
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            // Entries of other accounts the walk cannot open are left alone.
            let Ok(stat) = rustix::fs::statat(&fd, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
            else {
                continue;
            };
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => {
                    if let Ok(sub) = rustix::fs::openat(&fd, name, flags, Mode::empty()) {
                        stack.push(sub);
                    }
                }
                FileType::RegularFile if stat.st_uid == me => {
                    if let Ok(file) = rustix::fs::openat(
                        &fd,
                        name,
                        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                        Mode::empty(),
                    ) {
                        fix_mode(&file, me)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

// Checked again on the open file: the entry may have been swapped since the walk saw it.
fn fix_mode(fd: &OwnedFd, me: u32) -> io::Result<()> {
    let stat = rustix::fs::fstat(fd)?;
    if stat.st_uid != me || FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Ok(());
    }
    let mode = stat.st_mode & 0o7777;
    // Group read and write, group execute where the owner has it, nothing for others.
    let execute = if mode & 0o100 == 0 { 0 } else { 0o010 };
    let wanted = (mode & 0o777 | 0o060 | execute) & !0o007;
    if wanted != mode {
        rustix::fs::fchmod(fd, Mode::from_raw_mode(wanted))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "relay/tests.rs"]
mod tests;
