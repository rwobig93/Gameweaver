//! Read-only access to the component's spool dir, the only directory the helper shares with
//! the service account.
//!
//! The helper never creates, writes, renames or deletes anything here. Opening never follows
//! a link the service could have planted:
//!
//! - Linux: each path component is opened with `openat` from `/` down. While every directory
//!   so far is root-owned and not group- or world-writable, links may be followed (only root
//!   can place them); from the first directory anyone else can write, every component is
//!   opened with `O_DIRECTORY | O_NOFOLLOW`. Every directory must be owned by root or the
//!   component's account, and the spool dir itself by the component's account.
//! - Windows: each prefix of the path is opened with `FILE_FLAG_OPEN_REPARSE_POINT` and
//!   rejected if it is a reparse point (junction, symlink, mount point). The handles are held
//!   without `FILE_SHARE_DELETE`, so no directory in the chain can be renamed or replaced
//!   while the helper reads.
//!
//! Files are opened handle-relative through a cap-std `Dir` without following links and must
//! be regular files with one link, owned by the expected account and below a size limit.

use std::fs::File;
use std::io;
use std::path::{Component as PathComponent, Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};
use gw_common::fs_meta::{self, EntryKind, FileOwner};

/// Default largest spool file the helper reads.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

/// Who may own what along the spool path.
#[derive(Debug, Clone)]
pub struct SpoolPolicy {
    /// The component's account: owner of the spool dir (Linux) and of the files in it.
    pub component_owner: FileOwner,
    /// Owners whose directories form the trusted part of the chain (root on Linux).
    pub system_owners: Vec<FileOwner>,
    /// Other owners accepted for spool files (SYSTEM and Administrators on Windows, whose
    /// files a local user cannot plant).
    pub extra_file_owners: Vec<FileOwner>,
    /// Largest file read.
    pub max_file_bytes: u64,
}

/// Why the spool or a file in it was refused.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    /// The configured path is not absolute or has `.` or `..` components.
    #[error("the spool path {} is not a plain absolute path", .0.display())]
    BadPath(PathBuf),
    /// A directory on the path is a link (or reparse point) where none may be.
    #[error("{} is a link; the spool is refused", .0.display())]
    Link(PathBuf),
    /// A directory on the path is owned by an unexpected account.
    #[error("{} is owned by an unexpected account; the spool is refused", .0.display())]
    ForeignOwner(PathBuf),
    /// A spool file name is not a plain file name.
    #[error("`{0}` is not a plain file name")]
    InvalidName(String),
    /// A spool file failed a trust check.
    #[error("the spool file {name} is refused: {reason}")]
    Untrusted {
        /// File name.
        name: String,
        /// Check that failed.
        reason: &'static str,
    },
    /// The spool dir does not exist.
    #[error("the spool {} does not exist", .0.display())]
    Missing(PathBuf),
    /// Any other I/O failure.
    #[error("reading the spool failed at {}: {source}", path.display())]
    Io {
        /// Path being opened.
        path: PathBuf,
        /// Cause.
        #[source]
        source: io::Error,
    },
}

/// An open spool dir.
#[derive(Debug)]
pub struct SpoolDir {
    path: PathBuf,
    dir: Dir,
    policy: SpoolPolicy,
    // Ancestor handles opened without delete sharing pin the chain on Windows.
    #[cfg(windows)]
    _pins: Vec<File>,
}

impl SpoolDir {
    /// Opens the spool at the absolute `path` under `policy`.
    pub fn open(path: &Path, policy: &SpoolPolicy) -> Result<Self, SpoolError> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, PathComponent::CurDir | PathComponent::ParentDir))
        {
            return Err(SpoolError::BadPath(path.to_path_buf()));
        }
        imp::open(path, policy)
    }

    /// The path it was opened with.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens `name` for reading after the trust checks, or `None` when it does not exist.
    /// Read the returned handle, never the path.
    pub fn open_untrusted(&self, name: &str) -> Result<Option<File>, SpoolError> {
        if !is_plain_name(name) {
            return Err(SpoolError::InvalidName(name.to_owned()));
        }
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            // A planted FIFO must not block the helper.
            let nonblock = rustix::fs::OFlags::NONBLOCK.bits();
            options.custom_flags(i32::try_from(nonblock).unwrap_or(0));
        }
        let file = match self.dir.open_with(name, &options) {
            Ok(file) => file.into_std(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(match self.dir.symlink_metadata(name) {
                    Ok(meta) if meta.file_type().is_symlink() => Self::untrusted(name, "a link"),
                    _ => SpoolError::Io {
                        path: self.path.join(name),
                        source: e,
                    },
                });
            }
        };
        let info = fs_meta::handle_info(&file).map_err(|source| SpoolError::Io {
            path: self.path.join(name),
            source,
        })?;
        match info.kind {
            EntryKind::File => {}
            EntryKind::Link => return Err(Self::untrusted(name, "a link")),
            EntryKind::Dir | EntryKind::Other => {
                return Err(Self::untrusted(name, "not a regular file"));
            }
        }
        if info.links != 1 {
            return Err(Self::untrusted(name, "a hard link"));
        }
        let owner = fs_meta::owner(&file).map_err(|source| SpoolError::Io {
            path: self.path.join(name),
            source,
        })?;
        if owner != self.policy.component_owner && !self.policy.extra_file_owners.contains(&owner) {
            return Err(Self::untrusted(name, "owned by another account"));
        }
        if info.len > self.policy.max_file_bytes {
            return Err(Self::untrusted(name, "larger than allowed"));
        }
        Ok(Some(file))
    }

    fn untrusted(name: &str, reason: &'static str) -> SpoolError {
        SpoolError::Untrusted {
            name: name.to_owned(),
            reason,
        }
    }
}

/// A single file name: `[A-Za-z0-9._+-]`, not starting or ending with a dot, at most 255
/// bytes.
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
}

#[cfg(unix)]
mod imp {
    use std::path::{Component as PathComponent, Path, PathBuf};

    use cap_std::fs::Dir;
    use gw_common::fs_meta::FileOwner;
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;

    use super::{SpoolDir, SpoolError, SpoolPolicy};

    pub(super) fn open(path: &Path, policy: &SpoolPolicy) -> Result<SpoolDir, SpoolError> {
        let io = |at: &Path, e: Errno| SpoolError::Io {
            path: at.to_path_buf(),
            source: e.into(),
        };
        let base = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let mut at = PathBuf::from("/");
        let mut fd = rustix::fs::open("/", base, Mode::empty()).map_err(|e| io(&at, e))?;
        let mut trusted = is_trusted(&fd, policy).map_err(|e| io(&at, e))?;
        let mut owner_uid = None;
        for part in path.components() {
            let PathComponent::Normal(name) = part else {
                continue;
            };
            at.push(name);
            let flags = if trusted {
                base
            } else {
                base | OFlags::NOFOLLOW
            };
            let next = match rustix::fs::openat(&fd, name, flags, Mode::empty()) {
                Ok(next) => next,
                Err(Errno::LOOP | Errno::NOTDIR) => return Err(SpoolError::Link(at)),
                Err(Errno::NOENT) => return Err(SpoolError::Missing(at)),
                Err(e) => return Err(io(&at, e)),
            };
            let stat = rustix::fs::fstat(&next).map_err(|e| io(&at, e))?;
            let owner = FileOwner::from_uid(stat.st_uid);
            if owner != policy.component_owner && !policy.system_owners.contains(&owner) {
                return Err(SpoolError::ForeignOwner(at));
            }
            trusted = trusted && is_trusted(&next, policy).map_err(|e| io(&at, e))?;
            owner_uid = Some(owner);
            fd = next;
        }
        if owner_uid.as_ref() != Some(&policy.component_owner) {
            return Err(SpoolError::ForeignOwner(at));
        }
        Ok(SpoolDir {
            path: path.to_path_buf(),
            dir: Dir::from_std_file(std::fs::File::from(fd)),
            policy: policy.clone(),
        })
    }

    /// Root-owned (a system owner) and not writable by group or others.
    fn is_trusted(fd: &rustix::fd::OwnedFd, policy: &SpoolPolicy) -> Result<bool, Errno> {
        let stat = rustix::fs::fstat(fd)?;
        let owner = FileOwner::from_uid(stat.st_uid);
        Ok(policy.system_owners.contains(&owner) && stat.st_mode & 0o022 == 0)
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component as PathComponent, Path, PathBuf};

    use cap_std::fs::Dir;

    use super::{SpoolDir, SpoolError, SpoolPolicy};

    const FILE_LIST_DIRECTORY: u32 = 0x0001;
    const FILE_TRAVERSE: u32 = 0x0020;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const READ_CONTROL: u32 = 0x0002_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    pub(crate) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    pub(super) fn open(path: &Path, policy: &SpoolPolicy) -> Result<SpoolDir, SpoolError> {
        let mut at = PathBuf::new();
        let mut pins = Vec::new();
        for part in path.components() {
            at.push(part);
            if !matches!(part, PathComponent::Normal(_)) {
                continue;
            }
            pins.push(open_dir_no_reparse(&at)?);
        }
        let last = pins
            .pop()
            .ok_or_else(|| SpoolError::BadPath(path.to_path_buf()))?;
        Ok(SpoolDir {
            path: path.to_path_buf(),
            dir: Dir::from_std_file(last),
            policy: policy.clone(),
            _pins: pins,
        })
    }

    /// Opens the directory itself, never a reparse point's target, without delete sharing.
    pub(crate) fn open_dir_no_reparse(at: &Path) -> Result<File, SpoolError> {
        let file = OpenOptions::new()
            .access_mode(
                FILE_LIST_DIRECTORY
                    | FILE_TRAVERSE
                    | FILE_READ_ATTRIBUTES
                    | READ_CONTROL
                    | SYNCHRONIZE,
            )
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(at)
            .map_err(|source| match source.kind() {
                io::ErrorKind::NotFound => SpoolError::Missing(at.to_path_buf()),
                _ => SpoolError::Io {
                    path: at.to_path_buf(),
                    source,
                },
            })?;
        let meta = file.metadata().map_err(|source| SpoolError::Io {
            path: at.to_path_buf(),
            source,
        })?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_dir() {
            return Err(SpoolError::Link(at.to_path_buf()));
        }
        Ok(file)
    }
}

#[cfg(windows)]
pub(crate) use imp::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_only() {
        for ok in ["update-request.json", "gw-server_1.3.0+b1.tar.gz", "a"] {
            assert!(is_plain_name(ok), "{ok}");
        }
        for bad in [
            "", ".hidden", "trail.", "a/b", "a\\b", "..", "c:x", "a b", "ü",
        ] {
            assert!(!is_plain_name(bad), "{bad}");
        }
        assert!(!is_plain_name(&"a".repeat(256)));
    }
}
