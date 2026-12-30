//! Safe extraction of zip, tar, tar.gz and tar.xz archives into a [`Confined`] root.
//!
//! Entries are read with the `zip` and `tar` crates but written only through [`Confined`]; the
//! crates' own extract and unpack functions are never used. Every entry path is checked with
//! [`validate_relative`], and a tar name field with bytes after its terminating NUL is refused
//! (zip, GNU long and PAX names keep any NUL, which [`validate_relative`] refuses); links are
//! rejected (or skipped) and never created; FIFOs and devices
//! are refused; set-id and sticky bits are dropped; and entry count, sizes and the
//! decompression ratio are capped on the bytes actually produced, not on the sizes an archive
//! declares. The xz decoder gets at most [`XZ_MEMORY_KIB`] of memory. Extraction goes into a
//! staging directory beside the target, which is renamed into place only when every entry
//! succeeded.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::hash::{Digest, HashAlgorithm, Hasher};
use crate::paths::{Confined, FsError, PathError, validate_relative};

/// Archive formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    /// PKZIP (stored and deflate entries).
    Zip,
    /// Uncompressed tar.
    Tar,
    /// Gzip-compressed tar.
    TarGz,
    /// Xz-compressed tar.
    TarXz,
}

impl ArchiveKind {
    /// Detects the format from the first 512 bytes (or fewer) of a file.
    pub fn detect(head: &[u8]) -> Option<Self> {
        if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
            Some(Self::Zip)
        } else if head.starts_with(&[0x1f, 0x8b]) {
            Some(Self::TarGz)
        } else if head.starts_with(b"\xfd7zXZ\0") {
            Some(Self::TarXz)
        } else if head.get(257..262) == Some(b"ustar") {
            Some(Self::Tar)
        } else {
            None
        }
    }
}

/// What to do with symlink and hard-link entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkPolicy {
    /// Fail the extraction (default).
    #[default]
    Reject,
    /// Leave the entry out and list it in [`ExtractReport::skipped`]. FIFOs and devices are
    /// skipped the same way.
    Skip,
}

/// Size and count caps, enforced on the bytes actually written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum number of entries of any kind.
    pub max_entries: u64,
    /// Maximum bytes written in total.
    pub max_total_bytes: u64,
    /// Maximum bytes of one file.
    pub max_file_bytes: u64,
    /// Maximum ratio of written bytes to archive bytes (whole archive, and per zip entry).
    /// Output below [`RATIO_FLOOR`] is never refused by the ratio alone.
    pub max_ratio: u64,
}

/// Output size up to which the ratio cap does not apply, so small, highly compressible files
/// (text, empty padding) are not refused.
pub const RATIO_FLOOR: u64 = 1024 * 1024;

/// Memory the xz decoder may take in KiB: enough for the 64 MiB dictionary of `xz -9`, the
/// largest preset. The archive says how much it needs, up to 4 GiB.
pub const XZ_MEMORY_KIB: u32 = 72 * 1024;

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 100_000,
            max_total_bytes: 20 * 1024 * 1024 * 1024,
            max_file_bytes: 20 * 1024 * 1024 * 1024,
            max_ratio: 200,
        }
    }
}

/// Extraction settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractOptions {
    /// Caps.
    pub limits: Limits,
    /// Link and special-entry handling.
    pub links: LinkPolicy,
    /// Leading path components dropped from every entry (like `tar --strip-components`);
    /// entries with no components left are ignored.
    pub strip_components: usize,
    /// Give files the change time their tar entry names, in whole seconds. A missing, unreadable
    /// or future time leaves the time of the extraction, and so does a file system that refuses.
    /// Folders always keep the time of the extraction. Zip entries name a time without its zone,
    /// so they have none here.
    pub keep_times: bool,
}

/// Result of a successful extraction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractReport {
    /// Regular files written.
    pub files: u64,
    /// Directories created.
    pub dirs: u64,
    /// Bytes written.
    pub bytes: u64,
    /// Entries left out under [`LinkPolicy::Skip`].
    pub skipped: Vec<SkippedEntry>,
}

/// An entry left out of the extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedEntry {
    /// Entry path as stored in the archive (lossy UTF-8).
    pub path: String,
    /// Why.
    pub kind: SpecialKind,
}

/// Entry kinds that are never extracted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecialKind {
    /// Symbolic link.
    Symlink,
    /// Hard link.
    HardLink,
    /// FIFO, socket, device or an unknown entry type.
    Special,
}

/// Extraction failed; nothing was placed at the target.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// An entry path breaks a path rule (zip-slip, absolute, reserved name, ...).
    #[error("archive entry `{path}` has an invalid path: {source}")]
    InvalidPath {
        /// Entry path as stored (lossy UTF-8).
        path: String,
        /// Broken rule.
        #[source]
        source: PathError,
    },
    /// A link or special entry under [`LinkPolicy::Reject`].
    #[error("archive entry `{path}` is a {kind:?}, which is not allowed")]
    Refused {
        /// Entry path as stored.
        path: String,
        /// Entry kind.
        kind: SpecialKind,
    },
    /// More entries than allowed.
    #[error("archive has more than {0} entries")]
    TooManyEntries(u64),
    /// One file is larger than allowed.
    #[error("archive entry `{path}` is larger than {limit} bytes")]
    FileTooLarge {
        /// Relative path.
        path: String,
        /// Cap.
        limit: u64,
    },
    /// The total output is larger than allowed.
    #[error("archive expands to more than {0} bytes")]
    TooLarge(u64),
    /// The output exceeds the compression ratio cap.
    #[error("archive exceeds the compression ratio cap of {0}")]
    Ratio(u64),
    /// Two entries map to the same path.
    #[error("archive entry `{0}` appears more than once")]
    Duplicate(String),
    /// Encrypted, unsupported compression or malformed archive.
    #[error("unsupported or malformed archive: {0}")]
    Format(String),
    /// Writing failed, or the target already exists.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Reading the archive failed.
    #[error("reading the archive failed: {0}")]
    Io(#[from] io::Error),
}

impl ArchiveError {
    /// Stable error code for results and the API.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPath { .. } => "archive_invalid_path",
            Self::Refused { .. } => "archive_link_or_special",
            Self::TooManyEntries(_) => "archive_too_many_entries",
            Self::FileTooLarge { .. } => "archive_file_too_large",
            Self::TooLarge(_) => "archive_too_large",
            Self::Ratio(_) => "archive_ratio",
            Self::Duplicate(_) => "archive_duplicate",
            Self::Format(_) => "archive_format",
            Self::Fs(e) => e.code(),
            Self::Io(_) => "io",
        }
    }
}

/// Extracts the archive `src` into the new directory `target` (relative to `dest`; its parent
/// must exist and `target` must not). Entries go to a staging directory next to `target`,
/// which is renamed to `target` only after every entry succeeded; on failure it is removed and
/// nothing appears at `target`.
pub fn extract<R: Read + Seek>(
    src: R,
    kind: ArchiveKind,
    dest: &Confined,
    target: &str,
    options: &ExtractOptions,
) -> Result<ExtractReport, ArchiveError> {
    extract_with(src, kind, dest, target, options, None).map(|(report, _)| report)
}

/// The SHA-256 of extracted files, by their path below the target.
pub type FileHashes = HashMap<String, Digest>;

/// [`extract`] that also takes the hash of every file while it is written.
pub fn extract_hashed<R: Read + Seek>(
    src: R,
    kind: ArchiveKind,
    dest: &Confined,
    target: &str,
    options: &ExtractOptions,
) -> Result<(ExtractReport, FileHashes), ArchiveError> {
    let hashes = Some(FileHashes::new());
    let (report, hashes) = extract_with(src, kind, dest, target, options, hashes)?;
    Ok((report, hashes.unwrap_or_default()))
}

fn extract_with<R: Read + Seek>(
    mut src: R,
    kind: ArchiveKind,
    dest: &Confined,
    target: &str,
    options: &ExtractOptions,
    hashes: Option<FileHashes>,
) -> Result<(ExtractReport, Option<FileHashes>), ArchiveError> {
    let target = validate_relative(target).map_err(FsError::from)?;
    if dest.kind(&target)?.is_some() {
        return Err(FsError::Exists { path: target }.into());
    }
    let archive_len = src.seek(SeekFrom::End(0))?;
    src.seek(SeekFrom::Start(0))?;

    let (parent, target_name) = match target.rsplit_once('/') {
        Some((parent, name)) => (Some(parent), name),
        None => (None, target.as_str()),
    };
    let staging_name = staging_name();
    let staging_rel = match parent {
        Some(parent) => format!("{parent}/{staging_name}"),
        None => staging_name.clone(),
    };
    dest.create_dir_all(&staging_rel)?;

    let result = (|| {
        let staging = dest.sub(&staging_rel)?;
        let mut sink = Sink::new(&staging, options, archive_len);
        sink.hashes = hashes;
        match kind {
            ArchiveKind::Zip => extract_zip(src, &mut sink)?,
            ArchiveKind::Tar => extract_tar(src, &mut sink)?,
            ArchiveKind::TarGz => {
                let gz = flate2::read::GzDecoder::new(io::BufReader::new(src));
                let reader = RatioReader::new(gz, sink.ratio_budget);
                extract_tar(reader, &mut sink)?;
            }
            ArchiveKind::TarXz => {
                let src = io::BufReader::new(src);
                let xz = lzma_rust2::XzReader::new_mem_limit(src, true, XZ_MEMORY_KIB);
                let reader = RatioReader::new(xz, sink.ratio_budget);
                extract_tar(reader, &mut sink)?;
            }
        }
        let done = (sink.report, sink.hashes);
        // Windows refuses to rename a directory while a handle to it is open.
        drop(staging);
        let (parent_dir, _, _) = dest.open_parent(&staging_rel)?;
        crate::paths::rename_entry(
            &parent_dir,
            OsStr::new(&staging_name),
            &parent_dir,
            OsStr::new(target_name),
            false,
        )
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                FsError::Exists {
                    path: target.clone(),
                }
            } else {
                FsError::io(&target, e)
            }
        })?;
        Ok(done)
    })();
    if result.is_err() {
        let _ = dest.remove(&staging_rel);
    }
    result
}

fn staging_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".gw-staging-{}-{n}-{nanos}", std::process::id())
}

/// Writes entries into the staging root and enforces the limits.
struct Sink<'a> {
    root: &'a Confined,
    options: &'a ExtractOptions,
    entries: u64,
    ratio_budget: u64,
    report: ExtractReport,
    /// Where the hashes go, when somebody wants them.
    hashes: Option<FileHashes>,
}

/// What an entry turned into after path normalization.
enum Placed {
    /// Ignored (the archive root itself, or fully stripped).
    Ignore,
    /// Relative path inside the staging root.
    At(String),
}

impl<'a> Sink<'a> {
    fn new(root: &'a Confined, options: &'a ExtractOptions, archive_len: u64) -> Self {
        let ratio_budget = archive_len
            .saturating_mul(options.limits.max_ratio)
            .max(RATIO_FLOOR);
        Self {
            root,
            options,
            entries: 0,
            ratio_budget,
            report: ExtractReport::default(),
            hashes: None,
        }
    }

    fn count_entry(&mut self) -> Result<(), ArchiveError> {
        self.entries += 1;
        if self.entries > self.options.limits.max_entries {
            return Err(ArchiveError::TooManyEntries(
                self.options.limits.max_entries,
            ));
        }
        Ok(())
    }

    /// Normalizes an archive path: leading `./` prefixes and trailing `/` are dropped, the
    /// rest must pass [`validate_relative`], then `strip_components` applies.
    fn place(&self, raw: &str) -> Result<Placed, ArchiveError> {
        let mut path = raw;
        while let Some(rest) = path.strip_prefix("./") {
            path = rest;
        }
        let path = path.trim_end_matches('/');
        if path.is_empty() || path == "." {
            return if raw.ends_with('/') || raw == "." {
                Ok(Placed::Ignore)
            } else {
                Err(ArchiveError::InvalidPath {
                    path: raw.to_owned(),
                    source: PathError::Empty,
                })
            };
        }
        let valid = validate_relative(path).map_err(|source| ArchiveError::InvalidPath {
            path: raw.to_owned(),
            source,
        })?;
        let rest: Vec<&str> = valid
            .split('/')
            .skip(self.options.strip_components)
            .collect();
        if rest.is_empty() {
            return Ok(Placed::Ignore);
        }
        Ok(Placed::At(rest.join("/")))
    }

    fn special(&mut self, raw: &str, kind: SpecialKind) -> Result<(), ArchiveError> {
        // The path is still checked so a hostile name is reported as such.
        self.place(raw)?;
        match self.options.links {
            LinkPolicy::Reject => Err(ArchiveError::Refused {
                path: raw.to_owned(),
                kind,
            }),
            LinkPolicy::Skip => {
                self.report.skipped.push(SkippedEntry {
                    path: raw.to_owned(),
                    kind,
                });
                Ok(())
            }
        }
    }

    fn dir(&mut self, raw: &str) -> Result<(), ArchiveError> {
        if let Placed::At(rel) = self.place(raw)? {
            self.root.create_dir_all(&rel)?;
            self.report.dirs += 1;
        }
        Ok(())
    }

    /// Writes one file. `entry_budget` is the per-entry ratio cap (zip), if known.
    fn file(
        &mut self,
        raw: &str,
        mut reader: impl Read,
        mode: Option<u32>,
        modified: Option<SystemTime>,
        entry_budget: Option<u64>,
    ) -> Result<(), ArchiveError> {
        let Placed::At(rel) = self.place(raw)? else {
            return Ok(());
        };
        if let Some((parent, _)) = rel.rsplit_once('/') {
            self.root.create_dir_all(parent)?;
        }
        let mut file = match self.root.create_new(&rel) {
            Ok(file) => file,
            Err(FsError::Io { source, .. }) if source.kind() == io::ErrorKind::AlreadyExists => {
                return Err(ArchiveError::Duplicate(rel));
            }
            Err(e) => return Err(e.into()),
        };
        let limits = &self.options.limits;
        let mut hasher = self
            .hashes
            .is_some()
            .then(|| Hasher::new(HashAlgorithm::Sha256));
        let mut written = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n as u64,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(map_read_error(e, limits.max_ratio)),
            };
            written += n;
            self.report.bytes += n;
            if written > limits.max_file_bytes {
                return Err(ArchiveError::FileTooLarge {
                    path: rel,
                    limit: limits.max_file_bytes,
                });
            }
            if self.report.bytes > limits.max_total_bytes {
                return Err(ArchiveError::TooLarge(limits.max_total_bytes));
            }
            if self.report.bytes > self.ratio_budget
                || entry_budget.is_some_and(|budget| written > budget)
            {
                return Err(ArchiveError::Ratio(limits.max_ratio));
            }
            #[allow(clippy::cast_possible_truncation)]
            let chunk = &buf[..n as usize];
            file.write_all(chunk).map_err(|e| FsError::io(&rel, e))?;
            if let Some(hasher) = &mut hasher {
                hasher.update(chunk);
            }
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            // Permission bits only: set-uid, set-gid and sticky are dropped. The owner keeps
            // read and write so Woven can update or remove the file later.
            let bits = (mode & 0o777) | 0o600;
            file.set_permissions(std::fs::Permissions::from_mode(bits))
                .map_err(|e| FsError::io(&rel, e))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        if self.options.keep_times
            && let Some(time) = modified.filter(|time| *time < SystemTime::now())
        {
            // A file with another time is still whole.
            let _ = file.set_modified(time);
        }
        self.report.files += 1;
        if let (Some(hashes), Some(hasher)) = (&mut self.hashes, hasher) {
            hashes.insert(rel, hasher.finalize());
        }
        Ok(())
    }
}

/// Marker error raised by [`RatioReader`] inside the decompressor.
#[derive(Debug, thiserror::Error)]
#[error("decompressed stream exceeds the ratio budget")]
struct RatioTripped;

fn map_read_error(e: io::Error, max_ratio: u64) -> ArchiveError {
    if e.get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<RatioTripped>)
    {
        ArchiveError::Ratio(max_ratio)
    } else if e.kind() == io::ErrorKind::OutOfMemory {
        ArchiveError::Format("unpacking it needs too much memory".to_owned())
    } else {
        ArchiveError::Io(e)
    }
}

/// Counts decompressed bytes and fails once they pass the ratio budget, so a compression bomb is
/// stopped even inside entries that are skipped rather than written. After an error it never
/// asks the decoder again: what a decoder does then is not defined.
struct RatioReader<R> {
    inner: Option<R>,
    count: u64,
    budget: u64,
}

impl<R> RatioReader<R> {
    const fn new(inner: R, budget: u64) -> Self {
        Self {
            inner: Some(inner),
            count: 0,
            budget,
        }
    }
}

impl<R: Read> Read for RatioReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(inner) = &mut self.inner else {
            return Err(io::Error::other("the archive could not be read before"));
        };
        let result = inner.read(buf).and_then(|n| {
            self.count = self.count.saturating_add(n as u64);
            if self.count > self.budget {
                return Err(io::Error::other(RatioTripped));
            }
            Ok(n)
        });
        if result
            .as_ref()
            .is_err_and(|e| e.kind() != io::ErrorKind::Interrupted)
        {
            self.inner = None;
        }
        result
    }
}

const S_IFMT: u32 = 0o170_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

fn extract_zip<R: Read + Seek>(src: R, sink: &mut Sink<'_>) -> Result<(), ArchiveError> {
    let mut archive = zip::ZipArchive::new(src).map_err(|e| ArchiveError::Format(e.to_string()))?;
    let count = archive.len() as u64;
    if count > sink.options.limits.max_entries {
        return Err(ArchiveError::TooManyEntries(
            sink.options.limits.max_entries,
        ));
    }
    for index in 0..archive.len() {
        sink.count_entry()?;
        let entry = archive
            .by_index(index)
            .map_err(|e| ArchiveError::Format(e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| ArchiveError::Format(e.to_string()))?
            .into_owned();
        if entry.encrypted() {
            return Err(ArchiveError::Format(format!("entry `{name}` is encrypted")));
        }
        let mode = entry.unix_mode();
        let file_type = mode.map(|m| m & S_IFMT).filter(|t| *t != 0);
        if entry.is_symlink() || file_type == Some(S_IFLNK) {
            sink.special(&name, SpecialKind::Symlink)?;
            continue;
        }
        if file_type.is_some_and(|t| t != S_IFREG && t != S_IFDIR) {
            sink.special(&name, SpecialKind::Special)?;
            continue;
        }
        if entry.is_dir() || file_type == Some(S_IFDIR) {
            sink.dir(&name)?;
            continue;
        }
        let budget = entry
            .compressed_size()
            .saturating_mul(sink.options.limits.max_ratio)
            .max(RATIO_FLOOR);
        sink.file(&name, entry, mode, None, Some(budget))?;
    }
    Ok(())
}

/// The header's name field (or ustar prefix field), escaped, if it has bytes after its
/// terminating NUL. The tar crate stops at the first NUL, so `a\0../x` would be extracted as
/// `a` while the field holds another name; such a header is refused. A NUL inside a GNU long
/// name or PAX `path` reaches [`validate_relative`] and is refused there.
fn bytes_after_nul(header: &tar::Header) -> Option<String> {
    let fields = [
        Some(&header.as_old().name[..]),
        header.as_ustar().map(|u| &u.prefix[..]),
    ];
    fields.into_iter().flatten().find_map(|field| {
        let end = field.iter().rposition(|b| *b != 0)?;
        let field = &field[..=end];
        field
            .contains(&0)
            .then(|| String::from_utf8_lossy(field).escape_debug().to_string())
    })
}

/// The change time a tar header names. Zero is what archivers write without one.
fn modified(header: &tar::Header) -> Option<SystemTime> {
    let secs = header.mtime().ok().filter(|secs| *secs > 0)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

fn extract_tar<R: Read>(src: R, sink: &mut Sink<'_>) -> Result<(), ArchiveError> {
    let max_ratio = sink.options.limits.max_ratio;
    let mut archive = tar::Archive::new(src);
    let entries = archive
        .entries()
        .map_err(|e| map_read_error(e, max_ratio))?;
    for entry in entries {
        let entry = entry.map_err(|e| map_read_error(e, max_ratio))?;
        sink.count_entry()?;
        let raw = entry.path_bytes();
        let name = match std::str::from_utf8(&raw) {
            Ok(name) => name.to_owned(),
            Err(_) => {
                return Err(ArchiveError::InvalidPath {
                    path: String::from_utf8_lossy(&raw).into_owned(),
                    source: PathError::ForbiddenChar('\u{FFFD}'),
                });
            }
        };
        let header = entry.header();
        if let Some(path) = bytes_after_nul(header) {
            return Err(ArchiveError::InvalidPath {
                path,
                source: PathError::ForbiddenChar('\0'),
            });
        }
        let mode = header.mode().ok();
        match header.entry_type() {
            tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::GNUSparse => {
                let modified = modified(header);
                sink.file(&name, entry, mode, modified, None)?;
            }
            tar::EntryType::Directory => sink.dir(&name)?,
            tar::EntryType::Symlink => sink.special(&name, SpecialKind::Symlink)?,
            tar::EntryType::Link => sink.special(&name, SpecialKind::HardLink)?,
            // Extension headers carry metadata only; the tar crate applies long names itself.
            tar::EntryType::XGlobalHeader
            | tar::EntryType::XHeader
            | tar::EntryType::GNULongName
            | tar::EntryType::GNULongLink => {}
            _ => sink.special(&name, SpecialKind::Special)?,
        }
    }
    Ok(())
}
