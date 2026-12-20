//! Verified downloads and staging.
//!
//! An artifact is streamed into a temporary file in the staging dir, its size is held to the
//! manifest's exact size while it arrives, and its SHA-256 is checked before it is renamed to
//! its final name. Anything that fails removes the temporary file. Pick a staging dir on the
//! same file system as the install so the later swap is a rename.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gw_common::hash::{HashAlgorithm, Hasher};

use crate::manifest::Artifact;

/// Default largest artifact accepted.
pub const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;

/// Limits applied to one download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadLimits {
    /// Largest artifact accepted, whatever the manifest says.
    pub max_size: u64,
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            max_size: DEFAULT_MAX_ARTIFACT_BYTES,
        }
    }
}

/// Why an artifact was not staged. The partial file is always removed.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// Only https URLs are fetched.
    #[error("artifact URLs must use https")]
    NotHttps,
    /// The manifest size exceeds the limit.
    #[error("the artifact is larger than the {0}-byte limit")]
    TooLarge(u64),
    /// The server answered with an error status.
    #[error("the download failed with HTTP status {0}")]
    Status(u16),
    /// The content length or the bytes received differ from the manifest size.
    #[error("the artifact size does not match the manifest")]
    SizeMismatch,
    /// The SHA-256 differs from the manifest.
    #[error("the artifact hash does not match the manifest")]
    HashMismatch,
    /// Network failure.
    #[cfg(feature = "net")]
    #[error(transparent)]
    Net(#[from] gw_common::net::NetError),
    /// File system failure in the staging dir.
    #[error("staging the artifact failed: {0}")]
    Io(#[from] io::Error),
}

/// An artifact whose size and SHA-256 matched the manifest, at `path` in the staging dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArtifact {
    path: PathBuf,
    sha256: String,
    size: u64,
}

impl VerifiedArtifact {
    /// The staged file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lower-case hex SHA-256.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temporary file being filled and checked against an [`Artifact`]. Dropping it before
/// [`Stager::finish`] removes the file.
#[derive(Debug)]
pub struct Stager<'a> {
    artifact: &'a Artifact,
    dir: PathBuf,
    temp: PathBuf,
    file: Option<File>,
    hasher: Option<Hasher>,
    written: u64,
}

impl<'a> Stager<'a> {
    /// Starts staging `artifact` into the existing directory `dir`.
    pub fn new(
        artifact: &'a Artifact,
        dir: &Path,
        limits: DownloadLimits,
    ) -> Result<Self, DownloadError> {
        if artifact.size() > limits.max_size {
            return Err(DownloadError::TooLarge(limits.max_size));
        }
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(
            ".{}.gw-stage-{}-{n}",
            artifact.file_name(),
            std::process::id()
        ));
        // create_new refuses an existing entry, so a planted link is never written through.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        Ok(Self {
            artifact,
            dir: dir.to_path_buf(),
            temp,
            file: Some(file),
            hasher: Some(Hasher::new(HashAlgorithm::Sha256)),
            written: 0,
        })
    }

    /// Appends a chunk; more bytes than the manifest size fail at once.
    pub fn write(&mut self, chunk: &[u8]) -> Result<(), DownloadError> {
        let len = chunk.len() as u64;
        if self.written.saturating_add(len) > self.artifact.size() {
            return Err(DownloadError::SizeMismatch);
        }
        let file = self.file.as_mut().ok_or(DownloadError::SizeMismatch)?;
        file.write_all(chunk)?;
        if let Some(hasher) = self.hasher.as_mut() {
            hasher.update(chunk);
        }
        self.written += len;
        Ok(())
    }

    /// Checks the size and hash, flushes, and renames the file to the artifact's file name.
    pub fn finish(mut self) -> Result<VerifiedArtifact, DownloadError> {
        if self.written != self.artifact.size() {
            return Err(DownloadError::SizeMismatch);
        }
        let digest = self
            .hasher
            .take()
            .ok_or(DownloadError::HashMismatch)?
            .finalize()
            .to_hex();
        if digest != self.artifact.sha256() {
            return Err(DownloadError::HashMismatch);
        }
        let file = self.file.take().ok_or(DownloadError::HashMismatch)?;
        file.sync_all()?;
        drop(file);
        let path = self.dir.join(self.artifact.file_name());
        fs::rename(&self.temp, &path)?;
        Ok(VerifiedArtifact {
            path,
            sha256: digest,
            size: self.written,
        })
    }
}

impl Drop for Stager<'_> {
    fn drop(&mut self) {
        // After a successful finish the temp name no longer exists and this is a no-op.
        drop(self.file.take());
        let _ = fs::remove_file(&self.temp);
    }
}

/// Stages `artifact` from a local reader, such as a file in the spool or the Woven bundle.
pub fn stage_reader(
    mut reader: impl Read,
    artifact: &Artifact,
    dir: &Path,
    limits: DownloadLimits,
) -> Result<VerifiedArtifact, DownloadError> {
    let mut stager = Stager::new(artifact, dir, limits)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        stager.write(&buf[..n])?;
    }
    stager.finish()
}

/// Downloads `artifact` over https into `dir` and verifies it. The client's timeout bounds
/// the whole transfer, so build it with a timeout that suits the artifact size.
#[cfg(feature = "net")]
pub async fn download(
    client: &gw_common::net::NetClient,
    artifact: &Artifact,
    dir: &Path,
    limits: DownloadLimits,
) -> Result<VerifiedArtifact, DownloadError> {
    if !artifact.url().starts_with("https://") {
        return Err(DownloadError::NotHttps);
    }
    if artifact.size() > limits.max_size {
        return Err(DownloadError::TooLarge(limits.max_size));
    }
    let mut response = client.get(artifact.url())?.stream().await?;
    if !response.status.is_success() {
        return Err(DownloadError::Status(response.status.as_u16()));
    }
    let declared = response
        .headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len != artifact.size()) {
        return Err(DownloadError::SizeMismatch);
    }
    let mut stager = Stager::new(artifact, dir, limits)?;
    while let Some(chunk) = response.chunk().await? {
        stager.write(&chunk)?;
    }
    stager.finish()
}
