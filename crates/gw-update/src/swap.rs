//! Binary swap primitives for the privileged update helper only; the service processes never
//! call them because they cannot write their own binaries.
//!
//! Linux renames the current binary to `<bin>.previous` and the new one into place. Windows
//! renames the running exe to `<stem>.previous.exe`, which Windows allows while it runs, and
//! then moves the new exe in. [`rollback`] restores the `.previous` file, and also repairs a
//! swap interrupted between its two renames (target missing, previous present).

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Why a swap or rollback failed.
#[derive(Debug, thiserror::Error)]
pub enum SwapError {
    /// The path is missing or not a regular file (links are refused).
    #[error("{} is not a regular file", .0.display())]
    NotAFile(PathBuf),
    /// The path has no file name.
    #[error("{} has no file name", .0.display())]
    NoFileName(PathBuf),
    /// No previous binary to roll back to.
    #[error("there is no previous binary at {}", .0.display())]
    NoPrevious(PathBuf),
    /// A rename or removal failed; the original layout was restored where possible.
    #[error("swapping {} failed: {source}", path.display())]
    Io {
        /// Path being changed.
        path: PathBuf,
        /// Cause.
        #[source]
        source: io::Error,
    },
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> SwapError + '_ {
    move |source| SwapError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Where [`swap`] keeps the replaced binary: `<bin>.previous`, or `<stem>.previous.exe` for
/// an `.exe`.
pub fn previous_path(target: &Path) -> Result<PathBuf, SwapError> {
    sibling(target, "previous")
}

/// Where [`rollback`] moves the binary it replaces before deleting it.
fn failed_path(target: &Path) -> Result<PathBuf, SwapError> {
    sibling(target, "failed")
}

fn sibling(target: &Path, tag: &str) -> Result<PathBuf, SwapError> {
    let name = target
        .file_name()
        .ok_or_else(|| SwapError::NoFileName(target.to_path_buf()))?;
    let is_exe = target
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    let mut new_name = OsString::new();
    if is_exe {
        let stem = target
            .file_stem()
            .ok_or_else(|| SwapError::NoFileName(target.to_path_buf()))?;
        new_name.push(stem);
        new_name.push(format!(".{tag}.exe"));
    } else {
        new_name.push(name);
        new_name.push(format!(".{tag}"));
    }
    Ok(target.with_file_name(new_name))
}

fn is_regular_file(path: &Path) -> Result<bool, SwapError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_file()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_err(path)(e)),
    }
}

fn remove_if_file(path: &Path) -> Result<(), SwapError> {
    if is_regular_file(path)? {
        fs::remove_file(path).map_err(io_err(path))?;
    } else if fs::symlink_metadata(path).is_ok() {
        return Err(SwapError::NotAFile(path.to_path_buf()));
    }
    Ok(())
}

/// Replaces `target` with `new_binary`, keeping the old one at [`previous_path`]. A stale
/// previous binary is replaced. `new_binary` should sit on the same file system (the staging
/// dir); on Unix it takes the target's permission bits.
pub fn swap(target: &Path, new_binary: &Path) -> Result<(), SwapError> {
    if !is_regular_file(target)? {
        return Err(SwapError::NotAFile(target.to_path_buf()));
    }
    if !is_regular_file(new_binary)? {
        return Err(SwapError::NotAFile(new_binary.to_path_buf()));
    }
    let previous = previous_path(target)?;
    remove_if_file(&previous)?;
    copy_permissions(target, new_binary)?;
    rename(target, &previous).map_err(io_err(target))?;
    if let Err(e) = rename(new_binary, target) {
        // Put the original back so the install is never left without its binary.
        let _ = rename(&previous, target);
        return Err(io_err(target)(e));
    }
    sync_dir(target)
}

/// Restores the binary kept by [`swap`]. The binary it replaces is moved aside and deleted
/// when possible (a running exe on Windows is left as `<stem>.failed.exe`).
pub fn rollback(target: &Path) -> Result<(), SwapError> {
    let previous = previous_path(target)?;
    if !is_regular_file(&previous)? {
        return Err(SwapError::NoPrevious(previous));
    }
    if !is_regular_file(target)? {
        if fs::symlink_metadata(target).is_ok() {
            return Err(SwapError::NotAFile(target.to_path_buf()));
        }
        rename(&previous, target).map_err(io_err(target))?;
        return sync_dir(target);
    }
    let failed = failed_path(target)?;
    remove_if_file(&failed)?;
    rename(target, &failed).map_err(io_err(target))?;
    if let Err(e) = rename(&previous, target) {
        let _ = rename(&failed, target);
        return Err(io_err(target)(e));
    }
    let _ = fs::remove_file(&failed);
    sync_dir(target)
}

/// `fs::rename`, retried on Windows while another process holds the file open without delete
/// sharing: virus scanners and the loader briefly do that with freshly written executables.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let mut delay = std::time::Duration::from_millis(50);
        for _ in 0..8 {
            match fs::rename(from, to) {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) =>
                {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(std::time::Duration::from_secs(1));
                }
                result => return result,
            }
        }
    }
    fs::rename(from, to)
}

#[cfg(unix)]
fn copy_permissions(from: &Path, to: &Path) -> Result<(), SwapError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(from)
        .map_err(io_err(from))?
        .permissions()
        .mode()
        & 0o777;
    fs::set_permissions(to, fs::Permissions::from_mode(mode)).map_err(io_err(to))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // Same signature as the Unix version.
fn copy_permissions(_from: &Path, _to: &Path) -> Result<(), SwapError> {
    Ok(())
}

/// Makes the renames durable before the caller restarts anything.
#[cfg(unix)]
fn sync_dir(target: &Path) -> Result<(), SwapError> {
    let dir = target.parent().unwrap_or(Path::new("."));
    fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io_err(dir))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // Same signature as the Unix version.
fn sync_dir(_target: &Path) -> Result<(), SwapError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_names() {
        assert_eq!(
            previous_path(Path::new("/opt/gw/bin/gw-server")).unwrap(),
            Path::new("/opt/gw/bin/gw-server.previous")
        );
        assert_eq!(
            previous_path(Path::new("C:/gw/gw-woven.exe")).unwrap(),
            Path::new("C:/gw/gw-woven.previous.exe")
        );
        assert_eq!(
            failed_path(Path::new("C:/gw/gw-woven.EXE")).unwrap(),
            Path::new("C:/gw/gw-woven.failed.exe")
        );
    }
}
