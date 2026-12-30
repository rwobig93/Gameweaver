//! Backups of game servers: archives of the paths the server's backup plan names, written as
//! the Woven account to `backups_root/<server_id>/<backup_id>.tar.zst`, and restores of them.
//!
//! The game account can write the server directory, so it is read with the untrusted-read
//! rules of `gw_common::paths`: links are never followed, and a file with more than one hard
//! link, or owned by an account other than the game or Woven account, is left out and listed
//! in the result. `backups_root` is never reachable by the game account.
//!
//! The archive and extract work runs through a [`BackupWorker`]: on a host it is a child
//! process (`gw-woven backup-task`) at lowered CPU and IO priority, so a failure there never
//! takes Woven down; tests run the same code in process.

pub mod create;
#[cfg(windows)]
mod priority_windows_ffi;
pub mod restore;

use std::fs::File;
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_common::fs_meta::FileOwner;
use gw_common::paths::{Confined, FsError, validate_relative};
use gw_protocol::backup::BackupSkipped;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::runtime::isolation::{IsolationLauncher, RunAs, TaskSpec};

/// File name suffix of an archive.
pub const ARCHIVE_SUFFIX: &str = ".tar.zst";
/// Suffix of an archive while it is written.
pub const PARTIAL_SUFFIX: &str = ".tar.zst.partial";
/// Directory inside a server directory that restores stage files in.
pub const RESTORE_DIR: &str = ".gameweaver";

/// Stable error codes of backup commands.
pub mod codes {
    /// The archive does not exist on this host.
    pub const BACKUP_NOT_FOUND: &str = "backup_not_found";
    /// The archive does not match its recorded SHA-256.
    pub const BACKUP_CORRUPT: &str = "backup_corrupt";
    /// Writing or reading an archive failed.
    pub const BACKUP_FAILED: &str = "backup_failed";
    /// The plan of the command is not valid on this host.
    pub const INVALID_PLAN: &str = "invalid_plan";
    /// The backup task process failed.
    pub const BACKUP_TASK_FAILED: &str = "backup_task_failed";
}

/// A backup operation failed. Messages name relative paths only and are safe to show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("{message}")]
pub struct BackupError {
    /// One of [`codes`].
    pub code: String,
    /// Human-readable detail.
    pub message: String,
}

impl BackupError {
    /// An error with `code`.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }

    pub(crate) fn fs(what: &str, error: &FsError) -> Self {
        Self::new(codes::BACKUP_FAILED, format!("{what}: {error}"))
    }

    pub(crate) fn io(what: &str, error: &io::Error) -> Self {
        Self::new(codes::BACKUP_FAILED, format!("{what}: {error}"))
    }
}

/// Where archives live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupLayout {
    /// `backups_root` of the Woven configuration.
    pub backups_root: PathBuf,
    /// Woven-only directory for temporary files of restores.
    pub staging_root: PathBuf,
}

impl BackupLayout {
    /// The archive of `backup_id` of `server_id`, relative to `backups_root`.
    pub fn archive_rel(server_id: Uuid, backup_id: Uuid) -> String {
        format!("{server_id}/{backup_id}{ARCHIVE_SUFFIX}")
    }

    /// The archive while it is written, relative to `backups_root`.
    pub fn partial_rel(server_id: Uuid, backup_id: Uuid) -> String {
        format!("{server_id}/{backup_id}{PARTIAL_SUFFIX}")
    }

    /// `backups_root`, created when missing.
    pub fn root(&self) -> Result<Confined, BackupError> {
        Confined::create_root(&self.backups_root)
            .map_err(|e| BackupError::fs("cannot open the backup directory", &e))
    }

    /// Delete the archive (and any partial one); a missing archive is not an error.
    pub fn delete(&self, server_id: Uuid, backup_id: Uuid) -> Result<bool, BackupError> {
        let root = self.root()?;
        let mut removed = false;
        for rel in [
            Self::archive_rel(server_id, backup_id),
            Self::partial_rel(server_id, backup_id),
        ] {
            match root.kind(&rel) {
                Ok(Some(_)) => {
                    root.remove(&rel)
                        .map_err(|e| BackupError::fs("cannot delete the archive", &e))?;
                    removed = true;
                }
                Ok(None) => {}
                Err(FsError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(BackupError::fs("cannot delete the archive", &e)),
            }
        }
        Ok(removed)
    }

    /// Up to `max_bytes` of the archive from `offset`, and whether they reach its end.
    pub fn read_chunk(
        &self,
        server_id: Uuid,
        backup_id: Uuid,
        offset: u64,
        max_bytes: u32,
    ) -> Result<(Vec<u8>, bool), BackupError> {
        let mut file = self.open_archive(server_id, backup_id)?;
        let len = file
            .metadata()
            .map_err(|e| BackupError::io("cannot read the archive", &e))?
            .len();
        file.seek(SeekFrom::Start(offset.min(len)))
            .map_err(|e| BackupError::io("cannot read the archive", &e))?;
        let mut data = Vec::new();
        file.take(u64::from(max_bytes))
            .read_to_end(&mut data)
            .map_err(|e| BackupError::io("cannot read the archive", &e))?;
        let end = offset.saturating_add(data.len() as u64);
        Ok((data, end >= len))
    }

    /// Open the archive for reading.
    pub fn open_archive(&self, server_id: Uuid, backup_id: Uuid) -> Result<File, BackupError> {
        let root = self.root()?;
        let rel = Self::archive_rel(server_id, backup_id);
        match root.kind(&rel) {
            Ok(Some(gw_common::fs_meta::EntryKind::File)) => root
                .open_read(&rel)
                .map_err(|e| BackupError::fs("cannot open the archive", &e)),
            Ok(_) => Err(BackupError::new(
                codes::BACKUP_NOT_FOUND,
                "the backup archive is not on this host",
            )),
            Err(FsError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                Err(BackupError::new(
                    codes::BACKUP_NOT_FOUND,
                    "the backup archive is not on this host",
                ))
            }
            Err(e) => Err(BackupError::fs("cannot open the archive", &e)),
        }
    }
}

/// Archive the plan's paths of one server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRequest {
    /// Where archives go.
    pub layout: BackupLayout,
    /// The server.
    pub server_id: Uuid,
    /// The backup.
    pub backup_id: Uuid,
    /// The server directory.
    pub server_dir: PathBuf,
    /// Paths to include, relative to the server directory.
    pub include: Vec<String>,
    /// Patterns of paths to leave out.
    pub exclude: Vec<String>,
    /// Accounts whose files are read: the game account and Woven's own; anything owned by
    /// another account is skipped.
    pub owners: Vec<OwnerId>,
}

/// What a create wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateReport {
    /// Archive size in bytes.
    pub size_bytes: u64,
    /// SHA-256 of the archive, lowercase hex.
    pub sha256: String,
    /// Regular files archived.
    pub files: u64,
    /// Entries left out, at most `gw_protocol::backup::MAX_BACKUP_SKIPPED`.
    pub skipped: Vec<BackupSkipped>,
    /// Every entry left out.
    pub skipped_total: u64,
}

/// Verify an archive and unpack it into the server directory's staging area.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractRequest {
    /// Where archives are.
    pub layout: BackupLayout,
    /// The server the backup was taken of.
    pub source_server_id: Uuid,
    /// The backup.
    pub backup_id: Uuid,
    /// SHA-256 the archive must have, lowercase hex.
    pub sha256: String,
    /// The server directory restored into.
    pub server_dir: PathBuf,
}

/// What an extract unpacked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractReport {
    /// Staging directory, relative to the server directory.
    pub staging: String,
    /// Regular files unpacked.
    pub files: u64,
    /// Bytes unpacked.
    pub bytes: u64,
}

/// An owner in a form a request can carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum OwnerId {
    /// A Unix user id.
    Uid(u32),
    /// A Windows SID string.
    Sid(String),
}

impl OwnerId {
    /// The owner for file checks; `None` when it is malformed or not for this platform.
    pub fn owner(&self) -> Option<FileOwner> {
        match self {
            #[cfg(unix)]
            Self::Uid(uid) => Some(FileOwner::from_uid(*uid)),
            #[cfg(windows)]
            Self::Sid(sid) => FileOwner::from_sid(sid).ok(),
            _ => None,
        }
    }

    /// The account this process runs as.
    pub fn current() -> Option<Self> {
        #[cfg(unix)]
        {
            Some(Self::Uid(rustix::process::geteuid().as_raw()))
        }
        #[cfg(windows)]
        {
            crate::runtime::isolation::process_owner_sid(std::process::id())
                .ok()
                .map(Self::Sid)
        }
    }

    /// The owners of files Woven may read in a server directory on this host: the game
    /// account in dedicated isolation, Woven's own account, and on Windows the
    /// Administrators group that owns files an elevated Woven wrote.
    pub fn for_host(game: Option<&FileOwner>) -> Vec<Self> {
        let mut owners = Vec::new();
        if let Some(game) = game {
            #[cfg(unix)]
            owners.push(Self::Uid(game.uid()));
            #[cfg(windows)]
            owners.push(Self::Sid(game.sid().to_owned()));
        }
        owners.extend(Self::current());
        #[cfg(windows)]
        owners.push(Self::Sid("S-1-5-32-544".to_owned()));
        owners.dedup();
        owners
    }
}

/// Runs the archive and extract work.
pub trait BackupWorker: Send + Sync + std::fmt::Debug + 'static {
    /// Write the archive of `request`.
    fn create(
        &self,
        request: CreateRequest,
    ) -> BoxFuture<'static, Result<CreateReport, BackupError>>;
    /// Verify and unpack the archive of `request`.
    fn extract(
        &self,
        request: ExtractRequest,
    ) -> BoxFuture<'static, Result<ExtractReport, BackupError>>;
}

/// Runs the work on a blocking thread of this process.
#[derive(Debug, Clone, Copy, Default)]
pub struct InProcess;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, BackupError> + Send + 'static,
) -> Result<T, BackupError> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| {
        Err(BackupError::new(
            codes::BACKUP_TASK_FAILED,
            "the backup work ended without a result",
        ))
    })
}

impl BackupWorker for InProcess {
    fn create(
        &self,
        request: CreateRequest,
    ) -> BoxFuture<'static, Result<CreateReport, BackupError>> {
        Box::pin(blocking(move || create::create(&request)))
    }

    fn extract(
        &self,
        request: ExtractRequest,
    ) -> BoxFuture<'static, Result<ExtractReport, BackupError>> {
        Box::pin(blocking(move || restore::extract(&request)))
    }
}

/// One request to `gw-woven backup-task`, read as one JSON line from stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TaskRequest {
    /// Write an archive.
    Create(CreateRequest),
    /// Verify and unpack an archive.
    Extract(ExtractRequest),
}

/// The answer of `gw-woven backup-task`, written as one JSON line to stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum TaskAnswer {
    /// An archive was written.
    Created(CreateReport),
    /// An archive was unpacked.
    Extracted(ExtractReport),
    /// The work failed.
    Failed(BackupError),
}

/// Longest answer read from a backup task.
const MAX_ANSWER_BYTES: u64 = 4 * 1024 * 1024;

/// Runs the work in `gw-woven backup-task`, a child of Woven started as the Woven account.
pub struct ChildTask {
    launcher: Arc<IsolationLauncher>,
    program: PathBuf,
    cwd: PathBuf,
}

impl std::fmt::Debug for ChildTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildTask")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl ChildTask {
    /// Tasks of `program` (the `gw-woven` binary) started by `launcher` in `cwd`.
    pub fn new(launcher: Arc<IsolationLauncher>, program: PathBuf, cwd: PathBuf) -> Self {
        Self {
            launcher,
            program,
            cwd,
        }
    }

    async fn run(&self, request: TaskRequest) -> Result<TaskAnswer, BackupError> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let failed = |what: &str, e: &dyn std::fmt::Display| {
            BackupError::new(codes::BACKUP_TASK_FAILED, format!("{what}: {e}"))
        };
        let mut spec = TaskSpec::new(&self.program, &self.cwd);
        spec.args = vec!["backup-task".to_owned()];
        spec.stdin = true;
        #[cfg(windows)]
        {
            spec.env = crate::runtime::isolation::windows_shim_env(|name| std::env::var(name).ok());
        }
        let mut child = self
            .launcher
            .run_task(spec, RunAs::Woven)
            .await
            .map_err(|e| failed("cannot start the backup task", &e))?;
        let mut line =
            serde_json::to_vec(&request).map_err(|e| failed("cannot encode the request", &e))?;
        line.push(b'\n');
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&line)
                .await
                .map_err(|e| failed("cannot send the request", &e))?;
            stdin
                .shutdown()
                .await
                .map_err(|e| failed("cannot send the request", &e))?;
        }
        let mut out = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            stdout
                .take(MAX_ANSWER_BYTES)
                .read_to_end(&mut out)
                .await
                .map_err(|e| failed("cannot read the answer", &e))?;
        }
        let exit = child
            .wait()
            .await
            .map_err(|e| failed("cannot wait for the backup task", &e))?;
        let answer = out
            .split(|b| *b == b'\n')
            .rfind(|l| !l.is_empty())
            .and_then(|l| serde_json::from_slice::<TaskAnswer>(l).ok());
        match answer {
            Some(answer) => Ok(answer),
            None => Err(BackupError::new(
                codes::BACKUP_TASK_FAILED,
                format!("the backup task ended without an answer ({exit:?})"),
            )),
        }
    }
}

impl BackupWorker for ChildTask {
    fn create(
        &self,
        request: CreateRequest,
    ) -> BoxFuture<'static, Result<CreateReport, BackupError>> {
        let this = self.clone_ref();
        Box::pin(async move {
            match this.run(TaskRequest::Create(request)).await? {
                TaskAnswer::Created(report) => Ok(report),
                TaskAnswer::Failed(error) => Err(error),
                TaskAnswer::Extracted(_) => Err(BackupError::new(
                    codes::BACKUP_TASK_FAILED,
                    "the backup task answered another request",
                )),
            }
        })
    }

    fn extract(
        &self,
        request: ExtractRequest,
    ) -> BoxFuture<'static, Result<ExtractReport, BackupError>> {
        let this = self.clone_ref();
        Box::pin(async move {
            match this.run(TaskRequest::Extract(request)).await? {
                TaskAnswer::Extracted(report) => Ok(report),
                TaskAnswer::Failed(error) => Err(error),
                TaskAnswer::Created(_) => Err(BackupError::new(
                    codes::BACKUP_TASK_FAILED,
                    "the backup task answered another request",
                )),
            }
        })
    }
}

impl ChildTask {
    fn clone_ref(&self) -> Self {
        Self {
            launcher: Arc::clone(&self.launcher),
            program: self.program.clone(),
            cwd: self.cwd.clone(),
        }
    }
}

/// `gw-woven backup-task`: lowers its own priority, reads one request from stdin, does the
/// work and writes the answer to stdout.
pub fn task_main() -> anyhow::Result<()> {
    lower_priority();
    let mut line = String::new();
    io::stdin()
        .lock()
        .take(MAX_ANSWER_BYTES)
        .read_line(&mut line)?;
    let answer = match serde_json::from_str::<TaskRequest>(&line) {
        Ok(TaskRequest::Create(request)) => match create::create(&request) {
            Ok(report) => TaskAnswer::Created(report),
            Err(error) => TaskAnswer::Failed(error),
        },
        Ok(TaskRequest::Extract(request)) => match restore::extract(&request) {
            Ok(report) => TaskAnswer::Extracted(report),
            Err(error) => TaskAnswer::Failed(error),
        },
        Err(error) => TaskAnswer::Failed(BackupError::new(
            codes::BACKUP_TASK_FAILED,
            format!("malformed request: {error}"),
        )),
    };
    println!("{}", serde_json::to_string(&answer)?);
    Ok(())
}

/// Lower this process's CPU and IO priority. Linux derives the IO priority of the default
/// best-effort class from the nice value; Windows' background mode lowers CPU, IO and memory
/// priority together.
fn lower_priority() {
    #[cfg(unix)]
    {
        if let Err(error) = rustix::process::nice(10) {
            eprintln!("cannot lower the backup task priority: {error}");
        }
    }
    #[cfg(windows)]
    {
        if let Err(error) = priority_windows_ffi::enter_background_mode() {
            eprintln!("cannot lower the backup task priority: {error}");
        }
    }
}

/// Whether `path` (relative, `/`-separated) matches `pattern`: `*` and `?` match within one
/// segment, `**` matches any number of segments. A pattern without `/` matches the final
/// segment anywhere, like `.gitignore`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    if !pattern.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        return segment_match(pattern.as_bytes(), name.as_bytes());
    }
    let pattern: Vec<&str> = pattern.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    segments_match(&pattern, &path)
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((first, rest)) => match path.split_first() {
            Some((segment, tail)) => {
                segment_match(first.as_bytes(), segment.as_bytes()) && segments_match(rest, tail)
            }
            None => false,
        },
    }
}

fn segment_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'?' {
            p += 1;
            t += 1;
            // The other bytes of the same character.
            while t < text.len() && text[t] & 0xc0 == 0x80 {
                t += 1;
            }
        } else if p < pattern.len() && pattern[p] == text[t] && text[t] != b'*' {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// Checks a plan path for use on this host.
pub(crate) fn plan_path(path: &str) -> Result<String, BackupError> {
    validate_relative(path)
        .map_err(|e| BackupError::new(codes::INVALID_PLAN, format!("invalid path `{path}`: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_segments() {
        assert!(glob_match("*.log", "logs/latest.log"));
        assert!(glob_match("logs/*", "logs/latest.log"));
        assert!(!glob_match("logs/*", "logs/old/a.log"));
        assert!(glob_match("logs/**", "logs/old/a.log"));
        assert!(glob_match("**/cache", "world/x/cache"));
        assert!(glob_match("world/session.lock", "world/session.lock"));
        assert!(!glob_match("world/session.lock", "world/level.dat"));
        assert!(glob_match("level.da?", "world/level.dat"));
        assert!(glob_match("w?rld", "w\u{f6}rld"));
        assert!(glob_match("*?.zip", "\u{20ac}.zip"));
        assert!(!glob_match("w??rld", "w\u{f6}rld"));
        assert!(!glob_match("*??.zip", "\u{20ac}.zip"));
        // A name may hold the letter of a pattern on Linux.
        assert!(glob_match("*.log", "*a.log"));
    }
}
