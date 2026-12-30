//! The file manager on the host: list, read, write, delete, rename and create directories
//! inside one server's install directory.
//!
//! Every path is validated and every access goes through a [`Confined`] root, so `..`,
//! absolute, drive and stream paths, and links that resolve outside the install directory
//! fail before anything is touched. The game account can write this tree, so:
//!
//! - listings report links as links and never follow them;
//! - reads open the file without following a link and accept it only when it is a regular
//!   file with one hard link, owned by an account the game cannot impersonate
//!   ([`TrustedOwners`]): the game account, Woven itself, or the `SteamCMD` account;
//! - writes go through [`AtomicFile`] with the expected SHA-256, never set execute bits, check
//!   the expected modification time right before the rename, and hand the file back to the
//!   game account.
//!
//! All functions here block; the handlers in `exec::handlers::files` run them on blocking
//! threads.

pub mod scan;
pub mod transfer;

use std::fs::File;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use gw_common::atomic::AtomicFile;
use gw_common::fs_meta::{EntryKind, FileOwner};
use gw_common::hash::{Digest, HashAlgorithm};
use gw_common::paths::{Confined, EntryMeta, FsError, UntrustedReason, validate_relative};
use gw_protocol::files::{DirEntry, FileKind};
use gw_protocol::limits::MAX_LIST_ITEMS;

use crate::exec::CommandError;
use crate::runtime::first_start::Marker;

/// Largest share of a frame one listing may take, in bytes of names; the rest of the frame
/// holds the envelope and the other entry fields.
pub const MAX_LISTING_NAME_BYTES: usize = 512 * 1024;

/// Failure codes of the file manager, besides the [`FsError::code`] values.
pub mod codes {
    /// Nothing exists at the path.
    pub const NOT_FOUND: &str = "not_found";
    /// The path names something that is not a directory.
    pub const NOT_A_DIRECTORY: &str = "not_a_directory";
    /// The path names something that is not a regular file.
    pub const NOT_A_FILE: &str = "not_a_file";
    /// The file is larger than the command allows.
    pub const FILE_TOO_LARGE: &str = "file_too_large";
    /// The file changed since the caller read it.
    pub const STALE_FILE: &str = "stale_file";
    /// A directory still has entries and the delete was not recursive.
    pub const DIRECTORY_NOT_EMPTY: &str = "directory_not_empty";
    /// The file changed size while it was sent.
    pub const FILE_CHANGED: &str = "file_changed";
    /// The fetched content does not have the announced size.
    pub const SIZE_MISMATCH: &str = "size_mismatch";
    /// The transfer to or from the server failed.
    pub const TRANSFER_FAILED: &str = "transfer_failed";
    /// This Woven has no transfer channel (not enrolled).
    pub const TRANSFER_UNAVAILABLE: &str = "transfer_unavailable";
    /// The ownership policy could not be applied to a written file.
    pub const OWNERSHIP_FAILED: &str = "ownership_failed";
    /// A rename would move a directory into itself.
    pub const INVALID_MOVE: &str = "invalid_move";
}

/// A command error from a confined file operation. An OS "not found" becomes `not_found`;
/// messages name the relative path, never content.
pub fn fs_error(error: &FsError) -> CommandError {
    if let FsError::Io { source, path } = error
        && source.kind() == io::ErrorKind::NotFound
    {
        return CommandError::new(codes::NOT_FOUND, format!("`{path}` does not exist"));
    }
    CommandError::new(error.code(), error.to_string())
}

/// A command error for an I/O failure on `path`.
pub fn io_error(path: &str, source: io::Error) -> CommandError {
    fs_error(&FsError::Io {
        path: path.to_owned(),
        source,
    })
}

/// Milliseconds since the Unix epoch; times before it are negative.
pub fn millis(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

/// The accounts whose files Woven reads from a game-writable tree.
#[derive(Debug, Clone, Default)]
pub struct TrustedOwners {
    owners: Vec<FileOwner>,
}

impl TrustedOwners {
    /// Exactly `owners`.
    pub fn new(owners: Vec<FileOwner>) -> Self {
        Self { owners }
    }

    /// The owners of this host: the game account and the `SteamCMD` account when they exist,
    /// and the account Woven runs as (files it wrote stay its own under the group-based
    /// ownership policy, ADR 0002).
    pub fn detect() -> Self {
        let mut owners = Vec::new();
        if let Some(game) = game_owner() {
            owners.push(game);
        }
        if let Some(steam) = crate::runtime::isolation::steam_owner() {
            owners.push(steam);
        }
        match self_owner() {
            Ok(me) => owners.push(me),
            Err(error) => tracing::warn!(%error, "cannot tell which account owns Woven's files"),
        }
        owners.dedup();
        Self { owners }
    }

    /// Opens `rel` for an untrusted read (see [`Confined::open_read_untrusted`]), accepting
    /// any of the owners. Read the returned handle, never the path again.
    pub fn open(&self, root: &Confined, rel: &str) -> Result<File, FsError> {
        let mut last = None;
        for owner in &self.owners {
            match root.open_read_untrusted(rel, owner) {
                Err(FsError::Untrusted {
                    path,
                    reason: UntrustedReason::ForeignOwner,
                }) => {
                    last = Some(FsError::Untrusted {
                        path,
                        reason: UntrustedReason::ForeignOwner,
                    });
                }
                other => return other,
            }
        }
        Err(last.unwrap_or_else(|| FsError::Untrusted {
            path: rel.to_owned(),
            reason: UntrustedReason::ForeignOwner,
        }))
    }
}

#[cfg(unix)]
fn game_owner() -> Option<FileOwner> {
    crate::runtime::isolation::GameAccount::lookup()
        .ok()
        .map(|a| a.owner())
}

#[cfg(windows)]
fn game_owner() -> Option<FileOwner> {
    crate::runtime::isolation::GameAccount::lookup()
        .ok()
        .and_then(|a| a.owner().ok())
}

#[cfg(unix)]
#[allow(clippy::unnecessary_wraps)] // Same signature as the Windows version.
fn self_owner() -> io::Result<FileOwner> {
    Ok(FileOwner::from_uid(rustix::process::geteuid().as_raw()))
}

/// The owner Windows gives files this process creates (the token's default owner, which is
/// not always the user: an elevated administrator's files belong to Administrators).
#[cfg(windows)]
fn self_owner() -> io::Result<FileOwner> {
    let path = std::env::temp_dir().join(format!("gw-owner-{}", uuid::Uuid::new_v4().simple()));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let owner = gw_common::fs_meta::owner(&file);
    drop(file);
    let _ = std::fs::remove_file(&path);
    owner
}

/// A directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// Entries, sorted by name.
    pub entries: Vec<DirEntry>,
    /// More entries exist than one listing carries.
    pub truncated: bool,
    /// Entries left out because their names are not valid relative paths.
    pub skipped: u32,
}

fn kind_of(kind: EntryKind) -> FileKind {
    match kind {
        EntryKind::File => FileKind::File,
        EntryKind::Dir => FileKind::Dir,
        EntryKind::Link => FileKind::Link,
        EntryKind::Other => FileKind::Other,
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// Lists the directory `rel` (`""` for the install directory) without following links.
pub fn list(root: &Confined, rel: &str) -> Result<Listing, CommandError> {
    let dir = if rel.is_empty() {
        String::new()
    } else {
        let dir = validate_relative(rel).map_err(|e| fs_error(&e.into()))?;
        match root.kind(&dir).map_err(|e| fs_error(&e))? {
            Some(EntryKind::Dir) => {}
            None => {
                return Err(CommandError::new(
                    codes::NOT_FOUND,
                    format!("`{dir}` does not exist"),
                ));
            }
            Some(EntryKind::Link) => return Err(fs_error(&FsError::Link { path: dir })),
            Some(_) => {
                return Err(CommandError::new(
                    codes::NOT_A_DIRECTORY,
                    format!("`{dir}` is not a directory"),
                ));
            }
        }
        dir
    };
    let mut listing = Listing {
        entries: Vec::new(),
        truncated: false,
        skipped: 0,
    };
    let mut name_bytes = 0usize;
    for entry in root.list_dir(&dir).map_err(|e| fs_error(&e))? {
        let path = join(&dir, &entry.name);
        let valid = !entry.name.contains(['/', '\\'])
            && !entry.name.contains(char::REPLACEMENT_CHARACTER)
            && validate_relative(&path).is_ok_and(|p| p == path);
        if !valid {
            listing.skipped = listing.skipped.saturating_add(1);
            continue;
        }
        if listing.entries.len() >= MAX_LIST_ITEMS
            || name_bytes + entry.name.len() > MAX_LISTING_NAME_BYTES
        {
            listing.truncated = true;
            break;
        }
        // An entry removed between the listing and the stat is left out.
        let Some(meta) = root.metadata(&path).map_err(|e| fs_error(&e))? else {
            continue;
        };
        name_bytes += entry.name.len();
        listing.entries.push(entry_of(entry.name, &meta));
    }
    Ok(listing)
}

fn entry_of(name: String, meta: &EntryMeta) -> DirEntry {
    DirEntry {
        name,
        kind: kind_of(meta.kind),
        size_bytes: meta.len,
        modified_at: meta.modified.map(millis),
    }
}

/// A file opened for sending, with its size and modification time read from the handle.
#[derive(Debug)]
pub struct OpenedFile {
    /// The open handle; read it, never the path.
    pub file: File,
    /// Size in bytes when it was opened.
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub modified_at: i64,
}

/// Opens `rel` for an untrusted read: links, hard-linked files, special files and files of
/// other owners are refused with `untrusted_file`, and a file larger than `max_bytes` with
/// `file_too_large`.
pub fn open_for_read(
    root: &Confined,
    owners: &TrustedOwners,
    rel: &str,
    max_bytes: u64,
) -> Result<OpenedFile, CommandError> {
    let rel = validate_relative(rel).map_err(|e| fs_error(&e.into()))?;
    let file = owners.open(root, &rel).map_err(|e| fs_error(&e))?;
    let meta = file.metadata().map_err(|e| io_error(&rel, e))?;
    if meta.len() > max_bytes {
        return Err(CommandError::new(
            codes::FILE_TOO_LARGE,
            format!("`{rel}` is larger than {max_bytes} bytes"),
        ));
    }
    Ok(OpenedFile {
        size: meta.len(),
        modified_at: meta.modified().map_or(0, millis),
        file,
    })
}

/// How a write meets the file that is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteRule {
    /// The file must still have this modification time.
    pub expected_modified_at: Option<i64>,
    /// Without an expected time: replace an existing file.
    pub overwrite: bool,
}

/// Checks that a write of `rel` may go ahead under `rule`: the target is a regular file or
/// missing (with an existing parent directory), and its modification time is the expected
/// one. Run before fetching the content and again right before the rename.
pub fn check_write(root: &Confined, rel: &str, rule: WriteRule) -> Result<(), CommandError> {
    let rel = validate_relative(rel).map_err(|e| fs_error(&e.into()))?;
    match root.metadata(&rel).map_err(|e| fs_error(&e))? {
        None => {
            if rule.expected_modified_at.is_some() {
                return Err(CommandError::new(
                    codes::STALE_FILE,
                    format!("`{rel}` was removed since it was read"),
                ));
            }
            if let Some((parent, _)) = rel.rsplit_once('/') {
                match root.kind(parent).map_err(|e| fs_error(&e))? {
                    Some(EntryKind::Dir) => {}
                    Some(EntryKind::Link) => {
                        return Err(fs_error(&FsError::Link {
                            path: parent.to_owned(),
                        }));
                    }
                    _ => {
                        return Err(CommandError::new(
                            codes::NOT_FOUND,
                            format!("the folder `{parent}` does not exist"),
                        ));
                    }
                }
            }
            Ok(())
        }
        Some(meta) => match meta.kind {
            EntryKind::File => match rule.expected_modified_at {
                Some(expected) if meta.modified.map(millis) != Some(expected) => {
                    Err(CommandError::new(
                        codes::STALE_FILE,
                        format!("`{rel}` changed since it was read"),
                    ))
                }
                Some(_) => Ok(()),
                None if rule.overwrite => Ok(()),
                None => Err(fs_error(&FsError::Exists { path: rel })),
            },
            EntryKind::Dir => Err(fs_error(&FsError::IsDirectory { path: rel })),
            EntryKind::Link => Err(fs_error(&FsError::Link { path: rel })),
            EntryKind::Other => Err(CommandError::new(
                codes::NOT_A_FILE,
                format!("`{rel}` is not a regular file"),
            )),
        },
    }
}

/// Starts the atomic write of `rel` whose content must hash to `sha256` (lowercase hex). The
/// new file never has execute bits.
pub fn begin_write(root: &Confined, rel: &str, sha256: &str) -> Result<AtomicFile, CommandError> {
    let digest = Digest::from_hex(HashAlgorithm::Sha256, sha256)
        .map_err(|e| CommandError::new("invalid_digest", e.to_string()))?;
    let mut file = AtomicFile::create_verified(root, rel, digest).map_err(|e| fs_error(&e))?;
    file.clear_exec_bits().map_err(|e| fs_error(&e))?;
    Ok(file)
}

/// The modification time of `rel` after a write, in milliseconds since the Unix epoch.
pub fn modified_at(root: &Confined, rel: &str) -> Result<i64, CommandError> {
    let meta = root.metadata(rel).map_err(|e| fs_error(&e))?;
    Ok(meta.and_then(|m| m.modified).map_or(0, millis))
}

/// Deletes `rel`. A directory with entries needs `recursive`; links are removed as links.
pub fn delete(root: &Confined, rel: &str, recursive: bool) -> Result<(), CommandError> {
    let rel = validate_relative(rel).map_err(|e| fs_error(&e.into()))?;
    match root.kind(&rel).map_err(|e| fs_error(&e))? {
        None => Err(CommandError::new(
            codes::NOT_FOUND,
            format!("`{rel}` does not exist"),
        )),
        Some(EntryKind::Dir)
            if !recursive && !root.list_dir(&rel).map_err(|e| fs_error(&e))?.is_empty() =>
        {
            Err(CommandError::new(
                codes::DIRECTORY_NOT_EMPTY,
                format!("`{rel}` is not empty"),
            ))
        }
        Some(_) => root.remove(&rel).map_err(|e| fs_error(&e)),
    }
}

/// Renames `from` to `to`. The target must not exist and its parent must; a directory cannot
/// move into itself.
pub fn rename(root: &Confined, from: &str, to: &str) -> Result<(), CommandError> {
    let from = validate_relative(from).map_err(|e| fs_error(&e.into()))?;
    let to = validate_relative(to).map_err(|e| fs_error(&e.into()))?;
    if to == from || to.starts_with(&format!("{from}/")) {
        return Err(CommandError::new(
            codes::INVALID_MOVE,
            format!("`{from}` cannot move into itself"),
        ));
    }
    if root.kind(&from).map_err(|e| fs_error(&e))?.is_none() {
        return Err(CommandError::new(
            codes::NOT_FOUND,
            format!("`{from}` does not exist"),
        ));
    }
    if root.kind(&to).map_err(|e| fs_error(&e))?.is_some() {
        return Err(fs_error(&FsError::Exists { path: to }));
    }
    if let Some((parent, _)) = to.rsplit_once('/')
        && root.kind(parent).map_err(|e| fs_error(&e))? != Some(EntryKind::Dir)
    {
        return Err(CommandError::new(
            codes::NOT_FOUND,
            format!("the folder `{parent}` does not exist"),
        ));
    }
    root.rename_new(&from, &to).map_err(|e| fs_error(&e))?;
    Marker::file_placed(root, &to);
    Ok(())
}

/// Creates the directory `rel` and its missing parents. An existing directory is fine;
/// anything else there fails with `exists`.
pub fn mkdir(root: &Confined, rel: &str) -> Result<(), CommandError> {
    let rel = validate_relative(rel).map_err(|e| fs_error(&e.into()))?;
    match root.kind(&rel).map_err(|e| fs_error(&e))? {
        Some(EntryKind::Dir) => Ok(()),
        Some(_) => Err(fs_error(&FsError::Exists { path: rel })),
        None => root.create_dir_all(&rel).map_err(|e| fs_error(&e)),
    }
}

#[cfg(test)]
mod tests;
