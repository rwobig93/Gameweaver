//! Relative path validation and confined file access.
//!
//! [`validate_relative`] is the single rule for every path that comes from a definition, a
//! request or an archive. With the `fs` feature, [`Confined`] performs all file operations
//! inside one root directory through `cap-std`, so neither `..`, absolute paths, symlinks nor
//! Windows junctions can reach outside the root.

use crate::text;

/// Maximum relative path length in bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// Maximum number of path components.
pub const MAX_PATH_DEPTH: usize = 64;

/// A path rule violation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The path is empty.
    #[error("path is empty")]
    Empty,
    /// Longer than [`MAX_PATH_BYTES`] or deeper than [`MAX_PATH_DEPTH`].
    #[error("path is too long or too deep")]
    TooLong,
    /// Absolute, rooted, drive-relative, UNC or device path.
    #[error("path must be relative")]
    NotRelative,
    /// A `..` component.
    #[error("path must not contain `..`")]
    ParentComponent,
    /// An empty or `.` component.
    #[error("path has an empty or `.` component")]
    EmptyComponent,
    /// A character not allowed in portable file names (including `:` for streams).
    #[error("path contains the forbidden character {0:?}")]
    ForbiddenChar(char),
    /// A Windows reserved device name such as `CON` or `COM1`.
    #[error("path uses the reserved device name `{0}`")]
    ReservedName(String),
    /// A component ending in a dot or space.
    #[error("path component ends with a dot or space")]
    TrailingDotOrSpace,
}

/// Validates a relative path inside a root and returns it normalized to `/` separators.
///
/// The same rules apply on every OS, so a path accepted on a Linux host is also safe on a
/// Windows host. Rejects empty, absolute, drive, UNC and `\\?\` paths, `..`, `.` and empty
/// components, `:` (alternate data streams), control and Windows-forbidden characters,
/// reserved device names with any extension, trailing dots or spaces, and paths over
/// [`MAX_PATH_BYTES`] or [`MAX_PATH_DEPTH`]. Both `/` and `\` separate components.
pub fn validate_relative(path: &str) -> Result<String, PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(PathError::TooLong);
    }
    if path.starts_with(['/', '\\']) {
        return Err(PathError::NotRelative);
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(PathError::NotRelative);
    }
    let mut parts = Vec::new();
    for part in path.split(['/', '\\']) {
        validate_component(part)?;
        parts.push(part);
    }
    if parts.len() > MAX_PATH_DEPTH {
        return Err(PathError::TooLong);
    }
    Ok(parts.join("/"))
}

fn validate_component(part: &str) -> Result<(), PathError> {
    match part {
        "" | "." => return Err(PathError::EmptyComponent),
        ".." => return Err(PathError::ParentComponent),
        _ => {}
    }
    // Non-ASCII names are allowed (game files use them); only characters that hide or reorder
    // text, break lines or imitate a separator, dot or colon are refused.
    if let Some(ch) = part.chars().find(|&c| {
        c.is_control()
            || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')
            || text::is_format_char(c)
            || text::is_unicode_line_break(c)
            || text::is_path_lookalike(c)
    }) {
        return Err(PathError::ForbiddenChar(ch));
    }
    // Windows strips trailing dots and spaces, so `name.` would alias `name` and `.. ` would
    // alias `..`.
    if part.ends_with(['.', ' ']) {
        return Err(PathError::TrailingDotOrSpace);
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    if is_reserved_name(stem) {
        return Err(PathError::ReservedName(part.to_owned()));
    }
    Ok(())
}

fn is_reserved_name(stem: &str) -> bool {
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    let Some(prefix) = upper.get(..3) else {
        return false;
    };
    if prefix != "COM" && prefix != "LPT" {
        return false;
    }
    // Windows also maps the superscript digits 1-3 to devices (COM¹, LPT²).
    let mut rest = upper[3..].chars();
    matches!(
        (rest.next(), rest.next()),
        (Some('0'..='9' | '\u{B9}' | '\u{B2}' | '\u{B3}'), None)
    )
}

#[cfg(feature = "fs")]
pub use confined::{
    Confined, DirEntryInfo, EntryMeta, FsError, PlantedLink, PlantedLinkKind, PlantedLinksError,
    UntrustedReason, UntrustedWalk, WalkEntry,
};

#[cfg(all(feature = "fs", windows))]
pub(crate) use confined::rename_open;
#[cfg(feature = "fs")]
pub(crate) use confined::{delete_entry, rename_entry};

/// Unix mode of new files created through [`Confined`] and [`crate::atomic`].
#[cfg(all(feature = "fs", unix))]
pub(crate) fn confined_new_file_mode() -> u32 {
    confined::NEW_FILE_MODE
}

#[cfg(feature = "fs")]
mod confined {
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::io;
    use std::mem::discriminant;
    use std::path::{Path, PathBuf};

    use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
    use cap_std::ambient_authority;
    use cap_std::fs::{Dir, OpenOptions};

    use super::{PathError, validate_relative};
    use crate::fs_meta::{self, EntryKind, FileOwner, HandleInfo};

    /// Deepest directory nesting the walkers descend into. Each level holds one open
    /// directory handle.
    const MAX_WALK_DEPTH: usize = 256;

    /// Unix mode of files created by [`Confined`] (owner read-write, group read).
    #[cfg(unix)]
    pub(crate) const NEW_FILE_MODE: u32 = 0o640;

    /// A confined file operation failed.
    #[derive(Debug, thiserror::Error)]
    pub enum FsError {
        /// The relative path breaks a path rule.
        #[error("invalid path: {0}")]
        InvalidPath(#[from] PathError),
        /// The operation would remove the root itself.
        #[error("refusing to remove the confinement root")]
        RootRefused,
        /// The root is not an existing absolute directory.
        #[error("`{}` is not an absolute path to a directory", .0.display())]
        BadRoot(PathBuf),
        /// A link sits where a file or directory was required.
        #[error("`{path}` is a link")]
        Link {
            /// Relative path.
            path: String,
        },
        /// A directory sits where a file was required.
        #[error("`{path}` is a directory")]
        IsDirectory {
            /// Relative path.
            path: String,
        },
        /// A file read from a game-writable tree failed the trust checks.
        #[error("untrusted file `{path}`: {reason}")]
        Untrusted {
            /// Relative path.
            path: String,
            /// Failed check.
            reason: UntrustedReason,
        },
        /// Something already exists where a new entry was to be placed.
        #[error("`{path}` already exists")]
        Exists {
            /// Relative path.
            path: String,
        },
        /// Written content did not match the expected digest; nothing was moved into place.
        #[error("`{path}`: {source}")]
        HashMismatch {
            /// Relative path.
            path: String,
            /// Expected and actual digests.
            #[source]
            source: crate::hash::HashMismatch,
        },
        /// The operating system refused the operation, including a link resolving outside the
        /// root.
        #[error("`{path}`: {source}")]
        Io {
            /// Relative path (empty for the root).
            path: String,
            /// OS error.
            #[source]
            source: io::Error,
        },
    }

    impl FsError {
        /// Stable error code for results and the API.
        pub fn code(&self) -> &'static str {
            match self {
                Self::InvalidPath(_) => "invalid_path",
                Self::RootRefused => "root_refused",
                Self::BadRoot(_) => "bad_root",
                Self::Link { .. } => "link_refused",
                Self::IsDirectory { .. } => "is_directory",
                Self::Untrusted { .. } => "untrusted_file",
                Self::Exists { .. } => "exists",
                Self::HashMismatch { .. } => "hash_mismatch",
                Self::Io { .. } => "io",
            }
        }

        pub(crate) fn io(path: &str, source: io::Error) -> Self {
            Self::Io {
                path: path.to_owned(),
                source,
            }
        }
    }

    /// Why a file in a game-writable tree is not trusted.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
    pub enum UntrustedReason {
        /// The path names a link (or on Windows any reparse point).
        #[error("it is a link")]
        Link,
        /// Windows Data Deduplication replaced the content with a placeholder, which is all
        /// that a handle opened without following links can read.
        #[error("it was deduplicated by Windows")]
        Deduplicated,
        /// More than one directory entry names the file, so it may be a planted hard link to
        /// a file the game user cannot read itself.
        #[error("it has {0} hard links")]
        HardLinked(u64),
        /// The file is not owned by the expected (game) user.
        #[error("it is not owned by the expected user")]
        ForeignOwner,
        /// Not a regular file (directory, FIFO, socket or device).
        #[error("it is not a regular file")]
        NotRegular,
        /// The entry name breaks a path rule.
        #[error("its name is not a valid relative path")]
        InvalidName,
        /// The entry is nested deeper than the walker descends.
        #[error("it is nested too deeply")]
        TooDeep,
    }

    /// One entry of [`Confined::list_dir`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DirEntryInfo {
        /// File name (lossy UTF-8).
        pub name: String,
        /// Kind, without following links.
        pub kind: EntryKind,
    }

    /// What [`Confined::metadata`] reports about one entry.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct EntryMeta {
        /// Kind, without following links.
        pub kind: EntryKind,
        /// Size in bytes of a regular file; zero for anything else.
        pub len: u64,
        /// Last modification time, when the file system reports one.
        pub modified: Option<std::time::SystemTime>,
    }

    /// One link removed by [`Confined::remove_planted_links`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct PlantedLink {
        /// Path relative to the root (lossy UTF-8, `/`-separated).
        pub path: String,
        /// What was removed.
        pub kind: PlantedLinkKind,
    }

    /// Kind of a removed planted link.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum PlantedLinkKind {
        /// A symlink, or on Windows a junction or other reparse point; removed as a link.
        Link,
        /// A regular file with this many hard links; only this directory entry was removed.
        HardLink(u64),
    }

    /// [`Confined::remove_planted_links`] failed part-way.
    #[derive(Debug, thiserror::Error)]
    #[error("removing planted links failed after {} removals: {source}", removed.len())]
    pub struct PlantedLinksError {
        /// Links removed before the failure, for logging and audit.
        pub removed: Vec<PlantedLink>,
        /// The failure.
        #[source]
        pub source: FsError,
    }

    /// One item of an [`UntrustedWalk`].
    #[derive(Debug)]
    pub enum WalkEntry {
        /// A real directory; its contents follow.
        Dir {
            /// Path relative to the root.
            path: String,
        },
        /// A regular file that passed the trust checks, open for reading.
        File {
            /// Path relative to the root.
            path: String,
            /// The open file; read this handle, never the path.
            file: File,
            /// Size in bytes when it was opened.
            len: u64,
        },
        /// An entry left out, with the reason (for the caller's report).
        Skipped {
            /// Path relative to the root (lossy UTF-8).
            path: String,
            /// Why it was left out.
            reason: UntrustedReason,
        },
    }

    /// File access confined to one root directory.
    ///
    /// Relative paths are checked with [`validate_relative`](super::validate_relative) and
    /// resolved through a `cap-std` directory handle: symlinks and junctions that stay inside
    /// the root are followed, anything resolving outside fails. Methods that act on the final
    /// path component (create, remove, untrusted reads) never follow a link there.
    ///
    /// The root itself is trusted: callers must pass a directory whose path components the
    /// untrusted party cannot replace.
    #[derive(Debug)]
    pub struct Confined {
        root: PathBuf,
        dir: Dir,
    }

    impl Confined {
        /// Opens an existing absolute directory as the root. A root that is itself a link is
        /// refused.
        pub fn open_root(root: impl AsRef<Path>) -> Result<Self, FsError> {
            let root = root.as_ref();
            if !root.is_absolute() {
                return Err(FsError::BadRoot(root.to_path_buf()));
            }
            let meta = std::fs::symlink_metadata(root).map_err(|e| FsError::io("", e))?;
            if !meta.is_dir() {
                return Err(FsError::BadRoot(root.to_path_buf()));
            }
            let dir =
                Dir::open_ambient_dir(root, ambient_authority()).map_err(|e| FsError::io("", e))?;
            Ok(Self {
                root: root.to_path_buf(),
                dir,
            })
        }

        /// Creates the absolute directory `root` and its parents if missing, then opens it as
        /// [`open_root`](Self::open_root) does.
        pub fn create_root(root: impl AsRef<Path>) -> Result<Self, FsError> {
            let root = root.as_ref();
            if !root.is_absolute() {
                return Err(FsError::BadRoot(root.to_path_buf()));
            }
            std::fs::create_dir_all(root).map_err(|e| FsError::io("", e))?;
            Self::open_root(root)
        }

        /// The root path this was opened with.
        pub fn root(&self) -> &Path {
            &self.root
        }

        /// Validates `rel` and joins it to the root, for handing a path to another process
        /// (for example a launch working directory). The join is lexical: use the `open_*`
        /// methods for access, never the returned path.
        pub fn resolve(&self, rel: &str) -> Result<PathBuf, FsError> {
            let rel = validate_relative(rel)?;
            let mut path = self.root.clone();
            path.extend(rel.split('/'));
            Ok(path)
        }

        /// A new `Confined` rooted at the existing directory `rel`. The final component must
        /// not be a link.
        pub fn sub(&self, rel: &str) -> Result<Self, FsError> {
            let rel = validate_relative(rel)?;
            let dir = self
                .dir
                .open_dir_nofollow(&rel)
                .map_err(|e| self.classify(&rel, e))?;
            let mut root = self.root.clone();
            root.extend(rel.split('/'));
            Ok(Self { root, dir })
        }

        /// Opens the regular file `rel` for reading. Links inside the root are followed.
        /// Anything else fails with [`FsError::Untrusted`]; the open never waits, so a planted
        /// FIFO cannot stall the caller.
        pub fn open_read(&self, rel: &str) -> Result<File, FsError> {
            let rel = validate_relative(rel)?;
            let mut opts = OpenOptions::new();
            opts.read(true).nonblock(true);
            let file = self
                .dir
                .open_with(&rel, &opts)
                .map_err(|e| FsError::io(&rel, e))?
                .into_std();
            regular(file, &rel)
        }

        /// Opens `rel` for reading on behalf of Woven inside a tree the game user can write.
        ///
        /// The final component is opened without following links (and non-blocking on Unix,
        /// so a planted FIFO cannot stall the caller); the open handle must then be a regular
        /// file with exactly one hard link, owned by `expected_owner`. Anything else fails
        /// with [`FsError::Untrusted`] (`untrusted_file`). Read the returned handle, never the
        /// path again.
        pub fn open_read_untrusted(
            &self,
            rel: &str,
            expected_owner: &FileOwner,
        ) -> Result<File, FsError> {
            let rel = validate_relative(rel)?;
            let (parent, name) = split_parent(&rel);
            let dir = self.parent_dir(parent, &rel)?;
            match open_untrusted_entry(&dir, OsStr::new(name), expected_owner) {
                Ok(Ok((file, _))) => Ok(file),
                Ok(Err(reason)) => Err(FsError::Untrusted { path: rel, reason }),
                Err(e) => Err(FsError::io(&rel, e)),
            }
        }

        /// Creates or truncates `rel` for writing. The parent must exist; a link or special
        /// file at `rel` is refused without waiting for it. New files get mode 0640 on Unix.
        pub fn create(&self, rel: &str) -> Result<File, FsError> {
            self.create_with(rel, false)
        }

        /// Creates `rel` for writing; fails if anything already exists there.
        pub fn create_new(&self, rel: &str) -> Result<File, FsError> {
            self.create_with(rel, true)
        }

        fn create_with(&self, rel: &str, new: bool) -> Result<File, FsError> {
            let rel = validate_relative(rel)?;
            let mut opts = OpenOptions::new();
            opts.write(true).follow(FollowSymlinks::No).nonblock(true);
            if new {
                opts.create_new(true);
            } else {
                opts.create(true).truncate(true);
            }
            #[cfg(unix)]
            cap_std::fs::OpenOptionsExt::mode(&mut opts, NEW_FILE_MODE);
            let file = self
                .dir
                .open_with(&rel, &opts)
                .map_err(|e| self.classify(&rel, e))?
                .into_std();
            regular(file, &rel)
        }

        /// Lets everyone who may read the regular file `rel` also run it, when nobody may run
        /// it yet. Returns whether the mode changed. No component of the path may be a link and
        /// the file may have no second hard link, so the mode of another file never changes.
        #[cfg(unix)]
        pub fn make_executable(&self, rel: &str) -> Result<bool, FsError> {
            use std::os::unix::fs::PermissionsExt;
            let rel = validate_relative(rel)?;
            let failed = |e| self.classify(&rel, e);
            let (parent, name) = split_parent(&rel);
            let mut dir = self.dir.try_clone().map_err(failed)?;
            for part in parent.into_iter().flat_map(|parent| parent.split('/')) {
                dir = dir.open_dir_nofollow(part).map_err(failed)?;
            }
            let mut opts = OpenOptions::new();
            opts.read(true).follow(FollowSymlinks::No).nonblock(true);
            let file = dir.open_with(name, &opts).map_err(failed)?.into_std();
            let info = fs_meta::handle_info(&file).map_err(failed)?;
            let reason = match info.kind {
                EntryKind::File if info.links > 1 => Some(UntrustedReason::HardLinked(info.links)),
                EntryKind::File => None,
                EntryKind::Link => Some(UntrustedReason::Link),
                EntryKind::Dir | EntryKind::Other => Some(UntrustedReason::NotRegular),
            };
            if let Some(reason) = reason {
                return Err(FsError::Untrusted {
                    path: rel.clone(),
                    reason,
                });
            }
            let mode = file.metadata().map_err(failed)?.permissions().mode() & 0o777;
            if mode & 0o111 != 0 {
                return Ok(false);
            }
            let wanted = std::fs::Permissions::from_mode(mode | (mode & 0o444) >> 2);
            file.set_permissions(wanted).map_err(failed)?;
            Ok(true)
        }

        /// Creates the directory `rel` and any missing parents.
        pub fn create_dir_all(&self, rel: &str) -> Result<(), FsError> {
            let rel = validate_relative(rel)?;
            self.dir
                .create_dir_all(&rel)
                .map_err(|e| self.classify(&rel, e))
        }

        /// Kind of `rel` without following a link at the final component, or `None` if it does
        /// not exist.
        pub fn kind(&self, rel: &str) -> Result<Option<EntryKind>, FsError> {
            let rel = validate_relative(rel)?;
            match self.dir.symlink_metadata(&rel) {
                Ok(meta) => Ok(Some(kind_of(meta.file_type()))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(FsError::io(&rel, e)),
            }
        }

        /// Kind, size and modification time of `rel` without following a link at the final
        /// component, or `None` if it does not exist. For listings only: open a handle and
        /// check that before trusting what is read.
        pub fn metadata(&self, rel: &str) -> Result<Option<EntryMeta>, FsError> {
            let rel = validate_relative(rel)?;
            match self.dir.symlink_metadata(&rel) {
                Ok(meta) => {
                    let kind = kind_of(meta.file_type());
                    Ok(Some(EntryMeta {
                        kind,
                        len: if kind == EntryKind::File {
                            meta.len()
                        } else {
                            0
                        },
                        modified: meta
                            .modified()
                            .ok()
                            .map(cap_std::time::SystemTime::into_std),
                    }))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(FsError::io(&rel, e)),
            }
        }

        /// Entries of the directory `rel` (`""` for the root), without following links.
        pub fn list_dir(&self, rel: &str) -> Result<Vec<DirEntryInfo>, FsError> {
            let (dir, rel) = self.dir_or_root(rel)?;
            let mut out = Vec::new();
            for entry in dir.entries().map_err(|e| FsError::io(&rel, e))? {
                let entry = entry.map_err(|e| FsError::io(&rel, e))?;
                let kind = probe(&dir, &entry.file_name())
                    .map_err(|e| FsError::io(&rel, e))?
                    .kind;
                out.push(DirEntryInfo {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    kind,
                });
            }
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        }

        /// Names of the regular files in the directory `rel` (`""` for the root) that `wanted`
        /// takes, and whether these are all: only the first `limit` entries are read. Links and
        /// directories are left out.
        pub fn find_files(
            &self,
            rel: &str,
            limit: usize,
            wanted: impl Fn(&str) -> bool,
        ) -> Result<(Vec<String>, bool), FsError> {
            let (dir, rel) = self.dir_or_root(rel)?;
            let mut names = Vec::new();
            let entries = dir.entries().map_err(|e| FsError::io(&rel, e))?;
            for (read, entry) in entries.enumerate() {
                if read == limit {
                    return Ok((names, false));
                }
                let entry = entry.map_err(|e| FsError::io(&rel, e))?.file_name();
                let name = entry.to_string_lossy();
                if wanted(&name) {
                    let found = probe(&dir, &entry).map_err(|e| FsError::io(&rel, e))?;
                    if found.kind == EntryKind::File {
                        names.push(name.into_owned());
                    }
                }
            }
            Ok((names, true))
        }

        /// Removes `rel`: a file, a link (as a link, never its target) or a directory tree.
        /// Directory contents are removed entry by entry without following links. The root
        /// itself is never removed.
        pub fn remove(&self, rel: &str) -> Result<(), FsError> {
            if rel.is_empty() || rel == "." {
                return Err(FsError::RootRefused);
            }
            let rel = validate_relative(rel)?;
            let (parent, name) = split_parent(&rel);
            let dir = self.parent_dir(parent, &rel)?;
            let name = OsStr::new(name);
            let found = probe(&dir, name).map_err(|e| FsError::io(&rel, e))?;
            if found.kind == EntryKind::Dir {
                let root_id = dir_id(&self.dir).map_err(|e| FsError::io("", e))?;
                let sub = dir
                    .open_dir_nofollow(name)
                    .map_err(|e| self.classify(&rel, e))?;
                if dir_id(&sub).map_err(|e| FsError::io(&rel, e))? == root_id {
                    return Err(FsError::RootRefused);
                }
                drop(sub);
            }
            remove_tree(&dir, name, 0).map_err(|e| FsError::io(&rel, e))
        }

        /// Removes the directory `rel` if it is empty. Returns whether it was removed; anything
        /// but an empty directory stays.
        pub fn remove_empty_dir(&self, rel: &str) -> Result<bool, FsError> {
            let rel = validate_relative(rel)?;
            let (parent, name) = split_parent(&rel);
            let dir = self.parent_dir(parent, &rel)?;
            match delete_entry(&dir, OsStr::new(name), |info| info.kind == EntryKind::Dir) {
                Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
                done => done.map_err(|e| FsError::io(&rel, e)),
            }
        }

        /// Renames `from` to `to`, replacing a file at `to`. Both parents must exist.
        pub fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
            let from = validate_relative(from)?;
            let to = validate_relative(to)?;
            let (from_parent, from_name) = split_parent(&from);
            let (to_parent, to_name) = split_parent(&to);
            let from_dir = self.parent_dir(from_parent, &from)?;
            let to_dir = self.parent_dir(to_parent, &to)?;
            rename_entry(
                &from_dir,
                OsStr::new(from_name),
                &to_dir,
                OsStr::new(to_name),
                true,
            )
            .map_err(|e| FsError::io(&from, e))
        }

        /// Renames `from` to `to`, where nothing may be yet: [`FsError::Exists`] otherwise.
        /// Both parents must exist.
        pub fn rename_new(&self, from: &str, to: &str) -> Result<(), FsError> {
            let from = validate_relative(from)?;
            let to = validate_relative(to)?;
            let (from_parent, from_name) = split_parent(&from);
            let (to_parent, to_name) = split_parent(&to);
            let from_dir = self.parent_dir(from_parent, &from)?;
            let to_dir = self.parent_dir(to_parent, &to)?;
            rename_entry(
                &from_dir,
                OsStr::new(from_name),
                &to_dir,
                OsStr::new(to_name),
                false,
            )
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => FsError::Exists { path: to },
                _ => FsError::io(&from, e),
            })
        }

        /// Walks `rel` (`""` for the root) without following links and removes every link
        /// planted in it: symlinks and (on Windows) every reparse point are removed as links,
        /// so their targets are untouched, and a regular file with more than one hard link
        /// loses this directory entry only. A file that Windows deduplicated stays when it has
        /// one hard link: its reparse point leads to the store of the volume and to no other
        /// path. Returns what was removed, for logging and audit.
        ///
        /// Run it before handing the tree to a tool that writes through links (`SteamCMD`) and
        /// again afterward; a link planted between the walk and the tool's writes is not
        /// caught.
        pub fn remove_planted_links(
            &self,
            rel: &str,
        ) -> Result<Vec<PlantedLink>, PlantedLinksError> {
            let mut removed = Vec::new();
            match self.remove_planted_links_into(rel, &mut removed) {
                Ok(()) => Ok(removed),
                Err(source) => Err(PlantedLinksError { removed, source }),
            }
        }

        fn remove_planted_links_into(
            &self,
            rel: &str,
            removed: &mut Vec<PlantedLink>,
        ) -> Result<(), FsError> {
            let (start, start_rel) = self.dir_or_root(rel)?;
            let mut stack = vec![(start, start_rel)];
            while let Some((dir, prefix)) = stack.pop() {
                let entries = dir.entries().map_err(|e| FsError::io(&prefix, e))?;
                for entry in entries {
                    let entry = entry.map_err(|e| FsError::io(&prefix, e))?;
                    let name = entry.file_name();
                    let path = join_lossy(&prefix, &name);
                    let found = probe(&dir, &name).map_err(|e| FsError::io(&path, e))?;
                    if found.kind == EntryKind::Dir {
                        if depth_of(&path) > MAX_WALK_DEPTH {
                            return Err(FsError::Untrusted {
                                path,
                                reason: UntrustedReason::TooDeep,
                            });
                        }
                        let sub = dir
                            .open_dir_nofollow(&name)
                            .map_err(|e| FsError::io(&path, e))?;
                        stack.push((sub, path));
                        continue;
                    }
                    let Some(kind) = planted_link(&found) else {
                        continue;
                    };
                    let deleted = delete_entry(&dir, &name, |info| {
                        planted_link(info)
                            .is_some_and(|now| discriminant(&now) == discriminant(&kind))
                    })
                    .map_err(|e| FsError::io(&path, e))?;
                    if deleted {
                        removed.push(PlantedLink { path, kind });
                    }
                }
            }
            Ok(())
        }

        /// Walks `rel` (`""` for the root) for Woven-side reads of a game-writable tree
        /// (backups). Directories are entered without following links; each file is opened
        /// with the same checks as [`open_read_untrusted`](Self::open_read_untrusted), and
        /// entries failing them are yielded as [`WalkEntry::Skipped`].
        pub fn walk_untrusted(
            &self,
            rel: &str,
            expected_owner: &FileOwner,
        ) -> Result<UntrustedWalk, FsError> {
            let (dir, prefix) = self.dir_or_root(rel)?;
            let entries = dir.entries().map_err(|e| FsError::io(&prefix, e))?;
            Ok(UntrustedWalk {
                owner: expected_owner.clone(),
                stack: vec![(dir, prefix, entries)],
            })
        }

        fn dir_or_root(&self, rel: &str) -> Result<(Dir, String), FsError> {
            if rel.is_empty() {
                let dir = self.dir.try_clone().map_err(|e| FsError::io("", e))?;
                return Ok((dir, String::new()));
            }
            let rel = validate_relative(rel)?;
            let dir = self
                .dir
                .open_dir_nofollow(&rel)
                .map_err(|e| self.classify(&rel, e))?;
            Ok((dir, rel))
        }

        fn parent_dir(&self, parent: Option<&str>, rel: &str) -> Result<Dir, FsError> {
            match parent {
                None => self.dir.try_clone().map_err(|e| FsError::io("", e)),
                Some(parent) => self.dir.open_dir(parent).map_err(|e| FsError::io(rel, e)),
            }
        }

        /// Turns a failure caused by a link at the final component into [`FsError::Link`].
        fn classify(&self, rel: &str, error: io::Error) -> FsError {
            match self.dir.symlink_metadata(rel) {
                Ok(meta) if kind_of(meta.file_type()) == EntryKind::Link => FsError::Link {
                    path: rel.to_owned(),
                },
                _ => FsError::io(rel, error),
            }
        }

        /// The parent directory of `rel` (which must exist), the final name and the validated
        /// path.
        pub(crate) fn open_parent(&self, rel: &str) -> Result<(Dir, String, String), FsError> {
            let rel = validate_relative(rel)?;
            let (parent, name) = split_parent(&rel);
            let dir = self.parent_dir(parent, &rel)?;
            let name = name.to_owned();
            Ok((dir, name, rel))
        }
    }

    /// Iterator returned by [`Confined::walk_untrusted`].
    pub struct UntrustedWalk {
        owner: FileOwner,
        stack: Vec<(Dir, String, cap_std::fs::ReadDir)>,
    }

    impl std::fmt::Debug for UntrustedWalk {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("UntrustedWalk")
                .field("depth", &self.stack.len())
                .finish_non_exhaustive()
        }
    }

    impl Iterator for UntrustedWalk {
        type Item = Result<WalkEntry, FsError>;

        fn next(&mut self) -> Option<Self::Item> {
            loop {
                let depth = self.stack.len();
                let (dir, prefix, entries) = self.stack.last_mut()?;
                let Some(entry) = entries.next() else {
                    self.stack.pop();
                    continue;
                };
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) => return Some(Err(FsError::io(prefix, e))),
                };
                let name = entry.file_name();
                let path = join_lossy(prefix, &name);
                let valid = name
                    .to_str()
                    .is_some_and(|n| !n.contains(['/', '\\']) && validate_relative(&path).is_ok());
                if !valid {
                    return Some(Ok(WalkEntry::Skipped {
                        path,
                        reason: UntrustedReason::InvalidName,
                    }));
                }
                let found = match probe(dir, &name) {
                    Ok(found) => found,
                    Err(e) => return Some(Err(FsError::io(&path, e))),
                };
                let reason = match found.kind {
                    EntryKind::Dir if depth >= MAX_WALK_DEPTH => UntrustedReason::TooDeep,
                    EntryKind::Dir => {
                        let opened = dir
                            .open_dir_nofollow(&name)
                            .and_then(|sub| sub.entries().map(|entries| (sub, entries)));
                        return Some(match opened {
                            Ok((sub, sub_entries)) => {
                                self.stack.push((sub, path.clone(), sub_entries));
                                Ok(WalkEntry::Dir { path })
                            }
                            Err(e) => Err(FsError::io(&path, e)),
                        });
                    }
                    EntryKind::Link => link_reason(&found),
                    EntryKind::Other => UntrustedReason::NotRegular,
                    EntryKind::File => {
                        return Some(match open_untrusted_entry(dir, &name, &self.owner) {
                            Ok(Ok((file, len))) => Ok(WalkEntry::File { path, file, len }),
                            Ok(Err(reason)) => Ok(WalkEntry::Skipped { path, reason }),
                            Err(e) => Err(FsError::io(&path, e)),
                        });
                    }
                };
                return Some(Ok(WalkEntry::Skipped { path, reason }));
            }
        }
    }

    /// `file` when it is a regular file. Reads and writes of one ignore the non-blocking flag it
    /// was opened with.
    fn regular(file: File, rel: &str) -> Result<File, FsError> {
        let info = fs_meta::handle_info(&file).map_err(|e| FsError::io(rel, e))?;
        if info.kind == EntryKind::File {
            Ok(file)
        } else {
            let reason = if info.deduplicated {
                UntrustedReason::Deduplicated
            } else {
                UntrustedReason::NotRegular
            };
            Err(FsError::Untrusted {
                path: rel.to_owned(),
                reason,
            })
        }
    }

    /// Why an entry of the kind [`EntryKind::Link`] is not read.
    fn link_reason(info: &HandleInfo) -> UntrustedReason {
        if info.deduplicated {
            UntrustedReason::Deduplicated
        } else {
            UntrustedReason::Link
        }
    }

    /// Whether [`Confined::remove_planted_links`] removes this entry, and as what.
    fn planted_link(info: &HandleInfo) -> Option<PlantedLinkKind> {
        match info.kind {
            EntryKind::Link if info.deduplicated && info.links == 1 => None,
            EntryKind::Link => Some(PlantedLinkKind::Link),
            EntryKind::File if info.links > 1 => Some(PlantedLinkKind::HardLink(info.links)),
            EntryKind::File | EntryKind::Dir | EntryKind::Other => None,
        }
    }

    /// Opens the single component `name` of `dir` for an untrusted read and runs the checks
    /// on the open handle. The outer error is an I/O failure; the inner one a failed check.
    fn open_untrusted_entry(
        dir: &Dir,
        name: &OsStr,
        expected_owner: &FileOwner,
    ) -> io::Result<Result<(File, u64), UntrustedReason>> {
        let mut opts = OpenOptions::new();
        opts.read(true).follow(FollowSymlinks::No).nonblock(true);
        let file = match dir.open_with(name, &opts) {
            Ok(file) => file.into_std(),
            Err(e) => {
                let is_link = dir
                    .symlink_metadata(name)
                    .is_ok_and(|m| kind_of(m.file_type()) == EntryKind::Link);
                return if is_link {
                    Ok(Err(UntrustedReason::Link))
                } else {
                    Err(e)
                };
            }
        };
        let info = fs_meta::handle_info(&file)?;
        match info.kind {
            EntryKind::File => {}
            EntryKind::Link => return Ok(Err(link_reason(&info))),
            EntryKind::Dir | EntryKind::Other => return Ok(Err(UntrustedReason::NotRegular)),
        }
        if info.links > 1 {
            return Ok(Err(UntrustedReason::HardLinked(info.links)));
        }
        if fs_meta::owner(&file)? != *expected_owner {
            return Ok(Err(UntrustedReason::ForeignOwner));
        }
        Ok(Ok((file, info.len)))
    }

    /// Kind and link count of the single component `name` of `dir`, without following a link.
    pub(crate) fn probe(dir: &Dir, name: &OsStr) -> io::Result<HandleInfo> {
        #[cfg(unix)]
        {
            use cap_std::fs::MetadataExt;
            let meta = dir.symlink_metadata(name)?;
            Ok(HandleInfo {
                kind: kind_of(meta.file_type()),
                links: meta.nlink(),
                len: meta.len(),
                id: (meta.dev(), meta.ino()),
                deduplicated: false,
            })
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
            let file = open_entry_itself(dir, name, FILE_READ_ATTRIBUTES)?;
            fs_meta::handle_info(&file)
        }
    }

    /// Opens the entry `name` itself (never a link target) with `access`, sharing everything.
    #[cfg(windows)]
    fn open_entry_itself(dir: &Dir, name: &OsStr, access: u32) -> io::Result<File> {
        use cap_std::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let mut opts = OpenOptions::new();
        opts.access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .follow(FollowSymlinks::No);
        dir.open_with(name, &opts).map(cap_std::fs::File::into_std)
    }

    /// Removes the single component `name` of `dir` if `check` accepts what is there at the
    /// moment of removal. A link is removed as a link. Returns whether it was removed.
    pub(crate) fn delete_entry(
        dir: &Dir,
        name: &OsStr,
        check: impl Fn(&HandleInfo) -> bool,
    ) -> io::Result<bool> {
        #[cfg(unix)]
        {
            let info = probe(dir, name)?;
            if !check(&info) {
                return Ok(false);
            }
            // unlinkat never follows a link in the final component, and fails on a directory
            // swapped in after the check.
            if info.kind == EntryKind::Dir {
                dir.remove_dir(name)?;
            } else {
                dir.remove_file(name)?;
            }
            Ok(true)
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES};
            // The check and the delete use the same handle, so a swap in between cannot
            // redirect the delete.
            let file = open_entry_itself(dir, name, DELETE | FILE_READ_ATTRIBUTES)?;
            let info = fs_meta::handle_info(&file)?;
            if !check(&info) {
                return Ok(false);
            }
            crate::fs_meta_windows::delete_by_handle(&file)?;
            Ok(true)
        }
    }

    /// Removes `name` from `dir`; directories are emptied first, links are removed as links.
    fn remove_tree(dir: &Dir, name: &OsStr, depth: usize) -> io::Result<()> {
        let found = probe(dir, name)?;
        if found.kind == EntryKind::Dir {
            if depth >= MAX_WALK_DEPTH {
                return Err(io::Error::other("directory tree is nested too deeply"));
            }
            let sub = dir.open_dir_nofollow(name)?;
            let names: Vec<OsString> = sub
                .entries()?
                .map(|entry| entry.map(|e| e.file_name()))
                .collect::<io::Result<_>>()?;
            for child in names {
                remove_tree(&sub, &child, depth + 1)?;
            }
            // Windows cannot delete a directory while this process holds a handle to it.
            drop(sub);
        }
        if delete_entry(dir, name, |info| info.kind == found.kind)? {
            Ok(())
        } else {
            Err(io::Error::other("entry was replaced during removal"))
        }
    }

    /// Renames the single component `from` of `from_dir` to `to` in `to_dir` without resolving
    /// either path again; a link is moved as a link. Without `replace`, an existing `to` fails.
    pub(crate) fn rename_entry(
        from_dir: &Dir,
        from: &OsStr,
        to_dir: &Dir,
        to: &OsStr,
        replace: bool,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            if replace {
                return from_dir.rename(from, to_dir, to);
            }
            #[cfg(target_os = "linux")]
            {
                use rustix::fs::{RenameFlags, renameat_with};
                use rustix::io::Errno;
                match renameat_with(from_dir, from, to_dir, to, RenameFlags::NOREPLACE) {
                    // The file system does not know the flag.
                    Err(Errno::INVAL | Errno::NOSYS) => {}
                    done => return done.map_err(io::Error::from),
                }
            }
            if to_dir.symlink_metadata(to).is_ok() {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            from_dir.rename(from, to_dir, to)
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_READ_ATTRIBUTES};
            let file = open_entry_itself(from_dir, from, DELETE | FILE_READ_ATTRIBUTES)?;
            rename_open(&file, to_dir, to, replace)
        }
    }

    /// Windows: renames an already open handle (opened with `DELETE` access) into `to_dir`.
    #[cfg(windows)]
    pub(crate) fn rename_open(
        file: &File,
        to_dir: &Dir,
        to: &OsStr,
        replace: bool,
    ) -> io::Result<()> {
        let target = to_dir.try_clone()?.into_std_file();
        crate::fs_meta_windows::rename_by_handle(file, &target, to, replace)
    }

    fn dir_id(dir: &Dir) -> io::Result<(u64, u64)> {
        let file = dir.try_clone()?.into_std_file();
        Ok(fs_meta::handle_info(&file)?.id)
    }

    fn kind_of(file_type: cap_std::fs::FileType) -> EntryKind {
        if file_type.is_symlink() {
            EntryKind::Link
        } else if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        }
    }

    pub(crate) fn split_parent(rel: &str) -> (Option<&str>, &str) {
        match rel.rsplit_once('/') {
            Some((parent, name)) => (Some(parent), name),
            None => (None, rel),
        }
    }

    fn join_lossy(prefix: &str, name: &OsStr) -> String {
        let name = name.to_string_lossy();
        if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        }
    }

    fn depth_of(path: &str) -> usize {
        path.split('/').count()
    }
}
