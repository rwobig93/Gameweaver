//! Atomic file replacement inside a [`Confined`] root.
//!
//! Content goes to a temporary file in the target's directory, is flushed to disk, and is then
//! renamed over the target, so readers see either the old or the new file, never a partial
//! one. A process that dies before the rename leaves the old content untouched (plus a stray
//! `.gw-tmp-*` file).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};

use crate::fs_meta::EntryKind;
use crate::hash::{self, Digest, Hasher};
use crate::paths::{Confined, FsError};

/// Writes `bytes` to `rel` atomically. The parent directory must exist. An existing file keeps
/// its permissions (Unix mode bits, Windows read-only flag); a new file gets mode 0640 on
/// Unix. A link at `rel` is replaced by the new file, never written through.
pub fn write(confined: &Confined, rel: &str, bytes: &[u8]) -> Result<(), FsError> {
    let mut file = AtomicFile::create(confined, rel)?;
    file.write_all(bytes)
        .map_err(|e| FsError::io(&file.rel, e))?;
    file.commit()
}

/// A file being written to a temporary name, moved over its target by [`commit`]. Dropping it
/// without committing deletes the temporary file and leaves the target untouched.
///
/// [`commit`]: AtomicFile::commit
#[derive(Debug)]
pub struct AtomicFile {
    dir: Dir,
    rel: String,
    name: String,
    temp_name: String,
    file: Option<File>,
    verify: Option<(Hasher, Digest)>,
    #[cfg(windows)]
    readonly: bool,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl AtomicFile {
    /// Starts an atomic write of `rel`.
    pub fn create(confined: &Confined, rel: &str) -> Result<Self, FsError> {
        Self::start(confined, rel, None)
    }

    /// Starts an atomic write of `rel` whose content must hash to `expected`; [`commit`]
    /// refuses anything else with [`FsError::HashMismatch`] and the target is never touched.
    ///
    /// [`commit`]: AtomicFile::commit
    pub fn create_verified(
        confined: &Confined,
        rel: &str,
        expected: Digest,
    ) -> Result<Self, FsError> {
        Self::start(confined, rel, Some(expected))
    }

    fn start(confined: &Confined, rel: &str, expected: Option<Digest>) -> Result<Self, FsError> {
        let (dir, name, rel) = confined.open_parent(rel)?;
        let existing = existing_permissions(&dir, &name).map_err(|e| FsError::io(&rel, e))?;
        if existing == Existing::Dir {
            return Err(FsError::IsDirectory { path: rel });
        }
        let mut attempt = 0;
        let (file, temp_name) = loop {
            let temp_name = temp_name();
            match open_temp(&dir, &temp_name) {
                Ok(file) => break (file, temp_name),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 8 => {
                    attempt += 1;
                }
                Err(e) => return Err(FsError::io(&rel, e)),
            }
        };
        let mut this = Self {
            dir,
            rel,
            name,
            temp_name,
            file: Some(file),
            verify: expected.map(|d| (Hasher::new(d.algorithm()), d)),
            #[cfg(windows)]
            readonly: false,
        };
        this.apply_permissions(existing)
            .map_err(|e| FsError::io(&this.rel, e))?;
        Ok(this)
    }

    #[cfg(unix)]
    fn apply_permissions(&mut self, existing: Existing) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = match existing {
            // Keep the permission bits only; set-id and sticky bits are never carried over.
            Existing::File(mode) => mode & 0o777,
            Existing::None | Existing::Dir => crate::paths::confined_new_file_mode(),
        };
        if let Some(file) = &self.file {
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    #[cfg(windows)]
    #[allow(clippy::unnecessary_wraps)] // Same signature as the Unix version.
    fn apply_permissions(&mut self, existing: Existing) -> io::Result<()> {
        self.readonly = existing == Existing::File(true);
        Ok(())
    }

    /// The validated relative target path.
    pub fn rel(&self) -> &str {
        &self.rel
    }

    /// Drops the execute bits the new file would keep from the file it replaces, so content
    /// from an untrusted source never becomes executable (Unix; does nothing on Windows).
    pub fn clear_exec_bits(&mut self) -> Result<(), FsError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let rel = self.rel.clone();
            let file = self.file_mut().map_err(|e| FsError::io(&rel, e))?;
            let mode = file
                .metadata()
                .map_err(|e| FsError::io(&rel, e))?
                .permissions()
                .mode();
            file.set_permissions(std::fs::Permissions::from_mode(mode & 0o666))
                .map_err(|e| FsError::io(&rel, e))?;
        }
        Ok(())
    }

    /// Flushes the content to disk, checks the digest if one was given, and renames the
    /// temporary file over the target.
    pub fn commit(mut self) -> Result<(), FsError> {
        let rel = self.rel.clone();
        let Some(file) = self.file.take() else {
            return Err(FsError::io(
                &rel,
                io::Error::other("atomic file already closed"),
            ));
        };
        if let Some((hasher, expected)) = self.verify.take()
            && let Err(source) = hash::check(&expected, hasher.finalize())
        {
            drop(file);
            self.discard();
            return Err(FsError::HashMismatch { path: rel, source });
        }
        let result = self.finish(&file);
        drop(file);
        if result.is_err() {
            self.discard();
        }
        result.map_err(|e| FsError::io(&rel, e))
    }

    fn finish(&mut self, file: &File) -> io::Result<()> {
        file.sync_all()?;
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags};
            crate::paths::rename_entry(
                &self.dir,
                OsStr::new(&self.temp_name),
                &self.dir,
                OsStr::new(&self.name),
                true,
            )?;
            // Persist the rename itself. The confined handle may be an O_PATH descriptor, which
            // cannot be fsynced, so reopen the directory itself for reading.
            let dir_fd = rustix::fs::openat(
                &self.dir,
                ".",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            rustix::fs::fsync(&dir_fd)?;
        }
        #[cfg(windows)]
        {
            if self.readonly {
                let mut perms = file.metadata()?.permissions();
                perms.set_readonly(true);
                file.set_permissions(perms)?;
            }
            // The handle was opened with DELETE access, so the content just written is
            // exactly what is renamed into place.
            crate::paths::rename_open(file, &self.dir, OsStr::new(&self.name), true)?;
        }
        self.temp_name.clear();
        Ok(())
    }

    /// Deletes the temporary file, if any.
    fn discard(&mut self) {
        self.file = None;
        if !self.temp_name.is_empty() {
            let _ = crate::paths::delete_entry(&self.dir, OsStr::new(&self.temp_name), |info| {
                info.kind == EntryKind::File
            });
            self.temp_name.clear();
        }
    }

    fn file_mut(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("atomic file already closed"))
    }
}

impl Write for AtomicFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file_mut()?.write(buf)?;
        if let Some((hasher, _)) = &mut self.verify {
            hasher.update(&buf[..n]);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file_mut()?.flush()
    }
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        self.discard();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Existing {
    None,
    Dir,
    /// Unix mode bits.
    #[cfg(unix)]
    File(u32),
    /// Windows read-only flag.
    #[cfg(windows)]
    File(bool),
}

fn existing_permissions(dir: &Dir, name: &str) -> io::Result<Existing> {
    let meta = match dir.symlink_metadata(name) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Existing::None),
        Err(e) => return Err(e),
    };
    let file_type = meta.file_type();
    if file_type.is_dir() {
        return Ok(Existing::Dir);
    }
    if !file_type.is_file() {
        // A link or special file is replaced with a fresh file, never inherited from.
        return Ok(Existing::None);
    }
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt;
        Ok(Existing::File(meta.permissions().mode()))
    }
    #[cfg(windows)]
    {
        Ok(Existing::File(meta.permissions().readonly()))
    }
}

fn temp_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".gw-tmp-{}-{n}-{nanos}", std::process::id())
}

fn open_temp(dir: &Dir, name: &str) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    cap_std::fs::OpenOptionsExt::mode(&mut opts, crate::paths::confined_new_file_mode());
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt;
        use windows_sys::Win32::Foundation::GENERIC_WRITE;
        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES};
        // DELETE lets the commit rename this very handle into place.
        opts.access_mode(GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES);
    }
    dir.open_with(name, &opts).map(cap_std::fs::File::into_std)
}
