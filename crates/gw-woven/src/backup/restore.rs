//! Restoring an archive: verify its SHA-256, unpack it with the safe extractor into a staging
//! directory inside the server directory, then swap each included path for its archived copy.
//!
//! Nothing in the server directory changes before the hash matched and the whole archive was
//! unpacked. The swap only renames inside the server directory; when one rename fails, the
//! paths already swapped are put back.

use std::io;

use gw_common::archive::{self, ArchiveKind, ExtractOptions, Limits, LinkPolicy};
use gw_common::hash::{Digest, HashAlgorithm, VerifyError, verify};
use gw_common::paths::Confined;
use uuid::Uuid;

use super::{BackupError, ExtractReport, ExtractRequest, RESTORE_DIR, codes, plan_path};

/// Caps for unpacking an archive Woven wrote itself.
const LIMITS: Limits = Limits {
    max_entries: 2_000_000,
    max_total_bytes: 1024 * 1024 * 1024 * 1024,
    max_file_bytes: 512 * 1024 * 1024 * 1024,
    max_ratio: 200,
};

/// The staging directory of a restore, relative to the server directory.
pub fn staging_rel(backup_id: Uuid) -> String {
    format!("{RESTORE_DIR}/restore-{backup_id}")
}

/// Where swapped-out paths wait until the restore finished, relative to the server directory.
pub fn previous_rel(backup_id: Uuid) -> String {
    format!("{RESTORE_DIR}/restore-previous-{backup_id}")
}

/// Check the archive of `request` against its SHA-256 without unpacking it.
pub fn verify_archive(request: &ExtractRequest) -> Result<(), BackupError> {
    let expected = Digest::from_hex(HashAlgorithm::Sha256, &request.sha256)
        .map_err(|e| BackupError::new(codes::INVALID_PLAN, format!("invalid SHA-256: {e}")))?;
    let archive = request
        .layout
        .open_archive(request.source_server_id, request.backup_id)?;
    match verify(io::BufReader::new(archive), &expected) {
        Ok(()) => Ok(()),
        Err(VerifyError::Mismatch(_)) => Err(BackupError::new(
            codes::BACKUP_CORRUPT,
            "the archive does not match its recorded SHA-256; nothing was restored",
        )),
        Err(VerifyError::Io(e)) => Err(BackupError::io("cannot read the archive", &e)),
    }
}

/// Verify the archive of `request` and unpack it into its staging directory.
pub fn extract(request: &ExtractRequest) -> Result<ExtractReport, BackupError> {
    verify_archive(request)?;
    let archive = request
        .layout
        .open_archive(request.source_server_id, request.backup_id)?;
    std::fs::create_dir_all(&request.layout.staging_root)
        .map_err(|e| BackupError::io("cannot create the staging directory", &e))?;
    let staging_root = Confined::open_root(&request.layout.staging_root)
        .map_err(|e| BackupError::fs("cannot open the staging directory", &e))?;
    let tar_rel = format!("restore-{}.tar", request.backup_id);
    let result = (|| {
        let mut written = staging_root
            .create(&tar_rel)
            .map_err(|e| BackupError::fs("cannot create the staging file", &e))?;
        let mut decoder = zstd::stream::read::Decoder::new(archive)
            .map_err(|e| BackupError::io("cannot start the decompressor", &e))?;
        let mut capped = io::Read::take(&mut decoder, LIMITS.max_total_bytes);
        io::copy(&mut capped, &mut written).map_err(|e| {
            BackupError::new(
                codes::BACKUP_CORRUPT,
                format!("cannot decompress the archive: {e}"),
            )
        })?;
        written
            .sync_all()
            .map_err(|e| BackupError::io("cannot write the staging file", &e))?;
        drop(written);
        // The created handle is write-only; the unpacker reads through a new one.
        let mut tar = staging_root
            .open_read(&tar_rel)
            .map_err(|e| BackupError::fs("cannot read the staging file", &e))?;

        let server = Confined::open_root(&request.server_dir)
            .map_err(|e| BackupError::fs("cannot open the server directory", &e))?;
        server
            .create_dir_all(RESTORE_DIR)
            .map_err(|e| BackupError::fs("cannot create the staging directory", &e))?;
        let staging = staging_rel(request.backup_id);
        if server
            .kind(&staging)
            .map_err(|e| BackupError::fs("cannot read the staging directory", &e))?
            .is_some()
        {
            server
                .remove(&staging)
                .map_err(|e| BackupError::fs("cannot clear the staging directory", &e))?;
        }
        let options = ExtractOptions {
            limits: LIMITS,
            links: LinkPolicy::Reject,
            strip_components: 0,
            // Some games load the save that changed last.
            keep_times: true,
        };
        let report = archive::extract(&mut tar, ArchiveKind::Tar, &server, &staging, &options)
            .map_err(|e| {
                BackupError::new(
                    codes::BACKUP_FAILED,
                    format!("cannot unpack the archive: {e}"),
                )
            })?;
        Ok(ExtractReport {
            staging,
            files: report.files,
            bytes: report.bytes,
        })
    })();
    let _ = staging_root.remove(&tar_rel);
    result
}

/// Replace each of `include` in `server` with its copy in `staging`. A path the backup has no
/// copy of stays as it is: it did not exist or could not be read then, and says nothing about
/// what is there now. On failure every path already swapped is put back. The staging and
/// swapped-out copies are removed at the end.
pub fn swap(
    server: &Confined,
    staging: &str,
    backup_id: Uuid,
    include: &[String],
) -> Result<(), BackupError> {
    let include = include
        .iter()
        .map(|p| plan_path(p))
        .collect::<Result<Vec<_>, _>>()?;
    let previous = previous_rel(backup_id);
    if server
        .kind(&previous)
        .map_err(|e| BackupError::fs("cannot read the restore directory", &e))?
        .is_some()
    {
        server
            .remove(&previous)
            .map_err(|e| BackupError::fs("cannot clear the restore directory", &e))?;
    }
    server
        .create_dir_all(&previous)
        .map_err(|e| BackupError::fs("cannot create the restore directory", &e))?;
    let mut done: Vec<Swapped> = Vec::new();
    let mut failure = None;
    for path in &include {
        match swap_one(server, staging, &previous, path) {
            Ok(swapped) => done.push(swapped),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if let Some(error) = failure {
        for swapped in done.iter().rev() {
            if let Err(undo) = swapped.undo(server) {
                tracing::error!(path = %swapped.path, error = %undo, "cannot put a path back after a failed restore");
            }
        }
        return Err(error);
    }
    for dir in [staging, previous.as_str()] {
        if let Err(error) = server.remove(dir) {
            tracing::warn!(%error, "cannot remove a restore directory");
        }
    }
    Ok(())
}

/// One swapped path and how to undo it.
struct Swapped {
    path: String,
    kept: Option<String>,
    restored: bool,
}

impl Swapped {
    fn undo(&self, server: &Confined) -> Result<(), BackupError> {
        if self.restored {
            server
                .remove(&self.path)
                .map_err(|e| BackupError::fs("cannot undo a restore", &e))?;
        }
        if let Some(kept) = &self.kept {
            server
                .rename(kept, &self.path)
                .map_err(|e| BackupError::fs("cannot undo a restore", &e))?;
        }
        Ok(())
    }
}

fn parent_of(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

fn swap_one(
    server: &Confined,
    staging: &str,
    previous: &str,
    path: &str,
) -> Result<Swapped, BackupError> {
    let fs = |what: &'static str| move |e| BackupError::fs(what, &e);
    let mut swapped = Swapped {
        path: path.to_owned(),
        kept: None,
        restored: false,
    };
    let archived = format!("{staging}/{path}");
    if server
        .kind(&archived)
        .map_err(fs("cannot read the staging directory"))?
        .is_none()
    {
        tracing::info!(%path, "the backup has no copy of this path; it stays as it is");
        return Ok(swapped);
    }
    if server
        .kind(path)
        .map_err(fs("cannot read the server directory"))?
        .is_some()
    {
        let kept = format!("{previous}/{path}");
        if let Some(parent) = parent_of(&kept) {
            server
                .create_dir_all(parent)
                .map_err(fs("cannot create the restore directory"))?;
        }
        server
            .rename(path, &kept)
            .map_err(fs("cannot move a path aside"))?;
        swapped.kept = Some(kept);
    }
    let placed = (|| {
        if let Some(parent) = parent_of(path) {
            server
                .create_dir_all(parent)
                .map_err(fs("cannot create a directory"))?;
        }
        server
            .rename(&archived, path)
            .map_err(fs("cannot move a restored path into place"))
    })();
    match placed {
        Ok(()) => {
            swapped.restored = true;
            Ok(swapped)
        }
        Err(error) => {
            let _ = swapped.undo(server);
            Err(error)
        }
    }
}

/// Remove what a failed restore left in the server directory.
pub fn clean(server: &Confined, backup_id: Uuid) {
    for dir in [staging_rel(backup_id), previous_rel(backup_id)] {
        if matches!(server.kind(&dir), Ok(Some(_)))
            && let Err(error) = server.remove(&dir)
        {
            tracing::warn!(%error, "cannot remove a restore directory");
        }
    }
}
