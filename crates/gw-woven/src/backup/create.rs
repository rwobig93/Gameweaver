//! Writing an archive: a tar stream of the included paths, compressed with zstd, hashed while
//! it is written, renamed into place only when complete.

use std::fs::File;
use std::io::{self, Read, Write};
use std::time::UNIX_EPOCH;

use gw_common::fs_meta::{EntryKind, FileOwner};
use gw_common::hash::{HashAlgorithm, Hasher};
use gw_common::paths::{Confined, FsError, UntrustedReason, WalkEntry};
use gw_protocol::backup::{BackupSkipped, MAX_BACKUP_SKIPPED, SKIPPED_DEDUPLICATED};
use uuid::Uuid;

use super::{BackupError, BackupLayout, CreateReport, CreateRequest, glob_match, plan_path};

/// zstd level: fast, and a good ratio for world data.
const ZSTD_LEVEL: i32 = 3;

/// Write the archive of `request`. The archive appears at its final path only when every
/// entry was written; a failure leaves nothing behind.
pub fn create(request: &CreateRequest) -> Result<CreateReport, BackupError> {
    let include = request
        .include
        .iter()
        .map(|p| plan_path(p))
        .collect::<Result<Vec<_>, _>>()?;
    let owners: Vec<FileOwner> = request
        .owners
        .iter()
        .filter_map(super::OwnerId::owner)
        .collect();
    if owners.is_empty() {
        return Err(BackupError::new(
            super::codes::INVALID_PLAN,
            "no account to read the server's files as",
        ));
    }
    let server = Confined::open_root(&request.server_dir)
        .map_err(|e| BackupError::fs("cannot open the server directory", &e))?;
    let root = request.layout.root()?;
    root.create_dir_all(&request.server_id.to_string())
        .map_err(|e| BackupError::fs("cannot create the backup directory", &e))?;
    let partial = BackupLayout::partial_rel(request.server_id, request.backup_id);
    let file = root
        .create(&partial)
        .map_err(|e| BackupError::fs("cannot create the archive", &e))?;
    let result = write(
        &server,
        file,
        &include,
        &request.exclude,
        &owners,
        request.backup_id,
    );
    match result {
        Ok(report) => {
            let target = BackupLayout::archive_rel(request.server_id, request.backup_id);
            root.rename(&partial, &target)
                .map_err(|e| BackupError::fs("cannot move the archive into place", &e))?;
            Ok(report)
        }
        Err(error) => {
            let _ = root.remove(&partial);
            Err(error)
        }
    }
}

/// Counts and hashes what goes to the file.
struct HashingWriter {
    file: File,
    hasher: Hasher,
    written: u64,
}

impl Write for HashingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Reads exactly `remaining` bytes: a file that shrank while it was read is padded with zeros
/// so the tar stream stays well formed; `short` records that it happened.
struct ExactReader<R> {
    inner: R,
    remaining: u64,
    short: bool,
}

impl<R: Read> Read for ExactReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let want = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = if self.short {
            0
        } else {
            self.inner.read(&mut buf[..want])?
        };
        let n = if n == 0 {
            self.short = true;
            buf[..want].fill(0);
            want
        } else {
            n
        };
        self.remaining -= n as u64;
        Ok(n)
    }
}

struct Archiver<'a, W: Write> {
    tar: tar::Builder<W>,
    server: &'a Confined,
    exclude: &'a [String],
    owners: &'a [FileOwner],
    excluded_dirs: Vec<String>,
    files: u64,
    skipped: Vec<BackupSkipped>,
    skipped_total: u64,
}

fn reason_code(reason: UntrustedReason) -> &'static str {
    match reason {
        UntrustedReason::Link => "link",
        UntrustedReason::Deduplicated => SKIPPED_DEDUPLICATED,
        UntrustedReason::HardLinked(_) => "hard_linked",
        UntrustedReason::ForeignOwner => "foreign_owner",
        UntrustedReason::NotRegular => "not_regular",
        UntrustedReason::InvalidName => "invalid_name",
        UntrustedReason::TooDeep => "too_deep",
    }
}

impl<W: Write> Archiver<'_, W> {
    fn skip(&mut self, path: &str, reason: &str) {
        self.skipped_total += 1;
        // The server warns about deduplicated files from this list, so a full one still has one.
        if self.skipped.len() == MAX_BACKUP_SKIPPED
            && reason == SKIPPED_DEDUPLICATED
            && !self.skipped.iter().any(|s| s.reason == reason)
        {
            self.skipped.pop();
        }
        if self.skipped.len() < MAX_BACKUP_SKIPPED {
            self.skipped.push(BackupSkipped {
                path: path.chars().take(1024).collect(),
                reason: reason.to_owned(),
            });
        }
    }

    fn excluded(&self, path: &str) -> bool {
        self.excluded_dirs
            .iter()
            .any(|d| path.starts_with(d.as_str()) && path.as_bytes().get(d.len()) == Some(&b'/'))
            || self.exclude.iter().any(|g| glob_match(g, path))
    }

    fn add_dir(&mut self, path: &str) -> Result<(), BackupError> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o755);
        header.set_size(0);
        header.set_mtime(0);
        self.tar
            .append_data(&mut header, format!("{path}/"), io::empty())
            .map_err(|e| BackupError::io("cannot write the archive", &e))
    }

    fn add_file(&mut self, path: &str, file: File, len: u64) -> Result<(), BackupError> {
        let mtime = file
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(len);
        header.set_mtime(mtime);
        let mut reader = ExactReader {
            inner: file,
            remaining: len,
            short: false,
        };
        self.tar
            .append_data(&mut header, path, &mut reader)
            .map_err(|e| BackupError::io("cannot write the archive", &e))?;
        self.files += 1;
        if reader.short {
            self.skip(path, "changed_while_read");
        }
        Ok(())
    }

    /// Opens a file that failed the owner check for the game account as one of the other
    /// accepted owners.
    fn reopen(&self, path: &str) -> Option<(File, u64)> {
        self.owners.iter().skip(1).find_map(|owner| {
            let file = self.server.open_read_untrusted(path, owner).ok()?;
            let len = file.metadata().ok()?.len();
            Some((file, len))
        })
    }

    fn add_untrusted_file(&mut self, path: &str) -> Result<(), BackupError> {
        let first = &self.owners[0];
        match self.server.open_read_untrusted(path, first) {
            Ok(file) => {
                let len = file
                    .metadata()
                    .map_err(|e| BackupError::io("cannot read a file", &e))?
                    .len();
                self.add_file(path, file, len)
            }
            Err(FsError::Untrusted {
                reason: UntrustedReason::ForeignOwner,
                ..
            }) => {
                if let Some((file, len)) = self.reopen(path) {
                    self.add_file(path, file, len)
                } else {
                    self.skip(path, "foreign_owner");
                    Ok(())
                }
            }
            Err(FsError::Untrusted { reason, .. }) => {
                self.skip(path, reason_code(reason));
                Ok(())
            }
            Err(e) => Err(BackupError::fs("cannot read a file", &e)),
        }
    }

    fn add_include(&mut self, include: &str) -> Result<(), BackupError> {
        let kind = self
            .server
            .kind(include)
            .map_err(|e| BackupError::fs("cannot read the server directory", &e))?;
        match kind {
            None => {
                self.skip(include, "missing");
                Ok(())
            }
            Some(EntryKind::Link) => {
                self.skip(include, "link");
                Ok(())
            }
            Some(EntryKind::Other) => {
                self.skip(include, "not_regular");
                Ok(())
            }
            Some(EntryKind::File) => {
                if self.excluded(include) {
                    return Ok(());
                }
                self.add_untrusted_file(include)
            }
            Some(EntryKind::Dir) => {
                self.add_dir(include)?;
                let walk = self
                    .server
                    .walk_untrusted(include, &self.owners[0])
                    .map_err(|e| BackupError::fs("cannot read the server directory", &e))?;
                for entry in walk {
                    let entry = entry
                        .map_err(|e| BackupError::fs("cannot read the server directory", &e))?;
                    self.add_walked(entry)?;
                }
                Ok(())
            }
        }
    }

    fn add_walked(&mut self, entry: WalkEntry) -> Result<(), BackupError> {
        match entry {
            WalkEntry::Dir { path } => {
                if self.excluded(&path) {
                    self.excluded_dirs.push(path);
                    return Ok(());
                }
                self.add_dir(&path)
            }
            WalkEntry::File { path, file, len } => {
                if self.excluded(&path) {
                    return Ok(());
                }
                self.add_file(&path, file, len)
            }
            WalkEntry::Skipped { path, reason } => {
                if self.excluded(&path) {
                    return Ok(());
                }
                if reason == UntrustedReason::ForeignOwner
                    && let Some((file, len)) = self.reopen(&path)
                {
                    return self.add_file(&path, file, len);
                }
                self.skip(&path, reason_code(reason));
                Ok(())
            }
        }
    }
}

fn write(
    server: &Confined,
    file: File,
    include: &[String],
    exclude: &[String],
    owners: &[FileOwner],
    backup_id: Uuid,
) -> Result<CreateReport, BackupError> {
    let sink = HashingWriter {
        file,
        hasher: Hasher::new(HashAlgorithm::Sha256),
        written: 0,
    };
    let encoder = zstd::stream::write::Encoder::new(sink, ZSTD_LEVEL)
        .map_err(|e| BackupError::io("cannot start the compressor", &e))?;
    let mut tar = tar::Builder::new(encoder);
    tar.mode(tar::HeaderMode::Deterministic);
    let mut archiver = Archiver {
        tar,
        server,
        exclude,
        owners,
        excluded_dirs: Vec::new(),
        files: 0,
        skipped: Vec::new(),
        skipped_total: 0,
    };
    for path in include {
        archiver.add_include(path)?;
    }
    let Archiver {
        tar,
        files,
        skipped,
        skipped_total,
        ..
    } = archiver;
    let encoder = tar
        .into_inner()
        .map_err(|e| BackupError::io("cannot finish the archive", &e))?;
    let mut sink = encoder
        .finish()
        .map_err(|e| BackupError::io("cannot finish the archive", &e))?;
    sink.flush()
        .map_err(|e| BackupError::io("cannot finish the archive", &e))?;
    sink.file
        .sync_all()
        .map_err(|e| BackupError::io("cannot finish the archive", &e))?;
    tracing::debug!(%backup_id, files, skipped = skipped_total, "backup archive written");
    Ok(CreateReport {
        size_bytes: sink.written,
        sha256: sink.hasher.finalize().to_hex(),
        files,
        skipped,
        skipped_total,
    })
}
