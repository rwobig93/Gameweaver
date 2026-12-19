//! File identity, link counts and owners read from open handles.
//!
//! Every check here works on a handle that is already open, so the answer describes the object
//! that will be read or deleted rather than whatever a path points at a moment later. On Unix
//! the data comes from `fstat`; on Windows from the FFI calls in `fs_meta_windows`.

use std::fmt;
use std::fs::File;
use std::io;

/// What a directory entry is, without following links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A real directory (not a link to one).
    Dir,
    /// A symbolic link, or on Windows any reparse point (junction, symlink, mount point, ...).
    Link,
    /// Anything else: FIFO, socket or device.
    Other,
}

/// Facts about an open handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandleInfo {
    /// Kind of the object behind the handle.
    pub kind: EntryKind,
    /// Number of hard links (directory entries) naming the object.
    pub links: u64,
    /// Size in bytes.
    pub len: u64,
    /// Device (Unix) or volume serial (Windows) and inode or file index; equal ids mean the
    /// same object.
    pub id: (u64, u64),
}

/// Owner of a file: a uid on Unix, a SID on Windows.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct FileOwner(OwnerRepr);

#[cfg(unix)]
type OwnerRepr = u32;
#[cfg(windows)]
type OwnerRepr = String;

/// A SID string that is not in `S-1-...` form.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a SID in S-1-... form")]
pub struct InvalidSid(pub String);

impl FileOwner {
    /// The owner with user id `uid`.
    #[cfg(unix)]
    pub fn from_uid(uid: u32) -> Self {
        Self(uid)
    }

    /// The user id.
    #[cfg(unix)]
    pub fn uid(&self) -> u32 {
        self.0
    }

    /// The owner with the SID `sid` in string form (`S-1-5-21-...`), compared case-insensitively.
    #[cfg(windows)]
    pub fn from_sid(sid: &str) -> Result<Self, InvalidSid> {
        let upper = sid.to_ascii_uppercase();
        let mut parts = upper.split('-');
        let well_formed = parts.next() == Some("S")
            && parts.next() == Some("1")
            && upper.split('-').count() >= 3
            && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !well_formed {
            return Err(InvalidSid(sid.to_owned()));
        }
        Ok(Self(upper))
    }

    /// The SID in string form.
    #[cfg(windows)]
    pub fn sid(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for FileOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileOwner({self})")
    }
}

impl fmt::Display for FileOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(unix)]
        return write!(f, "uid {}", self.0);
        #[cfg(windows)]
        return f.write_str(&self.0);
    }
}

/// Facts about the object behind `file`.
pub fn handle_info(file: &File) -> io::Result<HandleInfo> {
    imp::handle_info(file)
}

/// Owner of the object behind `file`.
pub fn owner(file: &File) -> io::Result<FileOwner> {
    imp::owner(file)
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::MetadataExt;

    use super::{EntryKind, FileOwner, HandleInfo};

    pub(super) fn handle_info(file: &File) -> io::Result<HandleInfo> {
        let meta = file.metadata()?;
        let file_type = meta.file_type();
        let kind = if file_type.is_symlink() {
            EntryKind::Link
        } else if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Ok(HandleInfo {
            kind,
            links: meta.nlink(),
            len: meta.len(),
            id: (meta.dev(), meta.ino()),
        })
    }

    pub(super) fn owner(file: &File) -> io::Result<FileOwner> {
        Ok(FileOwner(file.metadata()?.uid()))
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };

    use super::{EntryKind, FileOwner, HandleInfo};
    use crate::fs_meta_windows;

    pub(super) fn handle_info(file: &File) -> io::Result<HandleInfo> {
        let info = fs_meta_windows::by_handle(file)?;
        // Any reparse point counts as a link: junctions and mount points redirect like
        // symlinks, and other tags are never expected inside a confined tree.
        let kind = if info.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            EntryKind::Link
        } else if info.attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        Ok(HandleInfo {
            kind,
            links: u64::from(info.links),
            len: info.size,
            id: (u64::from(info.volume), info.index),
        })
    }

    pub(super) fn owner(file: &File) -> io::Result<FileOwner> {
        let sid = fs_meta_windows::owner_sid(file)?;
        FileOwner::from_sid(&sid).map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn reports_kind_links_and_owner_of_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"abc").unwrap();
        let file = File::open(&path).unwrap();
        let info = handle_info(&file).unwrap();
        assert_eq!(info.kind, EntryKind::File);
        assert_eq!(info.links, 1);
        assert_eq!(info.len, 3);
        std::fs::hard_link(&path, dir.path().join("b.txt")).unwrap();
        assert_eq!(handle_info(&file).unwrap().links, 2);
        // The owner of a file this process created is stable across reads.
        assert_eq!(
            owner(&file).unwrap(),
            owner(&File::open(&path).unwrap()).unwrap()
        );
    }

    #[cfg(windows)]
    #[test]
    fn parses_sids() {
        assert_eq!(FileOwner::from_sid("s-1-5-18").unwrap().sid(), "S-1-5-18");
        for bad in ["", "S-1", "S-2-5", "S-1-5-", "S-1-5-x", "1-5-18"] {
            assert!(FileOwner::from_sid(bad).is_err(), "{bad:?}");
        }
    }
}
